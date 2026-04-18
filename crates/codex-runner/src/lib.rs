mod jsonrpc;

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use async_trait::async_trait;
use codex_app_server_protocol::{
    AskForApproval as AppAskForApproval, ClientInfo, ClientNotification, ClientRequest,
    GetAccountParams, GetAccountResponse, InitializeCapabilities, InitializeParams,
    InitializeResponse, JSONRPCError, JSONRPCNotification, JSONRPCRequest, JSONRPCResponse,
    RequestId, SandboxMode as AppSandboxMode, ThreadForkParams, ThreadForkResponse,
    ThreadStartParams, ThreadStartResponse, TurnCompletedNotification, TurnStartParams,
    TurnStartResponse, UserInput,
};
use codex_protocol::protocol::{AgentMessageDeltaEvent, AgentMessageEvent, ErrorEvent, EventMsg};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{Mutex, Notify},
};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::jsonrpc::{JsonRpcCallbacks, JsonRpcPeer};

#[derive(Debug, Error)]
pub enum CodexRunnerError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("codex auth required")]
    AuthRequired,
    #[error("{0}")]
    Protocol(String),
    #[error("{0}")]
    Timeout(String),
}

#[derive(Debug, Clone)]
pub struct CodexRunnerConfig {
    pub command: String,
    pub model: Option<String>,
    pub timeout: Duration,
    pub base_instructions: Option<String>,
    pub developer_instructions: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CodexRunRequest {
    pub repo_path: PathBuf,
    pub prompt: String,
    pub prior_thread_id: Option<String>,
    pub mode: CodexExecutionMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexCheckResult {
    pub thread_id: String,
    pub summary: String,
    pub messages: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexAccountStatus {
    pub authenticated: bool,
    pub requires_openai_auth: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum CodexExecutionMode {
    Diagnose,
    Repair,
}

#[derive(Clone)]
pub struct CodexRunner {
    config: CodexRunnerConfig,
}

impl CodexRunner {
    pub fn new(config: CodexRunnerConfig) -> Self {
        Self { config }
    }

    pub async fn check_account(&self, cwd: &Path) -> Result<CodexAccountStatus, CodexRunnerError> {
        let callbacks = Arc::new(NoopCallbacks);
        let (mut child, client, cancel) = self.spawn_client(cwd, callbacks).await?;
        let account = client.get_account().await?;

        cancel.cancel();
        let _ = child.kill().await;

        Ok(CodexAccountStatus {
            authenticated: account.account.is_some(),
            requires_openai_auth: account.requires_openai_auth,
        })
    }

    pub async fn run(
        &self,
        request: CodexRunRequest,
    ) -> Result<CodexCheckResult, CodexRunnerError> {
        let collector = Arc::new(CollectorCallbacks::default());
        let (mut child, client, cancel) = self
            .spawn_client(&request.repo_path, collector.clone())
            .await?;
        let account = client.get_account().await?;
        if account.requires_openai_auth && account.account.is_none() {
            return Err(CodexRunnerError::AuthRequired);
        }

        let start_params = self.build_thread_start_params(&request.repo_path, request.mode);
        let thread_id = if let Some(previous_thread_id) = request.prior_thread_id {
            client
                .thread_fork(fork_params_from(previous_thread_id, start_params))
                .await?
                .thread
                .id
        } else {
            client.thread_start(start_params).await?.thread.id
        };

        collector.set_thread_id(thread_id.clone()).await;
        client.turn_start(thread_id.clone(), request.prompt).await?;

        tokio::time::timeout(self.config.timeout, collector.wait_for_completion())
            .await
            .map_err(|_| CodexRunnerError::Timeout("codex turn timed out".to_string()))?;

        cancel.cancel();
        let _ = child.kill().await;

        Ok(CodexCheckResult {
            thread_id,
            summary: collector.summary().await,
            messages: collector.messages().await,
            errors: collector.errors().await,
        })
    }

    async fn spawn_client(
        &self,
        cwd: &Path,
        callbacks: Arc<dyn JsonRpcCallbacks>,
    ) -> Result<(tokio::process::Child, AppServerClient, CancellationToken), CodexRunnerError> {
        let (program, args) = split_command_line(&self.config.command)?;
        let cancel = CancellationToken::new();

        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(cwd)
            .env("NO_COLOR", "1")
            .env("NODE_NO_WARNINGS", "1")
            .env("NPM_CONFIG_LOGLEVEL", "error")
            .kill_on_drop(true);

        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodexRunnerError::Io(io::Error::other("missing codex stdin")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodexRunnerError::Io(io::Error::other("missing codex stdout")))?;

        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!("codex stderr: {}", line);
                }
            });
        }

        let peer = JsonRpcPeer::spawn(stdin, stdout, callbacks, cancel.clone());
        let client = AppServerClient::new(peer.clone(), cancel.clone());
        client.initialize().await?;
        Ok((child, client, cancel))
    }

