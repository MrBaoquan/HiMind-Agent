//! Text-only iLink transport. Protocol reference: TencentCloud/octop-gateway,
//! f7b419dc61e62b1387ed8196e94d572097662f75 (MIT, Copyright (c) 2026 Octop).
//! See the task's Octop source-index/reuse-review for exact source attribution.
//! This client does not own polling, cursors, retries, identity or execution.

use std::fmt;
use std::io::Read;
use std::time::Duration;

use base64::Engine;
use reqwest::blocking::{Client, Response};
use reqwest::Url;
use serde_json::{json, Value};

#[path = "weixin_file.rs"]
mod weixin_file;

const OFFICIAL_ORIGIN: &str = "https://ilinkai.weixin.qq.com/";
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SECRET_BYTES: usize = 16 * 1024;
const MAX_LONG_POLL_MS: u32 = 60_000;
const CHANNEL_VERSION: &str = "2.2.0";
/// Conservative upstream client limit; the host renders and freezes each part.
pub const WEIXIN_TEXT_LIMIT: usize = 2000;

// Intentionally no Debug or Serialize: tokens must go through the host broker.
pub struct WeixinToken(String);
pub struct WeixinContextToken(String);
pub struct PairingCode(String);

macro_rules! secret_string {
    ($name:ident) => {
        impl $name {
            pub fn new(value: String) -> Result<Self, WeixinError> {
                validate_nonempty(&value, MAX_SECRET_BYTES)?;
                Ok(Self(value))
            }

            /// Explicit access for the credential broker or transport only.
            pub fn expose_secret(&self) -> &str {
                &self.0
            }
        }
    };
}
secret_string!(WeixinToken);
secret_string!(WeixinContextToken);
secret_string!(PairingCode);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeixinErrorKind {
    InvalidInput,
    InvalidResponse,
    Transport,
    Rejected,
    GetUpdatesAuthorizationExpired,
    Unknown,
}

/// All fields are safe to report. Never stores URLs, bodies or reqwest errors.
#[derive(Debug)]
pub struct WeixinError {
    pub kind: WeixinErrorKind,
    pub http_status: Option<u16>,
    pub api_code: Option<i64>,
    pub reason: &'static str,
}

#[derive(Clone, Copy)]
enum SendUnconfirmed {
    Transport,
    HttpStatus,
    RateLimited,
    BodyRead,
    BodyTooLarge,
    EmptyBody,
    InvalidJson,
    NonObject,
    EmptyObject,
    NoStatus,
    InvalidStatus,
    InvalidMessageId,
    InvalidContext,
}

impl SendUnconfirmed {
    const fn code(self) -> &'static str {
        match self {
            Self::Transport => "WEIXIN_SEND_TRANSPORT_UNCONFIRMED",
            Self::HttpStatus => "WEIXIN_SEND_HTTP_STATUS_UNCONFIRMED",
            Self::RateLimited => "WEIXIN_SEND_RATE_LIMIT_UNCONFIRMED",
            Self::BodyRead => "WEIXIN_SEND_BODY_READ_UNCONFIRMED",
            Self::BodyTooLarge => "WEIXIN_SEND_BODY_TOO_LARGE",
            Self::EmptyBody => "WEIXIN_SEND_EMPTY_BODY",
            Self::InvalidJson => "WEIXIN_SEND_INVALID_JSON",
            Self::NonObject => "WEIXIN_SEND_NON_OBJECT",
            Self::EmptyObject => "WEIXIN_SEND_EMPTY_OBJECT",
            Self::NoStatus => "WEIXIN_SEND_MISSING_STATUS",
            Self::InvalidStatus => "WEIXIN_SEND_INVALID_STATUS",
            Self::InvalidMessageId => "WEIXIN_SEND_INVALID_MESSAGE_ID",
            Self::InvalidContext => "WEIXIN_SEND_INVALID_CONTEXT",
        }
    }

    fn error(self) -> WeixinError {
        WeixinError::new(WeixinErrorKind::Unknown, self.code())
    }
}

impl WeixinError {
    pub(crate) fn send_unconfirmed_code(&self) -> &'static str {
        use SendUnconfirmed::*;
        let variants = [
            Transport,
            HttpStatus,
            RateLimited,
            BodyRead,
            BodyTooLarge,
            EmptyBody,
            InvalidJson,
            NonObject,
            EmptyObject,
            NoStatus,
            InvalidStatus,
            InvalidMessageId,
            InvalidContext,
        ];
        variants
            .iter()
            .map(|variant| variant.code())
            .find(|code| self.kind == WeixinErrorKind::Unknown && *code == self.reason)
            .unwrap_or("WEIXIN_OUTCOME_UNCONFIRMED")
    }

    pub(crate) fn requires_reconnect_after_getupdates(&self) -> bool {
        self.kind == WeixinErrorKind::GetUpdatesAuthorizationExpired
    }

    fn new(kind: WeixinErrorKind, reason: &'static str) -> Self {
        Self {
            kind,
            http_status: None,
            api_code: None,
            reason,
        }
    }
}

impl fmt::Display for WeixinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Weixin {:?}: {}", self.kind, self.reason)?;
        if let Some(status) = self.http_status {
            write!(f, " (HTTP {status})")?;
        }
        if let Some(code) = self.api_code {
            write!(f, " (API {code})")?;
        }
        Ok(())
    }
}

impl std::error::Error for WeixinError {}

// DTOs carrying pairing or send context deliberately do not derive Debug/Serialize.
pub struct QrStart {
    pub qrcode: PairingCode,
    /// Render as QR payload; the transport never fetches this value as a URL.
    pub display_payload: String,
}

pub enum QrStatus {
    Waiting,
    Scanned,
    Expired,
    Confirmed {
        token: WeixinToken,
        account_id: String,
        user_id: String,
        base_url: String,
    },
}

