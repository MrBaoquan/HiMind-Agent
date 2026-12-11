//! Installation discovery used by both desktop conversation and settings.
//! Only an explicit WorkBuddy check observes account/model readiness.
use serde_json::{json, Value};

pub(crate) fn list() -> Vec<Value> {
    let harness = super::acp::deepseek_harness::installation_report();
    vec![
        local("personal.codex", super::codex::has_installation_candidate()),
        local(
            "personal.claude",
            crate::session_service::runtime::claude::has_installation_candidate(),
        ),
        local(&harness.provider, harness.status == "ready"),
        super::acp::conversation_opencode_directory(),
        super::acp::managed::workbuddy::status(),
        antigravity(),
    ]
}

fn antigravity() -> Value {
    use super::acp::managed::{Backend, Installation, ANTIGRAVITY_PROVIDER};
    match Installation::discover(Backend::Antigravity) {
        Ok(installation) => json!({
            "provider_id":ANTIGRAVITY_PROVIDER,
            "state":"installed",
            "source":"local",
            "configured_executable":installation.resolved_antigravity_executable(),
            "resolved_executable":installation.resolved_antigravity_executable(),
        }),
        Err(error) => json!({
            "provider_id":ANTIGRAVITY_PROVIDER,
            "state":if error == "ANTIGRAVITY_RUNTIME_UNAVAILABLE" { "missing" }
                else if error == "ANTIGRAVITY_DISABLED" { "disabled" } else { "repair" },
            "source":"local",
            "reason":error,
        }),
    }
}

fn local(provider: &str, installed: bool) -> Value {
    json!({
        "provider_id":provider,
        "state":if installed { "installed" } else { "missing" },
        "source":"local"
    })
}
