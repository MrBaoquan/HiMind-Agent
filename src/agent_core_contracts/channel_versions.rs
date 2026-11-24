//! Explicit channel contracts. Existing strict v1 schemas and bytes stay valid.
//! A serialized origin is an audit reference, never an authorization proof.
use super::*;
use crate::channels::contracts::{
    require_identifier, validate_realm, AdmittedRequest, ChannelRealm,
};

pub(crate) const CHANNEL_INTERACTION_SCHEMA_VERSION: &str = "interaction_envelope.v2";
pub(crate) const CHANNEL_LOCAL_RUN_SCHEMA_VERSION: &str = "local_run.v2";
pub(crate) const CHANNEL_RUN_PROJECTION_SCHEMA_VERSION: &str = "run_projection.v2";
pub(crate) const CHANNEL_ORIGIN_SCHEMA_VERSION: &str = "himind.channel-origin.v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelOriginReference {
    pub schema_version: String,
    pub request_id: String,
    pub provider_id: String,
    pub instance_id: String,
    pub instance_generation: u64,
    pub principal_binding_id: String,
    pub principal_binding_revision: u64,
    pub endpoint_revision: u64,
    pub realm: ChannelRealm,
}

impl From<&AdmittedRequest> for ChannelOriginReference {
    fn from(request: &AdmittedRequest) -> Self {
        Self {
            schema_version: CHANNEL_ORIGIN_SCHEMA_VERSION.into(),
            request_id: request.request_id.clone(),
            provider_id: request.provider_id.clone(),
            instance_id: request.instance_id.clone(),
            instance_generation: request.instance_generation,
            principal_binding_id: request.principal_binding_id.clone(),
            principal_binding_revision: request.principal_binding_revision,
            endpoint_revision: request.endpoint_revision,
            realm: request.realm.clone(),
        }
    }
}

impl ChannelOriginReference {
    pub(crate) fn validate(&self) -> Result<(), String> {
        require_schema_version(
            "channel origin",
            &self.schema_version,
            CHANNEL_ORIGIN_SCHEMA_VERSION,
        )?;
        for (field, value) in [
            ("REQUEST_ID", self.request_id.as_str()),
            ("PROVIDER_ID", self.provider_id.as_str()),
            ("INSTANCE_ID", self.instance_id.as_str()),
            ("PRINCIPAL_BINDING_ID", self.principal_binding_id.as_str()),
        ] {
            require_identifier(field, value)?;
        }
        if !(8..=128).contains(&self.request_id.len())
            || !self
                .request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        {
            return Err("CHANNEL_ORIGIN_REQUEST_ID_INVALID".into());
        }
        if [
            self.instance_generation,
            self.principal_binding_revision,
            self.endpoint_revision,
        ]
        .iter()
        .any(|revision| *revision == 0 || *revision > i64::MAX as u64)
        {
            return Err("CHANNEL_ORIGIN_REVISION_INVALID".into());
        }
        validate_realm(&self.realm)
    }
}

pub(super) fn validate_interaction(interaction: &InteractionEnvelope) -> Result<(), String> {
    if interaction.source != InteractionSource::Channel {
        require_schema_version(
            "interaction envelope",
            &interaction.schema_version,
            INTERACTION_ENVELOPE_SCHEMA_VERSION,
        )?;
        if interaction.policy_context.get("channel_origin").is_some() {
            return Err("CHANNEL_ORIGIN_SOURCE_MISMATCH".into());
        }
        return Ok(());
    }
    require_schema_version(
        "channel interaction envelope",
        &interaction.schema_version,
        CHANNEL_INTERACTION_SCHEMA_VERSION,
    )?;
    let origin = interaction
        .channel_origin()?
        .ok_or("CHANNEL_ORIGIN_REQUIRED")?;
    if origin.request_id != interaction.correlation_id {
        return Err("CHANNEL_ORIGIN_CORRELATION_MISMATCH".into());
    }
    Ok(())
}

impl InteractionEnvelope {
    /// No origin is inferred from a v1 source or arbitrary business-context JSON.
    pub(crate) fn channel_origin(&self) -> Result<Option<ChannelOriginReference>, String> {
        if self.source != InteractionSource::Channel {
            return Ok(None);
        }
        require_schema_version(
            "channel interaction envelope",
            &self.schema_version,
            CHANNEL_INTERACTION_SCHEMA_VERSION,
        )?;
        let origin: ChannelOriginReference = serde_json::from_value(
            self.policy_context
                .get("channel_origin")
                .cloned()
                .ok_or("CHANNEL_ORIGIN_REQUIRED")?,
        )
        .map_err(|_| "CHANNEL_ORIGIN_INVALID".to_string())?;
        if self
            .policy_context
            .as_object()
            .is_none_or(|object| object.len() != 1 || !object.contains_key("channel_origin"))
        {
            return Err("CHANNEL_ORIGIN_CONTEXT_INVALID".into());
        }
        origin.validate()?;
        Ok(Some(origin))
    }
}