pub struct UpdateBatch {
    /// None means the platform supplied no replacement; never clear a durable cursor.
    pub next_cursor: Option<String>,
    pub long_poll_timeout_ms: u32,
    pub messages: Vec<WeixinMessage>,
}

pub struct WeixinMessage {
    pub message_id: String,
    pub sequence: Option<u64>,
    pub from_user_id: String,
    pub to_user_id: Option<String>,
    pub session_id: Option<String>,
    pub create_time_ms: Option<u64>,
    pub message_type: u32,
    pub items: Vec<WeixinItem>,
    pub context_token: Option<WeixinContextToken>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct WeixinItem {
    pub item_type: u32,
    pub text: Option<String>,
}

pub struct TextSendRequest<'a> {
    pub to_user_id: &'a str,
    /// Frozen by the durable outbox, never generated by the transport.
    pub client_id: &'a str,
    pub text: &'a str,
    pub context_token: Option<&'a WeixinContextToken>,
}

/// API acceptance is not proof of delivery to a user's phone.
pub struct SendReceipt {
    pub platform_message_id: Option<String>,
    pub context_token: Option<WeixinContextToken>,
}

/// An uploaded object has no recipient-visible message until final submission.
pub struct PreparedWeixinFile {
    to_user_id: String,
    item: Value,
}

/// Read-only transport for the desktop receiver. Its request can be dropped on
/// shutdown without aborting, retrying or misclassifying a message submission.
pub(crate) struct WeixinUpdateClient {
    client: reqwest::Client,
    origin: Url,
    token: WeixinToken,
}

impl WeixinUpdateClient {
    pub(crate) fn official(token: WeixinToken) -> Result<Self, WeixinError> {
        let origin = validate_origin(OFFICIAL_ORIGIN)?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| transport_error())?;
        Ok(Self {
            client,
            origin,
            token,
        })
    }

    pub(crate) async fn get_updates(
        &self,
        cursor: &str,
        timeout_ms: u32,
    ) -> Result<UpdateBatch, WeixinError> {
        let body = update_request_body(cursor, timeout_ms)?;
        let mut response = self
            .client
            .post(
                self.origin
                    .join("ilink/bot/getupdates")
                    .map_err(|_| invalid_input())?,
            )
            .headers(bot_headers(&self.token)?)
            .json(&body)
            .timeout(update_request_timeout(timeout_ms))
            .send()
            .await
            .map_err(|_| transport_error())?;
        require_http_ok(response.status(), false)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| transport_error())? {
            if (bytes.len() + chunk.len()) as u64 > MAX_RESPONSE_BYTES {
                return Err(invalid_response());
            }
            bytes.extend_from_slice(&chunk);
        }
        parse_update_batch(&decode_json_body(&bytes, false)?)
    }
}

fn update_request_body(cursor: &str, timeout_ms: u32) -> Result<Value, WeixinError> {
    if cursor.len() > MAX_SECRET_BYTES || timeout_ms == 0 || timeout_ms > MAX_LONG_POLL_MS {
        return Err(invalid_input());
    }
    Ok(json!({
        "get_updates_buf": cursor,
        "longpolling_timeout_ms": timeout_ms,
        "base_info": { "channel_version": CHANNEL_VERSION },
    }))
}

fn update_request_timeout(timeout_ms: u32) -> Duration {
    Duration::from_millis(u64::from(timeout_ms) + 5_000)
}

pub struct WeixinClient {
    client: Client,
    origin: Url,
    token: Option<WeixinToken>,
}

impl WeixinClient {
    pub fn pairing() -> Result<Self, WeixinError> {
        Self::build(validate_origin(OFFICIAL_ORIGIN)?, None)
    }

    pub fn official(token: WeixinToken, base_url: Option<&str>) -> Result<Self, WeixinError> {
        Self::build(
            validate_origin(base_url.unwrap_or(OFFICIAL_ORIGIN))?,
            Some(token),
        )
    }

