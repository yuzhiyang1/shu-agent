use std::{
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use async_trait::async_trait;
use codex_app_server_protocol::{
    JSONRPCError, JSONRPCMessage, JSONRPCNotification, JSONRPCRequest, JSONRPCResponse, RequestId,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{Mutex, oneshot},
};
use tokio_util::sync::CancellationToken;

use crate::CodexRunnerError;

#[derive(Debug)]
pub enum PendingResponse {
    Result(Value),
    Error(JSONRPCError),
    Shutdown,
}

#[derive(Clone)]
pub struct JsonRpcPeer {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<RequestId, oneshot::Sender<PendingResponse>>>>,
    request_counter: Arc<AtomicI64>,
}

impl JsonRpcPeer {
    pub fn spawn(
        stdin: ChildStdin,
        stdout: ChildStdout,
        callbacks: Arc<dyn JsonRpcCallbacks>,
        cancel: CancellationToken,
    ) -> Self {
        let peer = Self {
            stdin: Arc::new(Mutex::new(stdin)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            request_counter: Arc::new(AtomicI64::new(1)),
        };

        let reader_peer = peer.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buffer = String::new();

            loop {
                buffer.clear();
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    result = reader.read_line(&mut buffer) => {
                        match result {
                            Ok(0) => break,
                            Ok(_) => {
                                let line = buffer.trim_end_matches(['\n', '\r']);
                                if line.is_empty() {
                                    continue;
                                }

                                match serde_json::from_str::<JSONRPCMessage>(line) {
                                    Ok(JSONRPCMessage::Response(response)) => {
                                        let id = response.id.clone();
                                        let result = response.result.clone();
                                        if callbacks.on_response(&reader_peer, line, &response).await.is_err() {
                                            break;
                                        }
                                        reader_peer.resolve(id, PendingResponse::Result(result)).await;
                                    }
                                    Ok(JSONRPCMessage::Error(error)) => {
                                        let id = error.id.clone();
                                        if callbacks.on_error(&reader_peer, line, &error).await.is_err() {
                                            break;
                                        }
                                        reader_peer.resolve(id, PendingResponse::Error(error)).await;
                                    }
                                    Ok(JSONRPCMessage::Request(request)) => {
                                        if callbacks.on_request(&reader_peer, line, request).await.is_err() {
                                            break;
                                        }
                                    }
                                    Ok(JSONRPCMessage::Notification(notification)) => {
                                        match callbacks.on_notification(&reader_peer, line, notification).await {
                                            Ok(true) => break,
                                            Ok(false) => {}
                                            Err(_) => break,
                                        }
                                    }
                                    Err(_) => {
                                        if callbacks.on_non_json(line).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
            }

            let _ = reader_peer.shutdown().await;
        });

        peer
    }

    pub fn next_request_id(&self) -> RequestId {
        RequestId::Integer(self.request_counter.fetch_add(1, Ordering::Relaxed))
    }

    pub async fn send<T>(&self, payload: &T) -> Result<(), CodexRunnerError>
    where
        T: Serialize + Sync,
    {
        let raw = serde_json::to_string(payload)
            .map_err(|err| CodexRunnerError::Io(io::Error::other(err.to_string())))?;
        let mut guard = self.stdin.lock().await;
        guard.write_all(raw.as_bytes()).await?;
        guard.write_all(b"\n").await?;
        guard.flush().await?;
        Ok(())
    }

    pub async fn request<R, T>(
        &self,
        request_id: RequestId,
        payload: &T,
        label: &str,
        cancel: CancellationToken,
    ) -> Result<R, CodexRunnerError>
    where
        R: DeserializeOwned,
        T: Serialize + Sync,
    {
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(request_id, sender);
        self.send(payload).await?;

        let pending = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(CodexRunnerError::Timeout(format!("{label} cancelled")));
            }
            result = receiver => result
        };

        match pending {
            Ok(PendingResponse::Result(value)) => serde_json::from_value(value).map_err(Into::into),
            Ok(PendingResponse::Error(error)) => Err(CodexRunnerError::Protocol(format!(
                "{label} failed: {}",
                error.error.message
            ))),
            Ok(PendingResponse::Shutdown) => Err(CodexRunnerError::Protocol(format!(
                "{label} interrupted by server shutdown"
            ))),
            Err(_) => Err(CodexRunnerError::Protocol(format!(
                "{label} response channel dropped"
            ))),
        }
    }

    async fn resolve(&self, request_id: RequestId, response: PendingResponse) {
        if let Some(sender) = self.pending.lock().await.remove(&request_id) {
            let _ = sender.send(response);
        }
    }

    async fn shutdown(&self) -> Result<(), CodexRunnerError> {
        let mut pending = self.pending.lock().await;
        for (_, sender) in pending.drain() {
            let _ = sender.send(PendingResponse::Shutdown);
        }
        Ok(())
    }
}

#[async_trait]
pub trait JsonRpcCallbacks: Send + Sync {
    async fn on_request(
        &self,
        peer: &JsonRpcPeer,
        raw: &str,
        request: JSONRPCRequest,
    ) -> Result<(), CodexRunnerError>;

    async fn on_response(
        &self,
        peer: &JsonRpcPeer,
        raw: &str,
        response: &JSONRPCResponse,
    ) -> Result<(), CodexRunnerError>;

    async fn on_error(
        &self,
        peer: &JsonRpcPeer,
        raw: &str,
        error: &JSONRPCError,
    ) -> Result<(), CodexRunnerError>;

    async fn on_notification(
        &self,
        peer: &JsonRpcPeer,
        raw: &str,
        notification: JSONRPCNotification,
    ) -> Result<bool, CodexRunnerError>;

    async fn on_non_json(&self, raw: &str) -> Result<(), CodexRunnerError>;
}