pub(super) fn validate_run_version(
    version: &str,
    source: &InteractionSource,
) -> Result<(), String> {
    let expected = if *source == InteractionSource::Channel {
        CHANNEL_LOCAL_RUN_SCHEMA_VERSION
    } else {
        LOCAL_RUN_SCHEMA_VERSION
    };
    require_schema_version("local run", version, expected)
}

pub(super) fn validate_projection_version(projection: &RunProjection) -> Result<(), String> {
    let channel = projection.interaction.source == InteractionSource::Channel
        || projection.run.source == InteractionSource::Channel;
    let expected = if channel {
        CHANNEL_RUN_PROJECTION_SCHEMA_VERSION
    } else {
        RUN_PROJECTION_SCHEMA_VERSION
    };
    require_schema_version("run projection", &projection.schema_version, expected)?;
    if !channel
        && channel_projection_is_local(
            &serde_json::to_value(projection).map_err(|_| "RUN_PROJECTION_INVALID")?,
        )
    {
        return Err("CHANNEL_PROJECTION_SOURCE_MISMATCH".into());
    }
    if channel
        && (projection.interaction.source != projection.run.source
            || projection.interaction.transport != projection.run.transport
            || projection.interaction.workspace_ref != projection.run.workspace_ref)
    {
        return Err("CHANNEL_PROJECTION_CONTEXT_MISMATCH".into());
    }
    Ok(())
}

/// The current Dashboard endpoint only accepts v1. All channel projections remain
/// local until explicit version negotiation and an organization egress policy exist.
pub(crate) fn require_dashboard_v1_projection(payload: &Value) -> Result<(), String> {
    if channel_projection_is_local(payload) {
        return Err("CHANNEL_PROJECTION_LOCAL_ONLY".into());
    }
    let projection: RunProjection = serde_json::from_value(payload.clone())
        .map_err(|_| "DASHBOARD_PROJECTION_INVALID".to_string())?;
    if projection.schema_version != RUN_PROJECTION_SCHEMA_VERSION
        || projection.interaction.source == InteractionSource::Channel
        || projection.run.source == InteractionSource::Channel
    {
        return Err("CHANNEL_PROJECTION_LOCAL_ONLY".into());
    }
    projection
        .validate()
        .map_err(|_| "DASHBOARD_PROJECTION_INVALID".into())
}

pub(crate) fn channel_projection_is_local(payload: &Value) -> bool {
    payload["schema_version"] == CHANNEL_RUN_PROJECTION_SCHEMA_VERSION
        || payload["interaction"]["schema_version"] == CHANNEL_INTERACTION_SCHEMA_VERSION
        || payload["run"]["schema_version"] == CHANNEL_LOCAL_RUN_SCHEMA_VERSION
        || payload["interaction"]["source"] == "channel"
        || payload["run"]["source"] == "channel"
        || payload["interaction"]["policy_context"]
            .get("channel_origin")
            .is_some()
}

