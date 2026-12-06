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
    ]
}

fn local(provider: &str, installed: bool) -> Value {
    json!({
        "provider_id":provider,
        "state":if installed { "installed" } else { "missing" },
        "source":"local"
    })
}
