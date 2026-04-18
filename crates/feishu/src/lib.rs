use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, TimeZone, Utc};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::Mutex;

#[derive(Debug, Error)]
pub enum FeishuError {
    #[error("feishu verification token mismatch")]
    VerificationTokenMismatch,
    #[error("unsupported feishu event")]
    UnsupportedEvent,
    #[error("feishu api error {code}: {message}")]
    Api { code: i64, message: String },
    #[error("malformed feishu response: {0}")]
    MalformedResponse(String),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct FeishuConfig {
    pub app_id: String,
    pub app_secret: String,
    pub api_base: String,
    pub verification_token: Option<String>,
    pub bot_name: String,
}

#[derive(Clone)]
pub struct FeishuClient {
    http: Client,
    config: FeishuConfig,
    token_cache: Arc<Mutex<Option<CachedTenantToken>>>,
}

#[derive(Debug, Clone)]
struct CachedTenantToken {
    access_token: String,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum IncomingEvent {
    UrlVerification {
        challenge: String,
        token: Option<String>,
    },
    Message(MessageEventEnvelope),
    Unsupported,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageEventEnvelope {
    pub event_id: String,
    pub token: Option<String>,
    pub message: FeishuEventMessage,
    pub sender: Option<FeishuSender>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeishuSender {
    #[serde(default)]
    pub sender_id: FeishuSenderId,
    #[serde(default)]
    pub sender_type: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FeishuSenderId {
    pub open_id: Option<String>,
    pub user_id: Option<String>,
    pub union_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeishuEventMessage {
    pub message_id: String,
    #[serde(default)]
    pub root_id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub chat_id: String,
    #[serde(default)]
    pub chat_type: Option<String>,
    #[serde(default)]
    pub message_type: Option<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub create_time: Option<String>,
    #[serde(default)]
    pub mentions: Vec<FeishuMention>,
}

impl FeishuEventMessage {
    pub fn plain_text(&self) -> String {
        extract_plain_text(&self.content)
    }

    pub fn thread_key(&self) -> String {
        self.root_id
            .clone()
            .unwrap_or_else(|| self.message_id.clone())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeishuMention {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadMessage {
    pub message_id: String,
    pub sender_name: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
    pub is_root: bool,
}

impl FeishuClient {
    pub fn new(config: FeishuConfig) -> Self {
        Self {
            http: Client::new(),
            config,
            token_cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn config(&self) -> &FeishuConfig {
        &self.config
    }

    pub fn parse_event(&self, value: Value) -> Result<IncomingEvent, FeishuError> {
        let raw: RawIncomingEvent = serde_json::from_value(value)?;

        if raw.event_type() == Some("url_verification") {
            return Ok(IncomingEvent::UrlVerification {
                challenge: raw.challenge.unwrap_or_default(),
                token: raw
                    .token
                    .or_else(|| raw.header.as_ref().and_then(|h| h.token.clone())),
            });
        }

        match raw.header.as_ref().map(|header| header.event_type.as_str()) {
            Some("im.message.receive_v1") => {
                let header = raw
                    .header
                    .ok_or_else(|| FeishuError::MalformedResponse("missing header".to_string()))?;
                let event = raw
                    .event
                    .ok_or_else(|| FeishuError::MalformedResponse("missing event".to_string()))?;

                Ok(IncomingEvent::Message(MessageEventEnvelope {
                    event_id: header.event_id,
                    token: header.token.or(raw.token),
                    message: event.message,
                    sender: Some(event.sender),
                }))
            }
            Some(_) => Ok(IncomingEvent::Unsupported),
            None => Err(FeishuError::UnsupportedEvent),
        }
    }

    pub fn verify_token(&self, token: Option<&str>) -> Result<(), FeishuError> {
        if let Some(expected) = &self.config.verification_token
            && token != Some(expected.as_str())
        {
            return Err(FeishuError::VerificationTokenMismatch);
        }

        Ok(())
    }

    pub async fn fetch_thread(
        &self,
        root_message_id: &str,
        current_message_id: &str,
    ) -> Result<Vec<ThreadMessage>, FeishuError> {
        let root = match self.get_message(root_message_id).await {
            Ok(message) => message,
            Err(err) if root_message_id != current_message_id => {
                tracing::warn!(
                    "failed to load root message {}, falling back to current message {}: {}",
                    root_message_id,
                    current_message_id,
                    err
                );
                self.get_message(current_message_id).await?
            }
            Err(err) => return Err(err),
        };

        let mut messages = vec![root.to_thread_message(true)];
        let mut replies = self.list_replies(root_message_id).await.unwrap_or_default();
        replies.sort_by_key(|reply| reply.created_at());
        messages.extend(
            replies
                .into_iter()
                .map(|reply| reply.to_thread_message(false)),
        );
        messages.sort_by_key(|message| message.created_at);
        Ok(messages)
    }

    pub async fn reply_text(&self, message_id: &str, text: &str) -> Result<(), FeishuError> {
        let body = json!({
            "msg_type": "text",
            "content": json!({ "text": text }).to_string(),
        });

        let _: Value = self
            .authed_request(
                Method::POST,
                &format!("/im/v1/messages/{message_id}/reply"),
                Some(body),
            )
            .await?;
        Ok(())
    }

    async fn get_message(&self, message_id: &str) -> Result<FeishuMessage, FeishuError> {
        let data: MessageLookupData = self
            .authed_request(Method::GET, &format!("/im/v1/messages/{message_id}"), None)
            .await?;

        data.into_message()
    }

    async fn list_replies(&self, message_id: &str) -> Result<Vec<FeishuMessage>, FeishuError> {
        let data: MessageListData = self
            .authed_request(
                Method::GET,
                &format!("/im/v1/messages/{message_id}/replies?page_size=50"),
                None,
            )
            .await?;

        Ok(data.items.unwrap_or_default())
    }

    async fn authed_request<T: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, FeishuError> {
        let token = self.tenant_access_token().await?;
        let url = format!("{}{}", self.config.api_base.trim_end_matches('/'), path);

        let mut request = self
            .http
            .request(method, &url)
            .bearer_auth(token)
            .header("Content-Type", "application/json; charset=utf-8");

        if let Some(body) = body {
            request = request.json(&body);
        }

        let response = request.send().await?;
        let payload = response.json::<ApiEnvelope<T>>().await?;
        if payload.code != 0 {
            return Err(FeishuError::Api {
                code: payload.code,
                message: payload.msg,
            });
        }

        payload
            .data
            .ok_or_else(|| FeishuError::MalformedResponse("missing data".to_string()))
    }

    async fn tenant_access_token(&self) -> Result<String, FeishuError> {
        {
            let guard = self.token_cache.lock().await;
            if let Some(cached) = guard.as_ref()
                && cached.expires_at > Utc::now() + chrono::Duration::seconds(60)
            {
                return Ok(cached.access_token.clone());
            }
        }

        let url = format!(
            "{}/auth/v3/tenant_access_token/internal",
            self.config.api_base.trim_end_matches('/')
        );
        let response = self
            .http
            .post(url)
            .json(&json!({
                "app_id": self.config.app_id,
                "app_secret": self.config.app_secret,
            }))
            .send()
            .await?;

        let payload = response.json::<TenantTokenResponse>().await?;
        if payload.code != 0 {
            return Err(FeishuError::Api {
                code: payload.code,
                message: payload.msg,
            });
        }

        let access_token = payload
            .tenant_access_token
            .ok_or_else(|| FeishuError::MalformedResponse("missing tenant_access_token".into()))?;
        let expires_in = payload.expire.unwrap_or(7200);
        let expires_at = Utc::now() + chrono::Duration::seconds(i64::from(expires_in));

        let cached = CachedTenantToken {
            access_token: access_token.clone(),
            expires_at,
        };
        *self.token_cache.lock().await = Some(cached);

        Ok(access_token)
    }
}

#[derive(Debug, Deserialize)]
struct RawIncomingEvent {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub challenge: Option<String>,
    #[serde(default)]
    pub header: Option<EventHeader>,
    #[serde(default)]
    pub event: Option<MessageReceiveEvent>,
    #[serde(rename = "type", default)]
    pub event_type: Option<String>,
}

impl RawIncomingEvent {
    fn event_type(&self) -> Option<&str> {
        self.event_type.as_deref()
    }
}

#[derive(Debug, Clone, Deserialize)]
struct EventHeader {
    pub event_id: String,
    pub event_type: String,
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct MessageReceiveEvent {
    pub message: FeishuEventMessage,
    pub sender: FeishuSender,
}

#[derive(Debug, Deserialize)]
struct ApiEnvelope<T> {
    pub code: i64,
    pub msg: String,
    pub data: Option<T>,
}

#[derive(Debug, Deserialize)]
struct TenantTokenResponse {
    pub code: i64,
    pub msg: String,
    pub tenant_access_token: Option<String>,
    #[serde(default)]
    pub expire: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct MessageLookupData {
    #[serde(default)]
    pub items: Option<Vec<FeishuMessage>>,
    #[serde(default)]
    pub item: Option<FeishuMessage>,
    #[serde(default)]
    pub message: Option<FeishuMessage>,
}

impl MessageLookupData {
    fn into_message(self) -> Result<FeishuMessage, FeishuError> {
        self.item
            .or(self.message)
            .or_else(|| self.items.and_then(|mut items| items.drain(..).next()))
            .ok_or_else(|| FeishuError::MalformedResponse("message payload empty".to_string()))
    }
}

#[derive(Debug, Deserialize)]
struct MessageListData {
    #[serde(default)]
    pub items: Option<Vec<FeishuMessage>>,
}

#[derive(Debug, Clone, Deserialize)]
struct FeishuMessage {
    pub message_id: String,
    #[serde(default)]
    pub body: Option<FeishuMessageBody>,
    #[serde(default)]
    pub sender: Option<FeishuMessageSender>,
    #[serde(default)]
    pub create_time: Option<String>,
}

impl FeishuMessage {
    fn created_at(&self) -> DateTime<Utc> {
        self.create_time
            .as_deref()
            .and_then(parse_feishu_timestamp)
            .unwrap_or_else(Utc::now)
    }

    fn to_thread_message(&self, is_root: bool) -> ThreadMessage {
        ThreadMessage {
            message_id: self.message_id.clone(),
            sender_name: self
                .sender
                .as_ref()
                .and_then(|sender| sender.sender_type.as_deref().map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_string()),
            text: self
                .body
                .as_ref()
                .map(|body| extract_plain_text(&body.content))
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "<empty message>".to_string()),
            created_at: self.created_at(),
            is_root,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct FeishuMessageSender {
    #[serde(default)]
    pub sender_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct FeishuMessageBody {
    #[serde(default)]
    pub content: String,
}

fn extract_plain_text(raw_content: &str) -> String {
    let value = match serde_json::from_str::<Value>(raw_content) {
        Ok(value) => value,
        Err(_) => return raw_content.to_string(),
    };

    if let Some(text) = value.get("text").and_then(Value::as_str) {
        return text.to_string();
    }

    if let Some(blocks) = value
        .get("post")
        .and_then(|post| post.get("zh_cn"))
        .and_then(|zh| zh.get("content"))
        .and_then(Value::as_array)
    {
        let mut pieces = Vec::new();
        for block in blocks {
            if let Some(items) = block.as_array() {
                for item in items {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        pieces.push(text.to_string());
                    }
                }
            }
        }
        if !pieces.is_empty() {
            return pieces.join("");
        }
    }

    raw_content.to_string()
}

fn parse_feishu_timestamp(value: &str) -> Option<DateTime<Utc>> {
    let millis = value.parse::<i64>().ok()?;
    Utc.timestamp_millis_opt(millis).single()
}