#[cfg(test)]
pub(crate) fn channel_test_projection() -> RunProjection {
    let mut projection: RunProjection = serde_json::from_str(include_str!(
        "../../contracts/agent-core/v1/examples/run-projection.example.json"
    ))
    .unwrap();
    projection.schema_version = CHANNEL_RUN_PROJECTION_SCHEMA_VERSION.into();
    projection.interaction.schema_version = CHANNEL_INTERACTION_SCHEMA_VERSION.into();
    projection.interaction.source = InteractionSource::Channel;
    projection.interaction.transport = InteractionTransport::Queue;
    projection.interaction.policy_context = serde_json::json!({"channel_origin": {
        "schema_version": CHANNEL_ORIGIN_SCHEMA_VERSION,
        "request_id": projection.interaction.correlation_id,
        "provider_id": "org.example.provider",
        "instance_id": "personal-im",
        "instance_generation": 1,
        "principal_binding_id": "own-sender",
        "principal_binding_revision": 1,
        "endpoint_revision": 1,
        "realm": {"kind":"personal"}
    }});
    projection.run.schema_version = CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
    projection.run.source = InteractionSource::Channel;
    projection.run.transport = InteractionTransport::Queue;
    projection
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn v1_sources_stay_v1_and_do_not_infer_channel_authority() {
        let fixture: RunProjection = serde_json::from_str(include_str!(
            "../../contracts/agent-core/v1/examples/run-projection.example.json"
        ))
        .unwrap();
        for source in [
            InteractionSource::Dashboard,
            InteractionSource::Dingtalk,
            InteractionSource::Mcp,
            InteractionSource::Acp,
            InteractionSource::Cli,
            InteractionSource::Cron,
            InteractionSource::Tauri,
            InteractionSource::Local,
            InteractionSource::Workflow,
        ] {
            let mut old = fixture.clone();
            old.interaction.source = source.clone();
            old.run.source = source;
            old.validate().unwrap();
            let bytes = serde_json::to_vec(&old).unwrap();
            let read: RunProjection = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(serde_json::to_vec(&read).unwrap(), bytes);
            assert!(read.interaction.channel_origin().unwrap().is_none());
            require_dashboard_v1_projection(&serde_json::to_value(read).unwrap()).unwrap();
        }
    }

    #[test]
    fn channel_requires_explicit_v2_for_each_nested_contract() {
        let projection = channel_test_projection();
        projection.validate().unwrap();
        let mut invalid = projection.clone();
        invalid.schema_version = RUN_PROJECTION_SCHEMA_VERSION.into();
        assert!(invalid.validate().is_err());
        let mut invalid = projection.clone();
        invalid.interaction.schema_version = INTERACTION_ENVELOPE_SCHEMA_VERSION.into();
        assert!(invalid.validate().is_err());
        let mut invalid = projection;
        invalid.run.schema_version = LOCAL_RUN_SCHEMA_VERSION.into();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn channel_origin_is_required_versioned_bounded_and_correlated() {
        let base = channel_test_projection();
        for bad in [Value::Null, json!({}), json!({"schema_version":"future"})] {
            let mut invalid = base.clone();
            invalid.interaction.policy_context = json!({"channel_origin":bad});
            assert!(invalid.validate().is_err());
        }
        let mut invalid = base.clone();
        invalid.interaction.policy_context["platform_token"] = json!("never-in-contract");
        assert!(invalid.validate().is_err());
        for (key, value) in [
            ("request_id", json!("different-request")),
            ("instance_generation", json!(0)),
            ("principal_binding_revision", json!(0)),
            ("endpoint_revision", json!(0)),
            ("instance_id", json!("x".repeat(513))),
            ("unknown_grant", json!(true)),
        ] {
            let mut invalid = base.clone();
            invalid.interaction.policy_context["channel_origin"][key] = value;
            assert!(invalid.validate().is_err(), "{key}");
        }
    }

    #[test]
    fn mixed_projection_sources_transports_and_workspaces_are_rejected() {
        let base = channel_test_projection();
        let mut invalid = base.clone();
        invalid.run.source = InteractionSource::Local;
        invalid.run.schema_version = LOCAL_RUN_SCHEMA_VERSION.into();
        assert!(invalid.validate().is_err());
        let mut invalid = base.clone();
        invalid.run.transport = InteractionTransport::Http;
        assert!(invalid.validate().is_err());
        let mut invalid = base;
        invalid.run.workspace_ref = "another-workspace".into();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn unknown_versions_and_top_level_extensions_remain_rejected() {
        let mut projection = channel_test_projection();
        projection.interaction.schema_version = "interaction_envelope.v3".into();
        assert!(projection.validate().is_err());
        let mut value = serde_json::to_value(channel_test_projection()).unwrap();
        value["interaction"]["platform_token"] = json!("must-not-be-a-contract-field");
        assert!(serde_json::from_value::<RunProjection>(value).is_err());
    }

    #[test]
    fn second_provider_and_organization_origin_use_the_same_contract() {
        let mut projection = channel_test_projection();
        projection.interaction.policy_context["channel_origin"]["provider_id"] =
            json!("org.other.transport");
        projection.interaction.policy_context["channel_origin"]["realm"] =
            json!({"kind":"organization","connection_id":"office-connection"});
        projection.validate().unwrap();
        let value = serde_json::to_value(&projection).unwrap();
        assert_eq!(
            require_dashboard_v1_projection(&value).unwrap_err(),
            "CHANNEL_PROJECTION_LOCAL_ONLY"
        );
    }

    #[test]
    fn dashboard_rejects_channel_and_downgraded_origin_before_delivery() {
        let mut value = serde_json::to_value(channel_test_projection()).unwrap();
        assert_eq!(
            require_dashboard_v1_projection(&value).unwrap_err(),
            "CHANNEL_PROJECTION_LOCAL_ONLY"
        );
        value["schema_version"] = json!(RUN_PROJECTION_SCHEMA_VERSION);
        value["interaction"]["schema_version"] = json!(INTERACTION_ENVELOPE_SCHEMA_VERSION);
        value["interaction"]["source"] = json!("local");
        value["run"]["schema_version"] = json!(LOCAL_RUN_SCHEMA_VERSION);
        value["run"]["source"] = json!("local");
        assert_eq!(
            require_dashboard_v1_projection(&value).unwrap_err(),
            "CHANNEL_PROJECTION_LOCAL_ONLY"
        );
    }
}