    fn build_thread_start_params(&self, cwd: &Path, mode: CodexExecutionMode) -> ThreadStartParams {
        let (sandbox, developer_instructions) = match mode {
            CodexExecutionMode::Diagnose => (
                AppSandboxMode::ReadOnly,
                self.config.developer_instructions.clone(),
            ),
            CodexExecutionMode::Repair => {
                let mut instructions = self
                    .config
                    .developer_instructions
                    .clone()
                    .unwrap_or_default();
                if !instructions.is_empty() {
                    instructions.push('\n');
                }
                instructions.push_str(
                    "本次任务允许修改当前仓库文件，但不要离开当前工作区；完成后请总结修改内容和残留风险。",
                );
                (AppSandboxMode::WorkspaceWrite, Some(instructions))
            }
        };

        ThreadStartParams {
            model: self.config.model.clone(),
            cwd: Some(cwd.to_string_lossy().to_string()),
            approval_policy: Some(AppAskForApproval::Never),
            sandbox: Some(sandbox),
            base_instructions: self.config.base_instructions.clone(),
            developer_instructions,
            ..Default::default()
        }
    }
}

#[derive(Default)]
struct CollectorCallbacks {
    thread_id: Mutex<Option<String>>,
    latest_message: Mutex<String>,
    streamed_message: Mutex<String>,
    messages: Mutex<Vec<String>>,
    errors: Mutex<Vec<String>>,
    done: Notify,
    completed: AtomicBool,
}

impl CollectorCallbacks {
    async fn set_thread_id(&self, thread_id: String) {
        *self.thread_id.lock().await = Some(thread_id);
    }

    async fn wait_for_completion(&self) {
        if self.completed.load(Ordering::SeqCst) {
            return;
        }

        self.done.notified().await;
    }

    async fn summary(&self) -> String {
        let latest = self.latest_message.lock().await.clone();
        if !latest.trim().is_empty() {
            return latest;
        }

        let streamed = self.streamed_message.lock().await.clone();
        if !streamed.trim().is_empty() {
            return streamed;
        }

        let errors = self.errors.lock().await.clone();
        if errors.is_empty() {
            "Codex 没有返回有效结论。".to_string()
        } else {
            errors.join("\n")
        }
    }

    async fn messages(&self) -> Vec<String> {
        self.messages.lock().await.clone()
    }

    async fn errors(&self) -> Vec<String> {
        self.errors.lock().await.clone()
    }
}

#[derive(Debug, Deserialize)]
struct CodexNotificationParams {
    msg: EventMsg,
}

#[async_trait]
impl JsonRpcCallbacks for CollectorCallbacks {
    async fn on_request(
        &self,
        peer: &JsonRpcPeer,
        _raw: &str,
        request: JSONRPCRequest,
    ) -> Result<(), CodexRunnerError> {
        let response = JSONRPCResponse {
            id: request.id,
            result: Value::Null,
        };
        peer.send(&response).await
    }

    async fn on_response(
        &self,
        _peer: &JsonRpcPeer,
        _raw: &str,
        _response: &JSONRPCResponse,
    ) -> Result<(), CodexRunnerError> {
        Ok(())
    }

    async fn on_error(
        &self,
        _peer: &JsonRpcPeer,
        _raw: &str,
        error: &JSONRPCError,
    ) -> Result<(), CodexRunnerError> {
        self.errors.lock().await.push(error.error.message.clone());
        Ok(())
    }