    fn build(origin: Url, token: Option<WeixinToken>) -> Result<Self, WeixinError> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(45))
            .build()
            .map_err(|_| WeixinError::new(WeixinErrorKind::Transport, "client unavailable"))?;
        Ok(Self {
            client,
            origin,
            token,
        })
    }

    pub fn fetch_qr(&self) -> Result<QrStart, WeixinError> {
        let response = self
            .client
            .get(self.endpoint("ilink/bot/get_bot_qrcode")?)
            .query(&[("bot_type", "3")])
            .header("iLink-App-ClientVersion", "1")
            .timeout(Duration::from_secs(15))
            .send()
            .map_err(|_| transport_error())?;
        let value = decode_response(response, false)?;
        check_api_code(&value)?;
        let qrcode = required_string(&value, "qrcode", "qrcode", MAX_SECRET_BYTES)?;
        let display_payload = required_string(
            &value,
            "qrcode_img_content",
            "qrcodeImgContent",
            MAX_SECRET_BYTES,
        )?;
        Ok(QrStart {
            qrcode: PairingCode::new(qrcode).map_err(|_| invalid_response())?,
            display_payload,
        })
    }

    /// One status poll only; the host owns attempt expiry, refresh and cancellation.
    pub fn poll_qr(&self, qrcode: &PairingCode) -> Result<QrStatus, WeixinError> {
        let response = self
            .client
            .get(self.endpoint("ilink/bot/get_qrcode_status")?)
            .query(&[("qrcode", qrcode.expose_secret())])
            .header("iLink-App-ClientVersion", "1")
            .timeout(Duration::from_secs(40))
            .send()
            .map_err(|_| transport_error())?;
        parse_qr_status(&decode_response(response, false)?)
    }

    /// Returns the batch and candidate cursor without committing either one.
    pub fn get_updates(&self, cursor: &str, timeout_ms: u32) -> Result<UpdateBatch, WeixinError> {
        let value = self.post(
            "ilink/bot/getupdates",
            &update_request_body(cursor, timeout_ms)?,
            update_request_timeout(timeout_ms),
            false,
        )?;
        parse_update_batch(&value)
    }

    /// One HTTP attempt. Any ambiguous outcome is Unknown, never an automatic retry.
    pub fn send_text(&self, request: &TextSendRequest<'_>) -> Result<SendReceipt, WeixinError> {
        validate_nonempty(request.to_user_id, 1024)?;
        validate_nonempty(request.client_id, 1024)?;
        validate_nonempty(request.text, 64 * 1024)?;
        if request.text.chars().count() > WEIXIN_TEXT_LIMIT {
            return Err(invalid_input());
        }
        let context = request.context_token.map(WeixinContextToken::expose_secret);
        let value = self.post(
            "ilink/bot/sendmessage",
            &json!({
                "msg": {
                    "from_user_id": "",
                    "to_user_id": request.to_user_id,
                    "client_id": request.client_id,
                    "message_type": 2,
                    "message_state": 2,
                    "context_token": context,
                    "item_list": [{ "type": 1, "text_item": { "text": request.text } }],
                },
                "base_info": { "channel_version": CHANNEL_VERSION },
            }),
            Duration::from_secs(45),
            true,
        )?;
        parse_send_receipt(&value)
    }

    /// Upload only the exact host-approved artifact bytes. A caller must authorize the
    /// CDN egress separately and check the same scope again for send_prepared_file.
    pub fn prepare_file(
        &self,
        to_user_id: &str,
        filename: &str,
        data: &[u8],
        authorize_upload: impl FnOnce() -> bool,
    ) -> Result<PreparedWeixinFile, WeixinError> {
        validate_nonempty(to_user_id, 1024)?;
        let key = rand::random::<[u8; 16]>();
        let upload =
            weixin_file::FileUpload::new(filename, data, &key).ok_or_else(invalid_input)?;
        let file_key = format!("himind_{:032x}", rand::random::<u128>());
        let response = self.post(
            "ilink/bot/getuploadurl",
            &upload.request(to_user_id, &file_key, CHANNEL_VERSION),
            Duration::from_secs(15),
            false,
        )?;
        check_api_code(&response)?;
        let url = weixin_file::upload_url(&response, &file_key).ok_or_else(invalid_response)?;
        if !authorize_upload() {
            return Err(invalid_input());
        }
        let uploaded = self
            .client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(upload.encrypted_body(data, &key))
            .timeout(Duration::from_secs(30))
            .send()
            .map_err(|_| transport_error())?;
        if !matches!(uploaded.status().as_u16(), 200 | 201 | 204) {
            return Err(transport_error());
        }
        let response_param = uploaded
            .headers()
            .get("x-encrypted-param")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(invalid_response)?;
        let item = upload
            .file_item(response_param)
            .ok_or_else(invalid_response)?;
        Ok(PreparedWeixinFile {
            to_user_id: to_user_id.into(),
            item,
        })
    }

    /// Use the durable outbox client ID. An ambiguous send must settle as Unknown.
    pub fn send_prepared_file(
        &self,
        prepared: &PreparedWeixinFile,
        to_user_id: &str,
        client_id: &str,
        context_token: &WeixinContextToken,
    ) -> Result<SendReceipt, WeixinError> {
        validate_nonempty(client_id, 1024)?;
        if prepared.to_user_id != to_user_id {
            return Err(invalid_input());
        }
        let value = self.post(
            "ilink/bot/sendmessage",
            &json!({
                "msg": {
                    "from_user_id": "",
                    "to_user_id": to_user_id,
                    "client_id": client_id,
                    "message_type": 2,
                    "message_state": 2,
                    "context_token": context_token.expose_secret(),
                    "item_list": [prepared.item],
                },
                "base_info": { "channel_version": CHANNEL_VERSION },
            }),
            Duration::from_secs(45),
            true,
        )?;
        parse_send_receipt(&value)
    }

    fn endpoint(&self, path: &str) -> Result<Url, WeixinError> {
        self.origin.join(path).map_err(|_| invalid_input())
    }

    fn post(
        &self,
        endpoint: &str,
        body: &Value,
        timeout: Duration,
        sending: bool,
    ) -> Result<Value, WeixinError> {
        let token = self.token.as_ref().ok_or_else(invalid_input)?;
        let response = self
            .client
            .post(self.endpoint(endpoint)?)
            .headers(bot_headers(token)?)
            .json(body)
            .timeout(timeout)
            .send()
            .map_err(|_| {
                if sending {
                    SendUnconfirmed::Transport.error()
                } else {
                    transport_error()
                }
            })?;
        decode_response(response, sending)
    }

    #[cfg(test)]
    fn loopback(origin: &str, token: Option<WeixinToken>) -> Self {
        let origin = Url::parse(origin).expect("fixture origin");
        assert_eq!(origin.scheme(), "http");
        assert_eq!(origin.host_str(), Some("127.0.0.1"));
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(3))
            .build()
            .expect("fixture client");
        Self {
            client,
            origin,
            token,
        }
    }
}

fn validate_origin(input: &str) -> Result<Url, WeixinError> {
    let url = Url::parse(input).map_err(|_| invalid_input())?;
    if url.scheme() != "https"
        || url.host_str() != Some("ilinkai.weixin.qq.com")
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid_input());
    }
    Ok(url)
}

