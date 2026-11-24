//! Read-only compatibility projection for archived embedded DSH events.
use crate::{
    app::builtin_ai_gateway::{RuntimeCapabilities, RuntimeCapabilitiesState},
    app::builtin_ai_proxy::EventObserver,
    runtime::builtin,
    Options,
};
use std::sync::{Arc, Mutex};
pub(crate) struct BuiltinAiEventSync {
    capabilities: RuntimeCapabilitiesState,
}
impl BuiltinAiEventSync {
    pub(crate) fn start(_options: Options, _initial: RuntimeCapabilities) -> (Self, EventObserver) {
        (
            Self {
                capabilities: Arc::new(Mutex::new(RuntimeCapabilities::conservative())),
            },
            event_observer(),
        )
    }
    pub(crate) fn set_capabilities(&self, _next: RuntimeCapabilities) {}
    pub(crate) fn start_managed_subscriptions(
        &mut self,
        _control: crate::app::builtin_ai_proxy::BuiltinAiProxyControl,
        _workspace: String,
    ) {
    }
    pub(crate) fn capabilities_state(&self) -> RuntimeCapabilitiesState {
        Arc::clone(&self.capabilities)
    }
    pub(crate) fn stop(&mut self) {}
}
fn event_observer() -> EventObserver {
    let projector = Mutex::new(builtin::interactive_event_projector());
    let ledger = crate::store::local_runs::LocalRunLedger::open_default_best_effort()
        .map_err(|error| eprintln!("受管会话本地事件存储不可用：{error}"))
        .ok();
    Arc::new(move |raw| {
        // Keep projection and append ordered across simultaneous proxy sockets.
        let Ok(mut projector) = projector.lock() else {
            return;
        };
        let Some(event) = projector.project(&raw) else {
            return;
        };
        if let Some(ledger) = &ledger {
            let reference = ledger
                .session_binding_for_runtime(crate::runtime::PROVIDER_BUILTIN, &event.session_id)
                .ok()
                .flatten();
            let observation = match reference {
                Some(reference) => crate::session_service::runtime::dsh::observed_event_in(
                    ledger, &reference, &raw, &event,
                ),
                None => crate::session_service::runtime::dsh::observed_event(&raw, &event),
            };
            if let Err(error) = ledger.append_session_event(&observation) {
                eprintln!(
                    "受管会话事件无法写入本地（event={}）：{error}",
                    event.event_id
                );
            }
        }
    })
}
