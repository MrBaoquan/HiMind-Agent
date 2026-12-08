use crate::Options;
use std::error::Error;

use crate::app::control_plane_provider;

pub(crate) fn reconcile(
    options: &Options,
    agent_id: &str,
    dashboard_generation: &mut String,
) -> Result<Vec<String>, Box<dyn Error>> {
    if control_plane_provider::available(options) {
        crate::app::extension_reconciler::reconcile(options, agent_id, dashboard_generation)?;
    } else {
        crate::app::extension_reconciler::release_control_plane_policies()?;
    }
    Ok(Vec::new())
}

/// Reconcile user-managed extension updates independently of Dashboard.
pub(crate) fn reconcile_local_sources() -> Result<Vec<String>, Box<dyn Error>> {
    crate::app::system::without_extension_review(
        crate::app::extension_source::reconcile_auto_updates,
    )
}
