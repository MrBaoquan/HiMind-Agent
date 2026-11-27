//! Retired embedded-runtime capabilities; no remote worker is created.
use crate::{app::builtin_ai_proxy::BuiltinAiProxyControl, Options};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RuntimeCapabilities {
    pub(crate) supports_message_inject: bool,
    pub(crate) supports_interrupt: bool,
    pub(crate) supports_approval: bool,
    pub(crate) supports_question: bool,
    pub(crate) supports_live_session: bool,
}
pub(crate) type RuntimeCapabilitiesState = Arc<Mutex<RuntimeCapabilities>>;
impl RuntimeCapabilities {
    pub(crate) fn conservative() -> Self {
        Self {
            supports_message_inject: false,
            supports_interrupt: false,
            supports_approval: false,
            supports_question: false,
            supports_live_session: false,
        }
    }
    pub(crate) fn as_json(self) -> Value {
        json!({"supports_live_session":false,"supports_event_stream":false,"supports_message_inject":false,"supports_interrupt":false,"supports_approval":false,"supports_question":false,"supports_resume":false,"supports_artifact":false})
    }
    pub(crate) fn remote_control_status(self) -> &'static str {
        "retired"
    }
}
pub(crate) struct BuiltinAiCommandGateway;
impl BuiltinAiCommandGateway {
    pub(crate) fn start(
        _options: Options,
        _control: BuiltinAiProxyControl,
        _capabilities: RuntimeCapabilitiesState,
    ) -> Self {
        Self
    }
    pub(crate) fn stop(&mut self) {}
}
pub(crate) fn probe_builtin_ai_capabilities(
    _control: &BuiltinAiProxyControl,
) -> RuntimeCapabilities {
    RuntimeCapabilities::conservative()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_capabilities_never_advertise_a_live_surface() {
        assert!(RuntimeCapabilities::conservative()
            .as_json()
            .as_object()
            .unwrap()
            .values()
            .all(|value| value == &Value::Bool(false)));
    }
}
