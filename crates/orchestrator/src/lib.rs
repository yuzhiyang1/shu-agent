mod config;
mod prompt_builder;
mod repair_workspace;

use std::path::{Path, PathBuf};

use anyhow::Result;
use codex_runner::{CodexExecutionMode, CodexRunRequest, CodexRunner, CodexRunnerError};
pub use config::{RepoRoute, RepoRouter, RepoRouterConfig};
use feishu::{FeishuClient, MessageEventEnvelope};
pub use repair_workspace::{
    PreparedRepairWorkspace, RepairWorkspaceError, RepairWorkspaceManager, default_worktree_root,
};
use store::{NewRunRecord, Store};
use tracing::{info, warn};

#[derive(Clone)]
pub struct Orchestrator {
    feishu: FeishuClient,
    store: Store,
    codex: CodexRunner,
    router: RepoRouter,
    workspace_manager: RepairWorkspaceManager,
    enable_repair: bool,
}

#[derive(Debug)]
pub enum ProcessOutcome {
    Replied {
        repo_path: String,
        codex_thread_id: String,
    },
    Ignored {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserIntent {
    Diagnose,
    Repair,
}

struct ExecutionTarget {
    repo_path: PathBuf,
    had_existing_changes: bool,
}

impl Orchestrator {
    pub fn new(
        feishu: FeishuClient,
        store: Store,
        codex: CodexRunner,
        router: RepoRouter,
        workspace_manager: RepairWorkspaceManager,
        enable_repair: bool,
    ) -> Self {
        Self {
            feishu,
            store,
            codex,
            router,
            workspace_manager,
            enable_repair,
        }
    }

    pub async fn process_message_event(
        &self,
        event: MessageEventEnvelope,
    ) -> Result<ProcessOutcome> {
        self.feishu.verify_token(event.token.as_deref())?;

        if !self.store.record_event_if_new(&event.event_id).await? {
            return Ok(ProcessOutcome::Ignored {
                reason: "duplicate event".to_string(),
            });
        }

        if !should_trigger(&event, self.feishu.config().bot_name.as_str()) {
            return Ok(ProcessOutcome::Ignored {
                reason: "message did not target shu".to_string(),
            });
        }

        let thread_key = event.message.thread_key();
        let root_message_id = event
            .message
            .root_id
            .clone()
            .unwrap_or_else(|| event.message.message_id.clone());
        let reply_target = event
            .message
            .root_id
            .as_deref()
            .unwrap_or(&event.message.message_id);

        let thread_messages = self
            .feishu
            .fetch_thread(&root_message_id, &event.message.message_id)
            .await?;
        let transcript = thread_messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        let binding = self
            .store
            .get_binding(&event.message.chat_id, &thread_key)
            .await?;
        let latest_successful_run = self
            .store
            .latest_successful_run(&event.message.chat_id, &thread_key)
            .await?;
        let intent = detect_intent(&event.message.plain_text());

        let resolved_repo = if let Some(binding) = &binding {
            binding.repo_path.clone()
        } else if let Some(route) = self.router.resolve(&event.message.chat_id, &transcript) {
            route.repo_path.clone()
        } else {
            return self
                .notify_and_ignore(
                    reply_target,
                    "未匹配到本地仓库，请先在 repos.toml 中配置 chat_id 或关键词路由。",
                    "repository route not found",
                )
                .await;
        };

        if !Path::new(&resolved_repo).exists() {
            let message = format!(
                "配置的仓库路径不存在：`{resolved_repo}`。\n请检查 repos.toml 中的 repo_path 配置。"
            );
            return self
                .notify_and_ignore(reply_target, &message, "repository path missing")
                .await;
        }

        if intent == UserIntent::Repair && !self.enable_repair {
            return self
                .notify_and_ignore(
                    reply_target,
                    "当前未开启自动修复能力。请先在环境变量中设置 `SHU_ENABLE_REPAIR=true`，再明确发送“继续修复”。",
                    "repair is disabled",
                )
                .await;
        }

        if intent == UserIntent::Repair && binding.is_none() && latest_successful_run.is_none() {
            return self
                .notify_and_ignore(
                    reply_target,
                    "当前话题还没有已有的 Codex 诊断上下文。请先 @枢 进行一次排查，再发送“继续修复”。",
                    "repair requested without prior diagnosis",
                )
                .await;
        }

        let execution_target = match intent {
            UserIntent::Diagnose => ExecutionTarget {
                repo_path: PathBuf::from(&resolved_repo),
                had_existing_changes: false,
            },
            UserIntent::Repair => match self
                .workspace_manager
                .prepare(
                    Path::new(&resolved_repo),
                    &event.message.chat_id,
                    &thread_key,
                )
                .await
            {
                Ok(workspace) => {
                    if workspace.reused_existing && workspace.has_uncommitted_changes {
                        warn!(
                            chat_id = %event.message.chat_id,
                            thread_key = %thread_key,
                            execution_path = %workspace.path.display(),
                            "reusing existing dirty repair workspace"
                        );
                    }
                    ExecutionTarget {
                        repo_path: workspace.path,
                        had_existing_changes: workspace.has_uncommitted_changes,
                    }
                }
                Err(err) => {
                    self.store
                        .record_run(NewRunRecord {
                            chat_id: &event.message.chat_id,
                            thread_key: &thread_key,
                            mode: intent.as_str(),
                            repo_path: &resolved_repo,
                            execution_path: &resolved_repo,
                            codex_thread_id: latest_successful_run
                                .as_ref()
                                .and_then(|run| run.codex_thread_id.as_deref())
                                .or_else(|| {
                                    binding.as_ref().map(|item| item.codex_thread_id.as_str())
                                }),
                            summary: None,
                            status: "failed",
                            error_message: Some(&err.to_string()),
                        })
                        .await?;
                    return self
                        .notify_and_ignore(
                            reply_target,
                            &err.user_message(),
                            "repair workspace unavailable",
                        )
                        .await;
                }
            },
        };

        let prior_thread_id = latest_successful_run
            .as_ref()
            .and_then(|run| run.codex_thread_id.clone())
            .or_else(|| binding.as_ref().map(|item| item.codex_thread_id.clone()));

        let (mode, prompt) = match intent {
            UserIntent::Diagnose => (
                CodexExecutionMode::Diagnose,
                prompt_builder::build_bug_check_prompt(&thread_messages),
            ),
            UserIntent::Repair => (
                CodexExecutionMode::Repair,
                build_repair_prompt(
                    &event.message.plain_text(),
                    execution_target.had_existing_changes,
                ),
            ),
        };

        let result = match self
            .codex
            .run(CodexRunRequest {
                repo_path: execution_target.repo_path.clone(),
                prompt,
                prior_thread_id: prior_thread_id.clone(),
                mode,
            })
            .await
        {
            Ok(result) => result,
            Err(err) => {
                self.store
                    .record_run(NewRunRecord {
                        chat_id: &event.message.chat_id,
                        thread_key: &thread_key,
                        mode: intent.as_str(),
                        repo_path: &resolved_repo,
                        execution_path: execution_target.repo_path.to_string_lossy().as_ref(),
                        codex_thread_id: prior_thread_id.as_deref(),
                        summary: None,
                        status: "failed",
                        error_message: Some(&err.to_string()),
                    })
                    .await?;
                let failure_message = render_execution_failure(&err);
                return self
                    .notify_and_ignore(reply_target, &failure_message, "codex execution failed")
                    .await;
            }
        };

        self.store
            .upsert_binding(
                &event.message.chat_id,
                &thread_key,
                &resolved_repo,
                &result.thread_id,
                Some(&result.summary),
            )
            .await?;
        self.store
            .record_run(NewRunRecord {
                chat_id: &event.message.chat_id,
                thread_key: &thread_key,
                mode: intent.as_str(),
                repo_path: &resolved_repo,
                execution_path: execution_target.repo_path.to_string_lossy().as_ref(),
                codex_thread_id: Some(&result.thread_id),
                summary: Some(&result.summary),
                status: "succeeded",
                error_message: None,
            })
            .await?;

        let reply = render_reply(
            &resolved_repo,
            execution_target.repo_path.to_string_lossy().as_ref(),
            &result.summary,
            intent,
        );
        self.feishu.reply_text(reply_target, &reply).await?;

        info!(
            chat_id = %event.message.chat_id,
            thread_key = %thread_key,
            repo_path = %resolved_repo,
            execution_path = %execution_target.repo_path.display(),
            intent = ?intent,
            "shu finished a codex workflow"
        );

        Ok(ProcessOutcome::Replied {
            repo_path: resolved_repo,
            codex_thread_id: result.thread_id,
        })
    }

    async fn notify_and_ignore(
        &self,
        reply_target: &str,
        message: &str,
        reason: &str,
    ) -> Result<ProcessOutcome> {
        self.feishu.reply_text(reply_target, message).await?;
        Ok(ProcessOutcome::Ignored {
            reason: reason.to_string(),
        })
    }
}

fn should_trigger(event: &MessageEventEnvelope, bot_name: &str) -> bool {
    let text = event.message.plain_text();
    let mentioned = !event.message.mentions.is_empty();
    let direct_chat = event.message.chat_type.as_deref() == Some("p2p");

    direct_chat || mentioned || text.contains(bot_name)
}

fn detect_intent(text: &str) -> UserIntent {
    let normalized = text.to_lowercase();
    if normalized.contains("继续修复")
        || normalized.contains("帮我修复")
        || normalized.contains("修复一下")
        || normalized.contains("直接修")
        || normalized.contains("继续改")
    {
        UserIntent::Repair
    } else {
        UserIntent::Diagnose
    }
}

fn build_repair_prompt(user_message: &str, had_existing_changes: bool) -> String {
    let mut prompt = String::from(
        "请继续基于当前话题和已有上下文直接修复问题。可以修改当前工作区文件，但不要离开当前仓库。\n",
    );
    if had_existing_changes {
        prompt.push_str(
            "\n注意：当前隔离工作区已经存在未提交改动，请在这个连续上下文上继续处理，不要回退已有修改。\n",
        );
    }
    prompt.push_str(&format!(
        "\n用户的最新要求是：{user_message}\n\n完成后请输出：\n## 已修改\n## 验证建议\n## 风险"
    ));
    prompt
}

fn render_reply(
    repo_path: &str,
    execution_path: &str,
    summary: &str,
    intent: UserIntent,
) -> String {
    let prefix = match intent {
        UserIntent::Diagnose => format!("已在仓库 `{repo_path}` 中完成第一轮排查。\n\n"),
        UserIntent::Repair if repo_path == execution_path => {
            format!("已在仓库 `{repo_path}` 中执行继续修复。\n\n")
        }
        UserIntent::Repair => {
            format!("已在仓库 `{repo_path}` 的隔离工作区 `{execution_path}` 中执行继续修复。\n\n")
        }
    };

    let mut reply = prefix;
    let normalized = summary.trim();
    if normalized.is_empty() {
        reply.push_str("Codex 没有返回有效结论，请查看本地日志继续排查。");
    } else {
        reply.push_str(normalized);
    }

    const MAX_REPLY_LEN: usize = 3500;
    if reply.chars().count() > MAX_REPLY_LEN {
        let truncated = reply.chars().take(MAX_REPLY_LEN).collect::<String>();
        format!("{truncated}\n\n[内容已截断，请查看本地日志获取完整输出]")
    } else {
        reply
    }
}

fn render_execution_failure(error: &CodexRunnerError) -> String {
    match error {
        CodexRunnerError::AuthRequired => {
            "本次执行失败：当前 Codex CLI 尚未登录。请先在本机完成 Codex 登录，再重试。".to_string()
        }
        _ => format!(
            "本次执行失败：Codex 在本地运行时返回错误。\n\n详情：{error}\n\n请查看本地日志后重试。"
        ),
    }
}

impl UserIntent {
    fn as_str(self) -> &'static str {
        match self {
            Self::Diagnose => "diagnose",
            Self::Repair => "repair",
        }
    }
}