fn bot_headers(token: &WeixinToken) -> Result<reqwest::header::HeaderMap, WeixinError> {
    use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};

    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
        .map_err(|_| invalid_input())?;
    authorization.set_sensitive(true);
    let uin = base64::engine::general_purpose::STANDARD.encode(rand::random::<u32>().to_be_bytes());
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, authorization);
    headers.insert(
        "authorizationtype",
        HeaderValue::from_static("ilink_bot_token"),
    );
    headers.insert(
        "x-wechat-uin",
        HeaderValue::from_str(&uin).map_err(|_| invalid_input())?,
    );
    headers.insert("ilink-app-id", HeaderValue::from_static("bot"));
    headers.insert(
        "ilink-app-clientversion",
        HeaderValue::from_static("131584"),
    );
    Ok(headers)
}

fn require_http_ok(status: reqwest::StatusCode, sending: bool) -> Result<(), WeixinError> {
    if status == reqwest::StatusCode::OK {
        return Ok(());
    }
    // Even 429/5xx can follow an upstream acceptance. Only a parsed protocol
    // rejection on a normal 200 response is definite when sending.
    if sending {
        return Err(if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            SendUnconfirmed::RateLimited.error()
        } else {
            SendUnconfirmed::HttpStatus.error()
        });
    }
    let mut error = WeixinError::new(WeixinErrorKind::Transport, "unexpected HTTP status");
    error.http_status = Some(status.as_u16());
    Err(error)
}

fn decode_response(mut response: Response, sending: bool) -> Result<Value, WeixinError> {
    require_http_ok(response.status(), sending)?;
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            if sending {
                SendUnconfirmed::BodyRead.error()
            } else {
                transport_error()
            }
        })?;
    decode_json_body(&bytes, sending)
}

fn decode_json_body(bytes: &[u8], sending: bool) -> Result<Value, WeixinError> {
    let decode_error = |shape: SendUnconfirmed| {
        if sending {
            shape.error()
        } else {
            invalid_response()
        }
    };
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(decode_error(SendUnconfirmed::BodyTooLarge));
    }
    if bytes
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\n' | b'\t' | b'\r'))
    {
        return Err(decode_error(SendUnconfirmed::EmptyBody));
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| decode_error(SendUnconfirmed::InvalidJson))?;
    if !value.is_object() {
        return Err(decode_error(SendUnconfirmed::NonObject));
    }
    Ok(value)
}

#[cfg(test)]
#[test]
fn getupdates_expiry_does_not_reclassify_send_rejection() {
    for response in [json!({"ret": -14}), json!({"ret": -1, "errcode": -14})] {
        let poll_error = parse_update_batch(&response).err().unwrap();
        assert!(poll_error.requires_reconnect_after_getupdates());
        assert_eq!(poll_error.api_code, Some(-14));
    }
    let response = json!({"ret": -14});
    let send_error = parse_send_receipt(&response).err().unwrap();
    assert!(!send_error.requires_reconnect_after_getupdates());
    assert_eq!(send_error.kind, WeixinErrorKind::Rejected);
    let poll_error = parse_update_batch(&json!({"ret": -2})).err().unwrap();
    assert!(!poll_error.requires_reconnect_after_getupdates());
}

fn check_api_code(value: &Value) -> Result<bool, WeixinError> {
    let mut explicit_success = false;
    for key in ["ret", "errcode"] {
        match value.get(key) {
            None | Some(Value::Null) => {}
            Some(raw) => {
                let code = raw.as_i64().ok_or_else(invalid_response)?;
                if code != 0 {
                    let mut error =
                        WeixinError::new(WeixinErrorKind::Rejected, "protocol rejected request");
                    error.api_code = Some(code);
                    return Err(error);
                }
                explicit_success = true;
            }
        }
    }
    Ok(explicit_success)
}

fn parse_qr_status(value: &Value) -> Result<QrStatus, WeixinError> {
    check_api_code(value)?;
    match value.get("status").and_then(Value::as_str) {
        Some("wait") => Ok(QrStatus::Waiting),
        Some("scaned" | "scanned") => Ok(QrStatus::Scanned),
        Some("expired") => Ok(QrStatus::Expired),
        Some("confirmed") => {
            let token = required_string(value, "bot_token", "botToken", MAX_SECRET_BYTES)?;
            let account_id = required_string(value, "ilink_bot_id", "ilinkBotId", 1024)?;
            let user_id = required_string(value, "ilink_user_id", "ilinkUserId", 1024)?;
            let base_url = required_string(value, "baseurl", "baseUrl", 2048)?;
            let origin = validate_origin(&base_url).map_err(|_| invalid_response())?;
            Ok(QrStatus::Confirmed {
                token: WeixinToken::new(token).map_err(|_| invalid_response())?,
                account_id,
                user_id,
                base_url: origin.to_string(),
            })
        }
        _ => Err(invalid_response()),
    }
}

