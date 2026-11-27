//! Compatibility contracts for retired embedded conversations; all live operations are rejected.
#![allow(unused_variables)]
use serde_json::Value;
use std::{net::TcpStream, path::Path, sync::Arc, time::Duration};
const RETIRED: &str = crate::runtime::deepseek_harness::RETIRED;
pub(crate) type EventObserver = Arc<dyn Fn(Value) + Send + Sync + 'static>;
pub(crate) struct BuiltinAiProxy;
#[derive(Clone)]
pub(crate) struct BuiltinAiProxyControl;
impl BuiltinAiProxy {
    pub(crate) fn start(
        upstream_url: &str,
        observer: Option<EventObserver>,
        origin_key: Option<&str>,
    ) -> Result<Self, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn url(&self) -> &str {
        ""
    }
    pub(crate) fn control(&self) -> BuiltinAiProxyControl {
        BuiltinAiProxyControl
    }
    pub(crate) fn stop(&mut self) {}
}
impl BuiltinAiProxyControl {
    pub(crate) fn from_history_url(value: &str) -> Result<Self, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn verify_browser_entry(&self) -> Result<(), String> {
        Err(RETIRED.into())
    }
    pub(crate) fn prepare_rail(
        &self,
        home: &Path,
        workspace: &Path,
        adopt_session: bool,
    ) -> Result<Vec<String>, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn set_rail_view_preset(
        &self,
        home: &Path,
        workspace_ids: &[String],
        session_id: Option<&str>,
    ) {
    }
    pub(crate) fn register_workspace(&self, workspace: &Path) -> Result<String, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn create_workspace_session(
        &self,
        workspace_id: &str,
        session_id: Option<&str>,
    ) -> Result<String, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn select_latest_session_model(
        &self,
        workspace: &Path,
        model: &str,
    ) -> Result<(), String> {
        Err(RETIRED.into())
    }
    pub(crate) fn read_session_event_page(&self, request: Value) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn read_session_state(&self, session_id: &str) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn read_session_state_with_timeout(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn read_session_model_projection(&self, session_id: &str) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn read_model_catalog(&self) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn open_session_event_socket(
        &self,
    ) -> Result<tungstenite::WebSocket<TcpStream>, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn call_runtime_api(&self, endpoint: &str, args: Value) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn respond_runtime_request(
        &self,
        rpc_id: &str,
        result_value: Value,
    ) -> Result<Value, String> {
        Err(RETIRED.into())
    }
    pub(crate) fn probe_runtime_api(&self, endpoint: &str, args: Value) -> Result<Value, String> {
        Err(RETIRED.into())
    }
}
pub(crate) fn runtime_result_value<'a>(
    response: &'a Value,
    operation: &str,
) -> Result<&'a Value, String> {
    let result = response
        .get("result")
        .ok_or_else(|| format!("{operation}响应缺少结果"))?;
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        return result
            .get("value")
            .ok_or_else(|| format!("{operation}响应缺少值"));
    }
    let code = result
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let message = result
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("DSH 拒绝了请求");
    Err(format!("{operation}失败（{code}）：{message}"))
}
pub(crate) fn unix_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_proxy_rejects_live_operations_without_binding_or_connecting() {
        assert!(BuiltinAiProxy::start("http://127.0.0.1:1", None, None).is_err());
        assert!(
            BuiltinAiProxyControl::from_history_url("http://127.0.0.1:1/?session=old").is_err()
        );
        assert_eq!(
            BuiltinAiProxyControl
                .call_runtime_api("anything", serde_json::json!({}))
                .unwrap_err(),
            RETIRED
        );
    }
}