    async fn on_notification(
        &self,
        _peer: &JsonRpcPeer,
        _raw: &str,
        notification: JSONRPCNotification,
    ) -> Result<bool, CodexRunnerError> {
        match notification.method.as_str() {
            "codex/event" => {
                if let Some(params) = notification.params
                    && let Ok(event) = serde_json::from_value::<CodexNotificationParams>(params)
                {
                    match event.msg {
                        EventMsg::AgentMessage(AgentMessageEvent { message, .. }) => {
                            *self.latest_message.lock().await = message.clone();
                            self.messages.lock().await.push(message);
                        }
                        EventMsg::AgentMessageDelta(AgentMessageDeltaEvent { delta }) => {
                            self.streamed_message.lock().await.push_str(&delta);
                        }
                        EventMsg::Error(ErrorEvent { message, .. }) => {
                            self.errors.lock().await.push(message);
                        }
                        _ => {}
                    }
                }
                Ok(false)
            }
            "turn/completed" => {
                let _ = serde_json::from_value::<TurnCompletedNotification>(
                    notification.params.unwrap_or(Value::Null),
                );
                self.completed.store(true, Ordering::SeqCst);
                self.done.notify_waiters();
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn on_non_json(&self, raw: &str) -> Result<(), CodexRunnerError> {
        debug!("non-json codex output: {}", raw);
        Ok(())
    }
}

struct AppServerClient {
    rpc: JsonRpcPeer,
    cancel: CancellationToken,
}

impl AppServerClient {
    fn new(rpc: JsonRpcPeer, cancel: CancellationToken) -> Self {
        Self { rpc, cancel }
    }

    async fn initialize(&self) -> Result<(), CodexRunnerError> {
        let request = ClientRequest::Initialize {
            request_id: self.rpc.next_request_id(),
            params: InitializeParams {
                client_info: ClientInfo {
                    name: "shu-codex-runner".to_string(),
                    title: None,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                },
                capabilities: Some(InitializeCapabilities {
                    experimental_api: true,
                    ..Default::default()
                }),
            },
        };
        self.send_request::<InitializeResponse>(request, "initialize")
            .await?;
        self.rpc.send(&ClientNotification::Initialized).await
    }

    async fn get_account(&self) -> Result<GetAccountResponse, CodexRunnerError> {
        let request = ClientRequest::GetAccount {
            request_id: self.rpc.next_request_id(),
            params: GetAccountParams {
                refresh_token: false,
            },
        };
        self.send_request(request, "account/read").await
    }

    async fn thread_start(
        &self,
        params: ThreadStartParams,
    ) -> Result<ThreadStartResponse, CodexRunnerError> {
        let request = ClientRequest::ThreadStart {
            request_id: self.rpc.next_request_id(),
            params,
        };
        self.send_request(request, "thread/start").await
    }

    async fn thread_fork(
        &self,
        params: ThreadForkParams,
    ) -> Result<ThreadForkResponse, CodexRunnerError> {
        let request = ClientRequest::ThreadFork {
            request_id: self.rpc.next_request_id(),
            params,
        };
        self.send_request(request, "thread/fork").await
    }

    async fn turn_start(
        &self,
        thread_id: String,
        prompt: String,
    ) -> Result<TurnStartResponse, CodexRunnerError> {
        let request = ClientRequest::TurnStart {
            request_id: self.rpc.next_request_id(),
            params: TurnStartParams {
                thread_id,
                input: vec![UserInput::Text {
                    text: prompt,
                    text_elements: vec![],
                }],
                collaboration_mode: None,
                ..Default::default()
            },
        };
        self.send_request(request, "turn/start").await
    }

    async fn send_request<R>(
        &self,
        request: ClientRequest,
        label: &str,
    ) -> Result<R, CodexRunnerError>
    where
        R: for<'de> Deserialize<'de>,
    {
        let request_id = request_id(&request);
        self.rpc
            .request(request_id, &request, label, self.cancel.clone())
            .await
    }
}

struct NoopCallbacks;

#[async_trait]
impl JsonRpcCallbacks for NoopCallbacks {
    async fn on_request(
        &self,
        peer: &JsonRpcPeer,
        _raw: &str,
        request: JSONRPCRequest,
    ) -> Result<(), CodexRunnerError> {
        let response = JSONRPCResponse {
            id: request.id,
            result: Value::Null,
        };
        peer.send(&response).await
    }

    async fn on_response(
        &self,
        _peer: &JsonRpcPeer,
        _raw: &str,
        _response: &JSONRPCResponse,
    ) -> Result<(), CodexRunnerError> {
        Ok(())
    }

    async fn on_error(
        &self,
        _peer: &JsonRpcPeer,
        _raw: &str,
        _error: &JSONRPCError,
    ) -> Result<(), CodexRunnerError> {
        Ok(())
    }

    async fn on_notification(
        &self,
        _peer: &JsonRpcPeer,
        _raw: &str,
        _notification: JSONRPCNotification,
    ) -> Result<bool, CodexRunnerError> {
        Ok(false)
    }

    async fn on_non_json(&self, raw: &str) -> Result<(), CodexRunnerError> {
        debug!("non-json codex output: {}", raw);
        Ok(())
    }
}

fn fork_params_from(thread_id: String, params: ThreadStartParams) -> ThreadForkParams {
    ThreadForkParams {
        thread_id,
        model: params.model,
        model_provider: params.model_provider,
        cwd: params.cwd,
        approval_policy: params.approval_policy,
        sandbox: params.sandbox,
        config: params.config,
        base_instructions: params.base_instructions,
        developer_instructions: params.developer_instructions,
        service_tier: params.service_tier,
        ..Default::default()
    }
}

fn request_id(request: &ClientRequest) -> RequestId {
    match request {
        ClientRequest::Initialize { request_id, .. }
        | ClientRequest::GetAccount { request_id, .. }
        | ClientRequest::ThreadStart { request_id, .. }
        | ClientRequest::ThreadFork { request_id, .. }
        | ClientRequest::TurnStart { request_id, .. } => request_id.clone(),
        _ => unreachable!("unsupported client request in shu codex runner"),
    }
}

fn split_command_line(command: &str) -> Result<(String, Vec<String>), CodexRunnerError> {
    #[cfg(windows)]
    let parts = winsplit::split(command);
    #[cfg(not(windows))]
    let parts = shlex::split(command)
        .ok_or_else(|| CodexRunnerError::Protocol("invalid codex command".to_string()))?;

    if parts.is_empty() {
        return Err(CodexRunnerError::Protocol(
            "empty codex command".to_string(),
        ));
    }

    let mut parts = parts;
    let program = parts.remove(0);
    Ok((program, parts))
}
