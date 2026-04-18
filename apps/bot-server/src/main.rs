use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use codex_runner::{CodexRunner, CodexRunnerConfig};
use feishu::{FeishuClient, FeishuConfig, IncomingEvent};
use orchestrator::{
    Orchestrator, ProcessOutcome, RepairWorkspaceManager, RepoRouter, default_worktree_root,
};
use serde_json::{Value, json};
use store::Store;
use tracing::{error, info, warn};

#[derive(Clone)]
struct AppState {
    feishu: FeishuClient,
    orchestrator: Orchestrator,
}

enum AppMode {
    Server,
    Preflight,
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info,hyper=warn".to_string()),
        )
        .init();

    let mode = parse_mode()?;
    let settings = Settings::from_env()?;

    if matches!(mode, AppMode::Preflight) {
        run_preflight(&settings).await?;
        return Ok(());
    }

    let feishu = FeishuClient::new(FeishuConfig {
        app_id: settings.feishu_app_id.clone(),
        app_secret: settings.feishu_app_secret.clone(),
        api_base: settings.feishu_api_base.clone(),
        verification_token: settings.feishu_verification_token.clone(),
        bot_name: settings.feishu_bot_name.clone(),
    });
    let store = Store::connect(&settings.database_url).await?;
    let router = RepoRouter::from_file(&settings.repo_config).with_context(|| {
        format!(
            "failed to load repo config {}",
            settings.repo_config.display()
        )
    })?;
    let codex = build_codex_runner(&settings);
    let orchestrator = Orchestrator::new(
        feishu.clone(),
        store,
        codex,
        router,
        RepairWorkspaceManager::new(settings.worktree_root.clone()),
        settings.enable_repair,
    );

    let app = Router::new()
        .route("/health", get(health))
        .route("/feishu/event", post(feishu_event))
        .with_state(AppState {
            feishu,
            orchestrator,
        });

    info!("shu bot server listening on {}", settings.server_addr);
    let listener = tokio::net::TcpListener::bind(settings.server_addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

async fn run_preflight(settings: &Settings) -> Result<()> {
    println!("== Shu Preflight ==");
    println!("配置文件: {}", settings.repo_config.display());
    println!("数据库: {}", settings.database_url);
    println!("隔离工作区根目录: {}", settings.worktree_root.display());
    println!(
        "修复模式: {}",
        if settings.enable_repair {
            "开启"
        } else {
            "关闭"
        }
    );
    println!();

    let mut failures = Vec::new();

    match Store::connect(&settings.database_url).await {
        Ok(_) => println!("[ok] SQLite 可访问"),
        Err(err) => failures.push(format!("SQLite 不可访问：{err}")),
    }

    let router = match RepoRouter::from_file(&settings.repo_config) {
        Ok(router) => {
            println!("[ok] repos.toml 可加载");
            Some(router)
        }
        Err(err) => {
            failures.push(format!(
                "仓库路由配置加载失败（{}）：{err}",
                settings.repo_config.display()
            ));
            None
        }
    };

    let workspace_manager = RepairWorkspaceManager::new(settings.worktree_root.clone());
    if let Some(router) = &router {
        for route in router.routes() {
            let label = route.label.as_deref().unwrap_or(&route.repo_path);
            let repo_path = PathBuf::from(&route.repo_path);
            if !repo_path.exists() {
                failures.push(format!(
                    "仓库 `{label}` 的路径不存在：{}",
                    repo_path.display()
                ));
                continue;
            }

            println!("[ok] 仓库 `{label}` 路径存在");

            if settings.enable_repair {
                if let Err(err) = workspace_manager.preflight_check_repo(&repo_path).await {
                    failures.push(format!(
                        "仓库 `{label}` 不满足修复模式要求：{}",
                        err.user_message()
                    ));
                } else {
                    println!("[ok] 仓库 `{label}` 支持隔离修复工作区");
                }
            }
        }
    }

    let codex = build_codex_runner(settings);
    match codex.check_account(&std::env::current_dir()?).await {
        Ok(status) if !status.requires_openai_auth || status.authenticated => {
            println!("[ok] Codex 账号状态可用");
        }
        Ok(_) => failures.push("Codex CLI 尚未登录，请先在本机完成 Codex 登录。".to_string()),
        Err(err) => failures.push(format!("Codex 账号检查失败：{err}")),
    }

    if failures.is_empty() {
        println!();
        println!("Preflight 通过，可以继续启动服务并联调飞书回调。");
        Ok(())
    } else {
        println!();
        println!("Preflight 失败：");
        for failure in &failures {
            println!("- {failure}");
        }
        bail!("preflight detected {} issue(s)", failures.len())
    }
}

fn build_codex_runner(settings: &Settings) -> CodexRunner {
    CodexRunner::new(CodexRunnerConfig {
        command: settings.codex_command.clone(),
        model: settings.codex_model.clone(),
        timeout: Duration::from_secs(settings.codex_timeout_secs),
        base_instructions: Some(
            "你是枢。你是一个帮助开发者排查和修复问题的本地工作助手。".to_string(),
        ),
        developer_instructions: Some(
            "优先根据用户上下文给出可靠结论；除非任务明确要求修复，否则默认只做检查，不修改文件。"
                .to_string(),
        ),
    })
}

fn parse_mode() -> Result<AppMode> {
    match std::env::args().nth(1).as_deref() {
        None => Ok(AppMode::Server),
        Some("preflight") => Ok(AppMode::Preflight),
        Some(other) => bail!("unsupported mode `{other}`; try `preflight` or no argument"),
    }
}

async fn health() -> impl IntoResponse {
    Json(json!({ "ok": true }))
}

async fn feishu_event(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    match state.feishu.parse_event(payload) {
        Ok(IncomingEvent::UrlVerification { challenge, token }) => {
            if let Err(err) = state.feishu.verify_token(token.as_deref()) {
                warn!("feishu verification failed: {}", err);
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": err.to_string() })),
                );
            }

            (StatusCode::OK, Json(json!({ "challenge": challenge })))
        }
        Ok(IncomingEvent::Message(event)) => {
            match state.orchestrator.process_message_event(event).await {
                Ok(ProcessOutcome::Replied {
                    repo_path,
                    codex_thread_id,
                }) => (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "repo_path": repo_path,
                        "codex_thread_id": codex_thread_id
                    })),
                ),
                Ok(ProcessOutcome::Ignored { reason }) => (
                    StatusCode::OK,
                    Json(json!({ "ok": true, "ignored": reason })),
                ),
                Err(err) => {
                    error!("failed to process feishu message event: {}", err);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": false,
                            "error": err.to_string(),
                        })),
                    )
                }
            }
        }
        Ok(IncomingEvent::Unsupported) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "ignored": "unsupported event" })),
        ),
        Err(err) => {
            error!("failed to parse feishu event: {}", err);
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
        }
    }
}

