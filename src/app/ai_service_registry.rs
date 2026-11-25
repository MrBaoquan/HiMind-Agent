//! AI service deletion is a single control-plane use case for all transports.
use std::error::Error;

/// The store requires this proof; only this module can construct one, while the
/// registry lease still protects the reference checks through the actual delete.
pub(crate) struct DeletePermit {
    _private: (),
}

pub(crate) struct RemoveResult {
    pub removed: bool,
    pub was_active: bool,
}

pub(crate) fn remove(options: &crate::Options, id: &str) -> Result<RemoveResult, Box<dyn Error>> {
    let _registry = crate::store::ai_registry::lock()?;
    let profiles = crate::store::gateway_profiles::profiles_referencing_service(id)?;
    if !profiles.is_empty() {
        return Err(format!(
            "该服务仍被聚合入口引用：{}。请先修改或删除相关聚合入口。",
            profiles.join("、")
        )
        .into());
    }
    crate::app::ai_provider_import::ensure_service_not_in_use(options, id)?;
    let was_active = crate::store::ai_services::active_id()?.as_deref() == Some(id.trim());
    let removed = crate::store::ai_services::remove(id, &DeletePermit { _private: () })?;
    Ok(RemoveResult {
        removed,
        was_active,
    })
}