fn parse_update_batch(value: &Value) -> Result<UpdateBatch, WeixinError> {
    if ["ret", "errcode"]
        .into_iter()
        .any(|key| value.get(key).and_then(Value::as_i64) == Some(-14))
    {
        // Octop's paired-session expiry signal applies to authenticated getupdates.
        let mut error = WeixinError::new(
            WeixinErrorKind::GetUpdatesAuthorizationExpired,
            "paired session expired",
        );
        error.api_code = Some(-14);
        return Err(error);
    }
    check_api_code(value)?;
    let cursor = optional_string(value, "get_updates_buf", "getUpdatesBuf", MAX_SECRET_BYTES)?;
    let timeout = field(value, "longpolling_timeout_ms", "longpollingTimeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(35_000);
    if timeout == 0 || timeout > u64::from(MAX_LONG_POLL_MS) {
        return Err(invalid_response());
    }
    let empty_messages = Vec::new();
    let raw_messages = match value.get("msgs") {
        None => &empty_messages,
        Some(Value::Array(messages)) => messages,
        _ => return Err(invalid_response()),
    };
    let mut messages = Vec::with_capacity(raw_messages.len());
    for raw in raw_messages {
        let message_id =
            native_id(field(raw, "message_id", "messageId"))?.ok_or_else(invalid_response)?;
        let from_user_id = required_string(raw, "from_user_id", "fromUserId", 1024)?;
        let message_type = field(raw, "message_type", "messageType")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(invalid_response)?;
        let raw_items = field(raw, "item_list", "itemList")
            .and_then(Value::as_array)
            .ok_or_else(invalid_response)?;
        let mut items = Vec::with_capacity(raw_items.len());
        for item in raw_items {
            let item_type = item
                .get("type")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(invalid_response)?;
            let text = if item_type == 1 {
                Some(
                    field(item, "text_item", "textItem")
                        .and_then(|t| t.get("text"))
                        .and_then(Value::as_str)
                        .ok_or_else(invalid_response)?
                        .to_owned(),
                )
            } else {
                None
            };
            items.push(WeixinItem { item_type, text });
        }
        messages.push(WeixinMessage {
            message_id,
            sequence: raw.get("seq").and_then(Value::as_u64),
            from_user_id,
            to_user_id: optional_string(raw, "to_user_id", "toUserId", 1024)?,
            session_id: optional_string(raw, "session_id", "sessionId", 1024)?,
            create_time_ms: field(raw, "create_time_ms", "createTimeMs").and_then(Value::as_u64),
            message_type,
            items,
            context_token: parse_context(raw)?,
        });
    }
    Ok(UpdateBatch {
        next_cursor: cursor,
        long_poll_timeout_ms: timeout as u32,
        messages,
    })
}

fn parse_send_receipt(value: &Value) -> Result<SendReceipt, WeixinError> {
    let explicit_success = check_api_code(value).map_err(|error| {
        if error.kind == WeixinErrorKind::Rejected {
            error
        } else {
            SendUnconfirmed::InvalidStatus.error()
        }
    })?;
    if value.as_object().is_some_and(|fields| fields.is_empty()) {
        return Err(SendUnconfirmed::EmptyObject.error());
    }
    let nested = value.get("data").filter(|v| v.is_object());
    let root_message_id = field(value, "message_id", "messageId");
    let platform_message_id = native_id(if explicit_success {
        root_message_id.or_else(|| nested.and_then(|data| field(data, "message_id", "messageId")))
    } else {
        root_message_id
    })
    .map_err(|_| SendUnconfirmed::InvalidMessageId.error())?;
    if !explicit_success {
        // A successful Weixin send may omit ret and errcode. Only a positive
        // server message ID on the documented response can confirm that shape.
        let has_server_id = platform_message_id.as_deref().is_some_and(|id| {
            id.bytes().all(|byte| byte.is_ascii_digit())
                && id.parse::<u64>().is_ok_and(|number| number > 0)
        });
        let has_error_message = !matches!(value.get("errmsg"), None | Some(Value::Null))
            && value.get("errmsg").and_then(Value::as_str) != Some("");
        if !has_server_id || has_error_message {
            return Err(SendUnconfirmed::NoStatus.error());
        }
    }
    let context_token =
        match parse_context(value).map_err(|_| SendUnconfirmed::InvalidContext.error())? {
            Some(token) => Some(token),
            None => nested
                .map(parse_context)
                .transpose()
                .map_err(|_| SendUnconfirmed::InvalidContext.error())?
                .flatten(),
        };
    Ok(SendReceipt {
        platform_message_id,
        context_token,
    })
}

fn parse_context(value: &Value) -> Result<Option<WeixinContextToken>, WeixinError> {
    let value = optional_string(value, "context_token", "contextToken", MAX_SECRET_BYTES)?;
    value
        .map(|s| WeixinContextToken::new(s).map_err(|_| invalid_response()))
        .transpose()
}

fn field<'a>(value: &'a Value, snake: &str, camel: &str) -> Option<&'a Value> {
    value.get(snake).or_else(|| value.get(camel))
}

fn optional_string(
    value: &Value,
    snake: &str,
    camel: &str,
    limit: usize,
) -> Result<Option<String>, WeixinError> {
    match field(value, snake, camel) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= limit && !s.contains('\0') => {
            Ok((!s.is_empty()).then(|| s.clone()))
        }
        _ => Err(invalid_response()),
    }
}

fn required_string(
    value: &Value,
    snake: &str,
    camel: &str,
    limit: usize,
) -> Result<String, WeixinError> {
    optional_string(value, snake, camel, limit)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid_response)
}

fn native_id(value: Option<&Value>) -> Result<Option<String>, WeixinError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 1024 && !s.contains('\0') => {
            Ok(Some(s.clone()))
        }
        Some(Value::Number(n)) if n.is_u64() => Ok(Some(n.to_string())),
        _ => Err(invalid_response()),
    }
}

fn validate_nonempty(value: &str, limit: usize) -> Result<(), WeixinError> {
    if value.trim().is_empty() || value.len() > limit || value.contains('\0') {
        return Err(invalid_input());
    }
    Ok(())
}

fn invalid_input() -> WeixinError {
    WeixinError::new(WeixinErrorKind::InvalidInput, "invalid transport input")
}

fn invalid_response() -> WeixinError {
    WeixinError::new(
        WeixinErrorKind::InvalidResponse,
        "invalid protocol response",
    )
}

