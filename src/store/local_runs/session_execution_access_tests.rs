use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;

fn ledger() -> LocalRunLedger {
    let root = std::env::temp_dir().join(format!(
        "himind-access-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    LocalRunLedger::new(root.join("ledger.sqlite3"))
}

fn reference(native: &str) -> SessionRuntimeReference {
    SessionRuntimeReference::new_managed(
        crate::runtime::PROVIDER_CODEX,
        native,
        Some("C:/synthetic workspace".into()),
        None,
    )
    .unwrap()
}

#[test]
fn old_and_default_bindings_stay_text_only_and_new_access_survives_reopen() {
    let ledger = ledger();
    let old = ledger.register_session_binding(&reference("old")).unwrap();
    assert_eq!(
        ledger.session_execution_access(&old.session_id).unwrap(),
        None
    );
    let tools = ledger
        .register_session_binding_with_access(&reference("tools"), Some("workspace_tools"))
        .unwrap();
    let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
    assert_eq!(
        reopened
            .session_execution_access(&tools.session_id)
            .unwrap()
            .as_deref(),
        Some("workspace_tools")
    );
    assert_eq!(
        reopened.session_execution_access(&old.session_id).unwrap(),
        None
    );
}

#[test]
fn aliases_and_history_attachment_cannot_widen_or_reset_access() {
    let ledger = ledger();
    let old = ledger.register_session_binding(&reference("old")).unwrap();
    assert!(ledger
        .register_session_binding_with_access(&reference("old"), Some("workspace_tools"))
        .is_err());
    assert_eq!(
        ledger.session_execution_access(&old.session_id).unwrap(),
        None
    );
    let tools = ledger
        .register_session_binding_with_access(&reference("tools"), Some("workspace_tools"))
        .unwrap();
    let mut alias = reference("tools");
    alias.history_session_id = Some("codex:tools".into());
    assert_eq!(
        ledger.register_session_binding(&alias).unwrap().session_id,
        tools.session_id
    );
    assert_eq!(
        ledger
            .session_execution_access(&tools.session_id)
            .unwrap()
            .as_deref(),
        Some("workspace_tools")
    );
    assert!(ledger
        .register_session_binding_with_access(&alias, Some("workspace_tools_unelevated"))
        .is_err());
}

#[test]
fn invalid_access_rolls_back_binding_and_other_providers_cannot_receive_codex_tools() {
    let ledger = ledger();
    for value in ["full_access", "dangerFullAccess", "text_suggestions", ""] {
        assert!(ledger
            .register_session_binding_with_access(&reference("invalid-access"), Some(value))
            .is_err());
    }
    let other =
        SessionRuntimeReference::new_managed(crate::runtime::PROVIDER_BUILTIN, "dsh", None, None)
            .unwrap();
    assert!(ledger
        .register_session_binding_with_access(&other, Some("workspace_tools"))
        .is_err());
    assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 0);
}