struct Settings {
    server_addr: SocketAddr,
    feishu_app_id: String,
    feishu_app_secret: String,
    feishu_api_base: String,
    feishu_verification_token: Option<String>,
    feishu_bot_name: String,
    database_url: String,
    repo_config: PathBuf,
    codex_command: String,
    codex_model: Option<String>,
    codex_timeout_secs: u64,
    worktree_root: PathBuf,
    enable_repair: bool,
}

impl Settings {
    fn from_env() -> Result<Self> {
        Ok(Self {
            server_addr: std::env::var("SHU_SERVER_ADDR")
                .unwrap_or_else(|_| "127.0.0.1:8787".to_string())
                .parse()
                .context("invalid SHU_SERVER_ADDR")?,
            feishu_app_id: required_env("SHU_FEISHU_APP_ID")?,
            feishu_app_secret: required_env("SHU_FEISHU_APP_SECRET")?,
            feishu_api_base: std::env::var("SHU_FEISHU_API_BASE")
                .unwrap_or_else(|_| "https://open.feishu.cn/open-apis".to_string()),
            feishu_verification_token: optional_env("SHU_FEISHU_VERIFICATION_TOKEN"),
            feishu_bot_name: std::env::var("SHU_FEISHU_BOT_NAME")
                .unwrap_or_else(|_| "枢".to_string()),
            database_url: std::env::var("SHU_DATABASE_URL")
                .unwrap_or_else(|_| "sqlite://shu.db".to_string()),
            repo_config: PathBuf::from(
                std::env::var("SHU_REPO_CONFIG")
                    .unwrap_or_else(|_| "./config/repos.toml".to_string()),
            ),
            codex_command: std::env::var("SHU_CODEX_COMMAND")
                .unwrap_or_else(|_| "npx -y @openai/codex@0.121.0 app-server".to_string()),
            codex_model: optional_env("SHU_CODEX_MODEL"),
            codex_timeout_secs: std::env::var("SHU_CODEX_TIMEOUT_SECS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(600),
            worktree_root: optional_env("SHU_WORKTREE_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(default_worktree_root),
            enable_repair: bool_env("SHU_ENABLE_REPAIR"),
        })
    }
}

fn required_env(key: &str) -> Result<String> {
    std::env::var(key).with_context(|| format!("missing required env {key}"))
}

fn optional_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn bool_env(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}