fn transport_error() -> WeixinError {
    WeixinError::new(
        WeixinErrorKind::Transport,
        "transport did not confirm result",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn fixture(
        status: u16,
        body: Option<&str>,
    ) -> (WeixinClient, mpsc::Receiver<String>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}/", listener.local_addr().unwrap());
        let body = body.map(str::to_owned);
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let count = stream.read(&mut buf).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..count]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            tx.send(String::from_utf8(request).unwrap()).unwrap();
            if let Some(body) = body {
                let response = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        let client = WeixinClient::loopback(
            &origin,
            Some(WeixinToken::new("fixture-token".into()).unwrap()),
        );
        (client, rx, handle)
    }

    #[test]
    fn async_receiver_uses_same_cursor_timeout_and_protocol_rejection() {
        for (body, expired) in [
            (r#"{"ret":0,"get_updates_buf":"next","msgs":[]}"#, false),
            (r#"{"ret":-14}"#, true),
        ] {
            let (fixture_client, request, server) = fixture(200, Some(body));
            let client = WeixinUpdateClient {
                client: reqwest::Client::builder().no_proxy().build().unwrap(),
                origin: fixture_client.origin,
                token: fixture_client.token.unwrap(),
            };
            let result = tauri::async_runtime::block_on(client.get_updates("from-durable", 60_000));
            if expired {
                assert!(result.err().unwrap().requires_reconnect_after_getupdates());
            } else {
                assert_eq!(result.unwrap().next_cursor.as_deref(), Some("next"));
            }
            let request = request.recv_timeout(Duration::from_secs(2)).unwrap();
            let (headers, body) = request.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("POST /ilink/bot/getupdates "));
            assert!(headers
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture-token"));
            let payload: Value = serde_json::from_str(body).unwrap();
            assert_eq!(payload["get_updates_buf"], "from-durable");
            assert_eq!(payload["longpolling_timeout_ms"], 60_000);
            server.join().unwrap();
        }
    }

    fn send_request<'a>() -> TextSendRequest<'a> {
        TextSendRequest {
            to_user_id: "fixture-user",
            client_id: "delivery-stable-1-part-0",
            text: "验收",
            context_token: None,
        }
    }

    #[test]
    fn rejects_cdn_egress_after_host_revokes_upload_authorization() {
        let (client, rx, thread) =
            fixture(200, Some(r#"{"ret":0,"upload_param":"fixture-ticket"}"#));
        let checked = std::cell::Cell::new(false);
        let denied = client.prepare_file("fixture-user", "index.csv", b"a,b\n", || {
            checked.set(true);
            false
        });
        assert_eq!(denied.err().unwrap().kind, WeixinErrorKind::InvalidInput);
        assert!(checked.get());
        let request = rx.recv().unwrap();
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /ilink/bot/getuploadurl "));
        let payload: Value = serde_json::from_str(body).unwrap();
        assert_eq!(payload["media_type"], 3);
        assert_eq!(payload["to_user_id"], "fixture-user");
        assert!(payload.get("item_list").is_none());
        thread.join().unwrap();
    }

    #[test]
    fn native_file_submission_uses_original_context_and_keeps_ambiguous_error_unknown() {
        let prepared = PreparedWeixinFile {
            to_user_id: "fixture-user".into(),
            item: json!({"type": 4, "file_item": {"file_name": "index.csv"}}),
        };
        let ctx = WeixinContextToken::new("fixture-context".into()).unwrap();
        for (status, body) in [
            (200, Some(r#"{"ret":0,"message_id":"fixture-msg"}"#)),
            (502, Some("{}")),
        ] {
            let (client, rx, thread) = fixture(status, body);
            assert_eq!(
                client
                    .send_prepared_file(&prepared, "unrelated-user", "file-client-1", &ctx)
                    .err()
                    .unwrap()
                    .kind,
                WeixinErrorKind::InvalidInput
            );
            let result =
                client.send_prepared_file(&prepared, "fixture-user", "file-client-1", &ctx);
            if status == 200 {
                assert_eq!(
                    result.ok().unwrap().platform_message_id.as_deref(),
                    Some("fixture-msg")
                );
            } else {
                assert_eq!(result.err().unwrap().kind, WeixinErrorKind::Unknown);
            }
            let request = rx.recv().unwrap();
            let (head, body) = request.split_once("\r\n\r\n").unwrap();
            assert!(head.starts_with("POST /ilink/bot/sendmessage "));
            let payload: Value = serde_json::from_str(body).unwrap();
            assert_eq!(payload["msg"]["client_id"], "file-client-1");
            assert_eq!(payload["msg"]["context_token"], "fixture-context");
            assert_eq!(payload["msg"]["item_list"], json!([prepared.item]));
            thread.join().unwrap();
        }
    }

    #[test]
    fn official_origin_rejects_redirect_targets_and_unsafe_parts() {
        assert!(validate_origin(OFFICIAL_ORIGIN).is_ok());
        for origin in [
            "http://ilinkai.weixin.qq.com/",
            "https://ilinkai.weixin.qq.com:444/",
            "https://ilinkai.weixin.qq.com.evil.test/",
            "https://user@ilinkai.weixin.qq.com/",
            "https://ilinkai.weixin.qq.com/path",
            "https://ilinkai.weixin.qq.com/?x=1",
            "https://ilinkai.weixin.qq.com/#x",
            "https://127.0.0.1/",
        ] {
            assert!(validate_origin(origin).is_err());
        }
    }

    #[test]
    fn qr_fetch_uses_unauthenticated_flow_and_parses_payload() {
        let (client, rx, handle) = fixture(
            200,
            Some(r#"{"qrcode":"private-pairing","qrcode_img_content":"display-payload"}"#),
        );
        let qr = client.fetch_qr().ok().expect("QR fixture");
        assert_eq!(qr.qrcode.expose_secret(), "private-pairing");
        assert_eq!(qr.display_payload, "display-payload");
        let request = rx.recv().unwrap().to_lowercase();
        assert!(request.starts_with("get /ilink/bot/get_bot_qrcode?bot_type=3 "));
        assert!(request.contains("ilink-app-clientversion: 1"));
        assert!(!request.contains("authorization:"));
        handle.join().unwrap();
    }

    #[test]
    fn qr_confirmed_validates_origin_and_does_not_echo_secrets() {
        let value = json!({"status":"confirmed", "bot_token":"do-not-log-token", "ilink_bot_id":"bot@native", "ilink_user_id":"user", "baseurl":"https://evil.test/"});
        let error = parse_qr_status(&value)
            .err()
            .expect("reject returned origin");
        let safe = format!("{error:?} {error}");
        assert!(!safe.contains("do-not-log-token"));
        assert!(!safe.contains("evil.test"));
        assert_eq!(error.kind, WeixinErrorKind::InvalidResponse);
        let good = json!({"status":"confirmed", "bot_token":"fixture", "ilink_bot_id":"bot@native", "ilink_user_id":"user", "baseurl":OFFICIAL_ORIGIN});
        match parse_qr_status(&good).ok().expect("valid confirmed") {
            QrStatus::Confirmed {
                token, account_id, ..
            } => {
                assert_eq!(token.expose_secret(), "fixture");
                assert_eq!(account_id, "bot@native");
            }
            _ => panic!("wrong QR state"),
        }
    }

    #[test]
    fn qr_poll_is_one_attempt_and_preserves_expired_state() {
        let (client, rx, handle) = fixture(200, Some(r#"{"status":"expired"}"#));
        assert!(matches!(
            client.poll_qr(&PairingCode::new("code +/?".into()).unwrap()),
            Ok(QrStatus::Expired)
        ));
        let request = rx.recv().unwrap();
        assert!(request.starts_with("GET /ilink/bot/get_qrcode_status?qrcode=code+%2B%2F%3F "));
        handle.join().unwrap();
        assert!(matches!(
            parse_qr_status(&json!({"status":"scaned"})),
            Ok(QrStatus::Scanned)
        ));
    }

    #[test]
    fn updates_use_auth_headers_and_preserve_native_identity_and_cursor() {
        let body = r#"{"ret":0,"getUpdatesBuf":"candidate-next","longpollingTimeoutMs":35000,"msgs":[{"messageId":42,"fromUserId":"sender","messageType":1,"sessionId":"chat","contextToken":"context-private","itemList":[{"type":1,"textItem":{"text":"hello"}}]}]}"#;
        let (client, rx, handle) = fixture(200, Some(body));
        let batch = client
            .get_updates("durable-before", 35000)
            .ok()
            .expect("batch fixture");
        assert_eq!(batch.next_cursor.as_deref(), Some("candidate-next"));
        assert_eq!(batch.messages[0].message_id, "42");
        assert_eq!(batch.messages[0].items[0].text.as_deref(), Some("hello"));
        assert_eq!(
            batch.messages[0]
                .context_token
                .as_ref()
                .unwrap()
                .expose_secret(),
            "context-private"
        );
        let request = rx.recv().unwrap();
        let (headers, payload) = request.split_once("\r\n\r\n").unwrap();
        let headers = headers.to_lowercase();
        assert!(headers.contains("authorizationtype: ilink_bot_token"));
        assert!(headers.contains("authorization: bearer fixture-token"));
        let uin = headers
            .lines()
            .find(|s| s.starts_with("x-wechat-uin:"))
            .unwrap();
        // Header names are case-insensitive; decode original value without lowercasing it.
        assert!(!uin.is_empty());
        let original_uin = request
            .lines()
            .find(|s| s.to_lowercase().starts_with("x-wechat-uin:"))
            .unwrap()
            .split_once(':')
            .unwrap()
            .1
            .trim();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(original_uin)
                .unwrap()
                .len(),
            4
        );
        let payload: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(payload["get_updates_buf"], "durable-before");
        assert_eq!(payload["longpolling_timeout_ms"], 35000);
        handle.join().unwrap();
    }

    #[test]
    fn missing_native_event_id_rejects_batch_without_synthetic_hash() {
        let bad = json!({"ret":0,"get_updates_buf":"next","msgs":[{"from_user_id":"sender","message_type":1,"item_list":[{"type":1,"text_item":{"text":"same text"}}]}]});
        assert_eq!(
            parse_update_batch(&bad).err().unwrap().kind,
            WeixinErrorKind::InvalidResponse
        );
        let mut good = bad;
        good["msgs"][0]["message_id"] = json!("native-original");
        let batch = parse_update_batch(&good).ok().unwrap();
        assert_eq!(batch.messages[0].message_id, "native-original");
    }

    #[test]
    fn idle_batch_never_clears_cursor_and_unsupported_content_is_explicit() {
        let idle = parse_update_batch(&json!({"ret":0})).ok().unwrap();
        assert!(idle.next_cursor.is_none());
        assert!(idle.messages.is_empty());
        let unsupported = parse_update_batch(&json!({"ret":0,"get_updates_buf":"next","msgs":[{"message_id":"m","from_user_id":"sender","message_type":1,"item_list":[{"type":2}]}]})).ok().unwrap();
        assert_eq!(unsupported.messages[0].items[0].item_type, 2);
        assert!(unsupported.messages[0].items[0].text.is_none());
    }

    #[test]
    fn send_uses_host_client_id_and_reports_acceptance_only() {
        let (client, rx, handle) = fixture(
            200,
            Some(r#"{"ret":0,"messageId":73,"contextToken":"refreshed"}"#),
        );
        let context = WeixinContextToken::new("private-send-context".into()).unwrap();
        let request = TextSendRequest {
            context_token: Some(&context),
            ..send_request()
        };
        let receipt = client.send_text(&request).ok().expect("send fixture");
        assert_eq!(receipt.platform_message_id.as_deref(), Some("73"));
        let captured = rx.recv().unwrap();
        let payload: Value =
            serde_json::from_str(captured.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(payload["msg"]["client_id"], request.client_id);
        assert_eq!(payload["msg"]["context_token"], "private-send-context");
        assert_eq!(payload["msg"]["item_list"][0]["text_item"]["text"], "验收");
        handle.join().unwrap();
    }

    #[test]
    fn send_receipt_reads_nested_refresh_and_overlong_part_stops_before_http() {
        let receipt = parse_send_receipt(
            &json!({"ret":0,"data":{"message_id":"native","context_token":"new-private-context"}}),
        )
        .ok()
        .unwrap();
        assert_eq!(receipt.platform_message_id.as_deref(), Some("native"));
        assert_eq!(
            receipt.context_token.as_ref().unwrap().expose_secret(),
            "new-private-context"
        );
        let client = WeixinClient::loopback(
            "http://127.0.0.1:1/",
            Some(WeixinToken::new("fixture".into()).unwrap()),
        );
        let text = "甲".repeat(WEIXIN_TEXT_LIMIT + 1);
        let request = TextSendRequest {
            text: &text,
            ..send_request()
        };
        assert_eq!(
            client.send_text(&request).err().unwrap().kind,
            WeixinErrorKind::InvalidInput
        );
    }

    #[test]
    fn explicit_api_rejection_is_distinct_and_omits_body() {
        let (client, rx, handle) = fixture(
            200,
            Some(r#"{"ret":-2,"message_id":1234,"errmsg":"secret-body-token"}"#),
        );
        let error = client.send_text(&send_request()).err().unwrap();
        assert_eq!(error.kind, WeixinErrorKind::Rejected);
        assert_eq!(error.api_code, Some(-2));
        assert!(!format!("{error:?} {error}").contains("secret-body-token"));
        rx.recv().unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn send_receipt_accepts_optional_status_with_a_positive_server_message_id() {
        for (body, expected_id) in [
            (r#"{"message_id":1234}"#, "1234"),
            (
                r#"{"messageId":"18446744073709551615","ret":null,"errmsg":""}"#,
                "18446744073709551615",
            ),
        ] {
            let (client, rx, handle) = fixture(200, Some(body));
            let receipt = client.send_text(&send_request()).unwrap();
            assert_eq!(receipt.platform_message_id.as_deref(), Some(expected_id));
            rx.recv().unwrap();
            handle.join().unwrap();
        }
    }

    #[test]
    fn malformed_or_missing_send_ack_is_unknown() {
        for body in [
            "not-json-secret",
            "{}",
            r#"{"ret":"bad","errmsg":"secret"}"#,
        ] {
            let (client, rx, handle) = fixture(200, Some(body));
            let error = client.send_text(&send_request()).err().unwrap();
            assert_eq!(error.kind, WeixinErrorKind::Unknown);
            assert!(!format!("{error:?} {error}").contains(body));
            rx.recv().unwrap();
            handle.join().unwrap();
        }
    }

    #[test]
    fn classifies_send_response_shape_without_leaking_payload_or_retrying() {
        for (status, body, expected) in [
            (200, None, "WEIXIN_SEND_TRANSPORT_UNCONFIRMED"),
            (
                429,
                Some("PRIVATE_FIXTURE_BODY"),
                "WEIXIN_SEND_RATE_LIMIT_UNCONFIRMED",
            ),
            (
                503,
                Some("PRIVATE_FIXTURE_BODY"),
                "WEIXIN_SEND_HTTP_STATUS_UNCONFIRMED",
            ),
            (200, Some(""), "WEIXIN_SEND_EMPTY_BODY"),
            (200, Some("  \r\n"), "WEIXIN_SEND_EMPTY_BODY"),
            (
                200,
                Some("PRIVATE_FIXTURE_BODY"),
                "WEIXIN_SEND_INVALID_JSON",
            ),
            (200, Some("null"), "WEIXIN_SEND_NON_OBJECT"),
            (200, Some("{}"), "WEIXIN_SEND_EMPTY_OBJECT"),
            (
                200,
                Some(r#"{"message_id":0}"#),
                "WEIXIN_SEND_MISSING_STATUS",
            ),
            (
                200,
                Some(r#"{"data":{"message_id":1234}}"#),
                "WEIXIN_SEND_MISSING_STATUS",
            ),
            (
                200,
                Some(r#"{"message_id":1234,"errmsg":"PRIVATE_FIXTURE_BODY"}"#),
                "WEIXIN_SEND_MISSING_STATUS",
            ),
            (200, Some(r#"{"ret":null}"#), "WEIXIN_SEND_MISSING_STATUS"),
            (
                200,
                Some(r#"{"ret":"PRIVATE_FIXTURE_BODY"}"#),
                "WEIXIN_SEND_INVALID_STATUS",
            ),
            (
                200,
                Some(r#"{"ret":0,"message_id":{}}"#),
                "WEIXIN_SEND_INVALID_MESSAGE_ID",
            ),
            (
                200,
                Some(r#"{"ret":0,"context_token":{}}"#),
                "WEIXIN_SEND_INVALID_CONTEXT",
            ),
        ] {
            let (client, rx, handle) = fixture(status, body);
            let error = client.send_text(&send_request()).err().unwrap();
            assert_eq!(error.kind, WeixinErrorKind::Unknown);
            assert_eq!(error.send_unconfirmed_code(), expected);
            assert_eq!(error.http_status, None);
            assert_eq!(error.api_code, None);
            assert!(!format!("{error:?} {error}").contains("PRIVATE_FIXTURE_BODY"));
            rx.recv().unwrap();
            handle.join().unwrap();
        }
    }

    #[test]
    fn closed_response_and_intermediary_status_are_unknown_without_retry() {
        for (status, body) in [
            (200, None),
            (429, Some("private")),
            (503, Some("private")),
            (302, Some("private")),
        ] {
            let (client, rx, handle) = fixture(status, body);
            let error = client.send_text(&send_request()).err().unwrap();
            assert_eq!(error.kind, WeixinErrorKind::Unknown);
            assert!(!format!("{error:?} {error}").contains("private"));
            rx.recv().unwrap();
            handle.join().unwrap();
        }
    }
}
