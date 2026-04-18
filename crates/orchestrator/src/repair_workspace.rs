use std::{
    env, fmt,
    path::{Path, PathBuf},
    process::Stdio,
};

use thiserror::Error;
use tokio::{fs, process::Command};

#[derive(Debug, Clone)]
pub struct PreparedRepairWorkspace {
    pub path: PathBuf,
    pub reused_existing: bool,
    pub has_uncommitted_changes: bool,
}

#[derive(Debug, Clone)]
pub struct RepairWorkspaceManager {
    root: PathBuf,
}

#[derive(Debug, Error)]
pub enum RepairWorkspaceError {
    #[error("base repository does not exist: {0}")]
    MissingRepo(PathBuf),
    #[error("git is not available: {0}")]
    GitUnavailable(String),
    #[error("repository is not a valid git worktree: {0}")]
    InvalidRepository(String),
    #[error("failed to prepare repair workspace: {0}")]
    PrepareFailed(String),
    #[error("failed to inspect repair workspace status: {0}")]
    StatusFailed(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl RepairWorkspaceError {
    pub fn user_message(&self) -> String {
        match self {
            Self::MissingRepo(path) => {
                format!(
                    "修复失败：目标仓库不存在：`{}`。请检查 repos.toml 中的路径配置。",
                    path.display()
                )
            }
            Self::GitUnavailable(details) => format!(
                "修复失败：本机无法调用 `git`。请确认 Git 已安装并且在 PATH 中。\n\n详情：{details}"
            ),
            Self::InvalidRepository(details) => format!(
                "修复失败：目标目录不是可用的 Git 仓库或隔离工作区状态异常。\n\n详情：{details}"
            ),
            Self::PrepareFailed(details) => {
                format!("修复失败：隔离工作区创建失败，已阻止直接写入主工作区。\n\n详情：{details}")
            }
            Self::StatusFailed(details) => {
                format!("修复失败：隔离工作区已创建，但无法确认当前仓库状态。\n\n详情：{details}")
            }
            Self::Io(err) => format!("修复失败：本地文件系统操作异常。\n\n详情：{err}"),
        }
    }
}

impl RepairWorkspaceManager {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn default_root() -> PathBuf {
        dirs::data_local_dir()
            .or_else(|| env::current_dir().ok())
            .unwrap_or_else(env::temp_dir)
            .join("shu-agent")
            .join("worktrees")
    }

    pub async fn prepare(
        &self,
        repo_path: &Path,
        chat_id: &str,
        thread_key: &str,
    ) -> Result<PreparedRepairWorkspace, RepairWorkspaceError> {
        if !repo_path.exists() {
            return Err(RepairWorkspaceError::MissingRepo(repo_path.to_path_buf()));
        }

        self.ensure_git_repo(repo_path).await?;

        let workspace_path = self.workspace_path(repo_path, chat_id, thread_key);
        let reused_existing = workspace_path.exists();

        if reused_existing {
            self.ensure_git_repo(&workspace_path).await.map_err(|err| {
                RepairWorkspaceError::InvalidRepository(format!(
                    "已存在的隔离工作区 `{}` 不可用：{}",
                    workspace_path.display(),
                    err
                ))
            })?;
        } else {
            if let Some(parent) = workspace_path.parent() {
                fs::create_dir_all(parent).await?;
            }

            self.run_git(
                repo_path,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    workspace_path.to_string_lossy().as_ref(),
                    "HEAD",
                ],
            )
            .await
            .map_err(|err| {
                RepairWorkspaceError::PrepareFailed(format!(
                    "无法为话题创建隔离工作区 `{}`：{}",
                    workspace_path.display(),
                    err
                ))
            })?;
        }

        let has_uncommitted_changes =
            self.workspace_is_dirty(&workspace_path)
                .await
                .map_err(|err| {
                    RepairWorkspaceError::StatusFailed(format!(
                        "无法检查隔离工作区 `{}` 的状态：{}",
                        workspace_path.display(),
                        err
                    ))
                })?;

        Ok(PreparedRepairWorkspace {
            path: workspace_path,
            reused_existing,
            has_uncommitted_changes,
        })
    }

    pub async fn preflight_check_repo(&self, repo_path: &Path) -> Result<(), RepairWorkspaceError> {
        if !repo_path.exists() {
            return Err(RepairWorkspaceError::MissingRepo(repo_path.to_path_buf()));
        }

        self.ensure_git_repo(repo_path).await?;
        if let Some(parent) = self
            .workspace_path(repo_path, "preflight", "check")
            .parent()
        {
            fs::create_dir_all(parent).await?;
        }
        Ok(())
    }

    fn workspace_path(&self, repo_path: &Path, chat_id: &str, thread_key: &str) -> PathBuf {
        let repo_name = repo_path
            .file_name()
            .and_then(|value| value.to_str())
            .map(sanitize_component)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "repo".to_string());
        let workspace_name = sanitize_component(&format!("{chat_id}-{thread_key}"));
        self.root.join(repo_name).join(workspace_name)
    }

    async fn ensure_git_repo(&self, path: &Path) -> Result<(), RepairWorkspaceError> {
        self.run_git(path, &["rev-parse", "--is-inside-work-tree"])
            .await
            .map(|_| ())
            .map_err(|err| RepairWorkspaceError::InvalidRepository(err.to_string()))
    }

    async fn workspace_is_dirty(&self, path: &Path) -> Result<bool, GitCommandError> {
        let output = self.run_git(path, &["status", "--short"]).await?;
        Ok(!output.trim().is_empty())
    }

    async fn run_git(&self, path: &Path, args: &[&str]) -> Result<String, GitCommandError> {
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()
            .await
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    GitCommandError::Unavailable(err.to_string())
                } else {
                    GitCommandError::Io(err)
                }
            })?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(GitCommandError::Failed(stderr))
        }
    }
}

#[derive(Debug)]
enum GitCommandError {
    Unavailable(String),
    Failed(String),
    Io(std::io::Error),
}

impl fmt::Display for GitCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(details) => write!(f, "git 不可用：{details}"),
            Self::Failed(details) => write!(f, "{details}"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for GitCommandError {}

fn sanitize_component(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => ch,
            _ => '-',
        })
        .collect::<String>();

    let collapsed = sanitized
        .split('-')
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>()
        .join("-");

    let candidate = if collapsed.is_empty() {
        "thread".to_string()
    } else {
        collapsed
    };

    const MAX_LEN: usize = 96;
    if candidate.len() > MAX_LEN {
        candidate[..MAX_LEN].to_string()
    } else {
        candidate
    }
}

pub fn default_worktree_root() -> PathBuf {
    RepairWorkspaceManager::default_root()
}
