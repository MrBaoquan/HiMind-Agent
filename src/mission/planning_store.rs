//! Event snapshots reuse the existing FULL-synchronous Mission transaction.
//! The app must hold the existing per-Mission plan.lock across the whole flow.
use super::*;
use serde_json::{json, Value};

const EVENT: &str = "mission_plan_generation_state";
const SCHEMA: &str = "mission_plan_generation.v1";
const MAX_REPLY: usize = 64 * 1024;

// Project only evidence metadata to existing public snapshot/events.list callers.
// The underlying private Mission DB retains immutable complete raw text.
pub(super) fn public_plan_event_payload(event_type: &str, mut payload: Value) -> Value {
    if event_type == EVENT {
        if let Some(attempts) = payload.get_mut("attempts").and_then(Value::as_array_mut) {
            for attempt in attempts {
                if let Some(object) = attempt.as_object_mut() {
                    object.remove("validation_error");
                    object.remove("validated_proposal");
                }
                if let Some(reply) = attempt.get_mut("reply").and_then(Value::as_object_mut) {
                    reply.remove("text");
                    reply.remove("provider_session_id");
                    reply.remove("usage_receipt");
                    reply.remove("native_evidence");
                    reply.remove("endpoint");
                }
            }
        }
        if let Some(object) = payload.as_object_mut() {
            object.remove("manual_resolution");
            object.remove("legacy_evidence");
        }
    } else if event_type == "manual_plan_proposed" {
        if let Some(object) = payload.as_object_mut() {
            object.remove("input");
            object.remove("legacy_meter_evidence");
        }
    }
    payload
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanningReply {
    // Host-observed complete return, never reconstructed from a client reference.
    pub text: String,
    pub provider: String,
    pub configured_model: String,
    // A returned model label is not proof of a per-round server-side model.
    pub reported_model: Option<String>,
    pub service_source: String,
    pub endpoint: String,
    // codex_native_checked or host_observed_complete. No fabricated session IDs.
    pub completion_source: String,
    pub observed_at: String,
    pub provider_session_id: Option<String>,
    pub usage_receipt: Option<Value>,
    /// Host observations for the pinned ACP planner; never an execution grant.
    /// Optional so historical planning records retain their original JSON/hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_evidence: Option<Value>,
    // available only for a validated native receipt; otherwise unavailable.
    pub receipt_status: String,
    pub usage: Option<crate::agent_core_contracts::LocalRunUsage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanningAttempt {
    pub run_id: String,
    pub state: String,
    pub reply: Option<PlanningReply>,
    pub reply_sha256: String,
    pub validated_proposal: Option<MissionPlanProposal>,
    pub validation_error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanningGeneration {
    pub schema_version: String,
    pub generation_id: String,
    pub mission_id: String,
    pub base_revision: u64,
    pub request_id: String,
    pub input_sha256: String,
    pub state: String,
    pub attempts: Vec<PlanningAttempt>,
    pub legacy_evidence: Vec<Value>,
    // Separate field: manual replacement never rewrites native state to success.
    pub manual_resolution: Option<Value>,
    pub applied_revision: Option<u64>,
    pub applied_plan_sha256: Option<String>,
}

pub(crate) enum PlanningAdmission {
    Launch(PlanningGeneration),
    Existing(PlanningGeneration),
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn fingerprint(mission: &MissionView) -> Result<String, Box<dyn Error>> {
    // Exclude usage/updated_at: meter delivery must not invalidate the intent.
    Ok(digest(&serde_json::to_vec(&json!({
        "mission_id":mission.mission_id,"revision":mission.plan_revision,
        "plan_sha256":mission.plan_sha256,"status":mission.status,
        "title":mission.title,"objective":mission.objective,
        "workspace":mission.workspace,"acceptance_criteria":mission.acceptance_criteria,
        "workflow":mission.workflow,"assignment":mission.assignment,"plan_mode":mission.plan_mode,
        "handoff":mission.handoff,"confirmation":mission.confirmation,
        "budget":mission.budget,"scheduling":mission.scheduling,
        "planner_format_contract":crate::mission::PLAN_FORMAT_CONTRACT,
    }))?))
}

fn request_id(value: &str) -> Result<(), Box<dyn Error>> {
    if !(8..=160).contains(&value.len())
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        || !value
            .bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        return Err("invalid durable planner request_id".into());
    }
    Ok(())
}

fn bounded_metadata(value: &str, maximum: usize) -> bool {
    value.len() <= maximum && !value.chars().any(char::is_control)
}

fn reply_evidence(reply: &PlanningReply, run: &str) -> Result<(), Box<dyn Error>> {
    if reply.text.len() > MAX_REPLY
        || reply.provider.trim().is_empty()
        || reply.observed_at.is_empty()
        || !bounded_metadata(&reply.provider, 160)
        || !bounded_metadata(&reply.configured_model, 512)
        || reply
            .reported_model
            .as_ref()
            .is_some_and(|s| !bounded_metadata(s, 512))
        || !bounded_metadata(&reply.service_source, 64)
        || !bounded_metadata(&reply.endpoint, 1024)
        || reply
            .provider_session_id
            .as_ref()
            .is_some_and(|s| s.is_empty() || !bounded_metadata(s, 512))
    {
        return Err("planner host-observed complete response metadata is invalid".into());
    }
    if reply.provider == crate::runtime::PROVIDER_CODEX {
        let session = reply
            .provider_session_id
            .as_deref()
            .ok_or("Codex native session missing")?;
        let receipt = reply
            .usage_receipt
            .as_ref()
            .ok_or("Codex usage receipt missing")?;
        if reply.completion_source != "codex_native_checked"
            || reply.native_evidence.is_some()
            || reply.receipt_status != "available"
            || receipt["schema_version"] != "codex_usage_receipt.v1"
            || receipt["run_id"] != run
            || receipt["provider_session_id"] != session
            || crate::runtime::codex_usage::increment(receipt) != reply.usage
        {
            return Err("Codex complete response does not match its native receipt".into());
        }
    } else if reply.provider == "acp.opencode" {
        acp_reply_evidence(reply, run)?;
    } else if reply.completion_source != "host_observed_complete"
        || reply.receipt_status != "unavailable"
        || reply.usage_receipt.is_some()
        || reply.native_evidence.is_some()
    {
        // Existing generic coordinator outcomes expose no native receipt. Preserve
        // their real provider/model/source; do not manufacture Codex provenance.
        return Err("generic coordinator outcome cannot claim a native receipt".into());
    }
    Ok(())
}

fn acp_reply_evidence(reply: &PlanningReply, run: &str) -> Result<(), Box<dyn Error>> {
    let evidence = reply
        .native_evidence
        .as_ref()
        .ok_or("ACP planner evidence missing")?;
    let session = reply
        .provider_session_id
        .as_deref()
        .ok_or("ACP planner session missing")?;
    let instance = evidence["runtime_instance_id"]
        .as_str()
        .ok_or("ACP planner instance missing")?;
    crate::workflow::validate_runtime_instance(&reply.provider, Some(instance))?;
    let expected_model = reply
        .configured_model
        .strip_prefix("acp:opencode:")
        .filter(|s| !s.is_empty())
        .ok_or("ACP planner model namespace mismatch")?;
    let summary = &evidence["journal_evidence"];
    let launch = &evidence["installation"];
    if reply.completion_source != "acp_native_checked"
        || reply.receipt_status != "unavailable"
        || reply.usage_receipt.is_some()
        || reply.reported_model.as_deref() != Some(expected_model)
        || evidence["schema_version"] != "acp_planning_evidence.v1"
        || evidence["run_id"] != run
        || evidence["executor_identity"] != format!("{run}:1")
        || evidence["provider"] != reply.provider
        || evidence["session_id"] != session
        || evidence["permission_mode"] != "read_only"
        || evidence["permission_policy"] != "deny"
        || evidence["native_permission_mode"] != "read_only"
        || evidence["stop_reason"] != "end_turn"
        || crate::runtime::acp::opencode_policy::NativeProfile::from_id(
            evidence["runtime_profile"].as_str().unwrap_or_default(),
        )
        .is_none()
        || launch["schema_version"] != "runtime_launch.v1"
        || launch["run_id"] != run
        || launch["provider_id"] != reply.provider
        || launch["instance_id"] != instance
        || launch["pid"].as_u64().is_none_or(|pid| pid == 0)
        || launch["executable"].as_str().is_none_or(|s| s.is_empty())
        || summary["native_thread_id"] != session
        || summary["turn_started_observed"] != true
        || summary["terminal_observation"] != "completed"
        || summary["terminal_event_count"] != 1
        || summary["events_after_terminal"] != 0
    {
        return Err("ACP complete planning response differs from its native observation".into());
    }
    Ok(())
}

fn replay_applied(
    db: &Connection,
    mission: &str,
    revision: u64,
    hash: &str,
) -> Result<MissionView, Box<dyn Error>> {
    let current = load_mission(db, mission)?.ok_or("mission missing")?;
    if current.plan_revision != revision || current.plan_sha256 != hash {
        return Err("stale original planning outcome: current plan differs from the recorded applied revision/hash; no request was reissued".into());
    }
    // Return this already-loaded result, never self.get after releasing the tx.
    Ok(current)
}

fn generation_on(
    db: &Connection,
    mission: &str,
    generation: &str,
) -> Result<Option<PlanningGeneration>, Box<dyn Error>> {
    decision_event(
        db,
        "mission_id=?1 AND event_type=?2 AND json_extract(payload_json,'$.generation_id')=?3",
        params![mission, EVENT, generation],
        true,
    )?
    .map(|e| decode(e.payload, mission))
    .transpose()
}

pub(super) fn revision_on(
    db: &Connection,
    mission: &str,
    revision: u64,
) -> Result<Option<PlanningGeneration>, Box<dyn Error>> {
    decision_event(
        db,
        "mission_id=?1 AND event_type=?2 AND json_extract(payload_json,'$.base_revision')=?3",
        params![mission, EVENT, revision as i64],
        true,
    )?
    .map(|e| decode(e.payload, mission))
    .transpose()
}

fn request_on(
    db: &Connection,
    mission: &str,
    request: &str,
) -> Result<Option<PlanningGeneration>, Box<dyn Error>> {
    let first = decision_event(
        db,
        "mission_id=?1 AND event_type=?2 AND json_extract(payload_json,'$.request_id')=?3",
        params![mission, EVENT, request],
        false,
    )?;
    match first {
        Some(event) => {
            let original = decode(event.payload, mission)?;
            generation_on(db, mission, &original.generation_id)
        }
        None => Ok(None),
    }
}

fn decode(value: Value, mission: &str) -> Result<PlanningGeneration, Box<dyn Error>> {
    let record: PlanningGeneration = serde_json::from_value(value)?;
    if record.schema_version != SCHEMA
        || record.mission_id != mission
        || record.generation_id != format!("plan:{mission}:{}", record.base_revision)
        || record.attempts.len() > 2
    {
        return Err("durable planner generation identity is invalid".into());
    }
    request_id(&record.request_id)?;
    for (index, attempt) in record.attempts.iter().enumerate() {
        let base = format!("mission-plan-{mission}-{}", record.base_revision);
        let expected = if index == 0 {
            format!("{base}:PLAN")
        } else {
            format!("{base}-format-retry-{index}:PLAN")
        };
        if attempt.run_id != expected {
            return Err("planner attempt run identity drift".into());
        }
        if let Some(reply) = &attempt.reply {
            reply_evidence(reply, &attempt.run_id)?;
            if digest(reply.text.as_bytes()) != attempt.reply_sha256 {
                return Err("planner complete reply evidence is invalid".into());
            }
        } else if matches!(
            attempt.state.as_str(),
            "response_complete" | "rejected" | "validated"
        ) {
            return Err("planner reply missing before validation".into());
        }
    }
    Ok(record)
}

fn persist(
    tx: &rusqlite::Transaction<'_>,
    record: &PlanningGeneration,
) -> Result<(), Box<dyn Error>> {
    let encoded = serde_json::to_value(record)?;
    decode(encoded.clone(), &record.mission_id)?;
    append_event_tx(
        tx,
        &record.mission_id,
        EVENT,
        "",
        "规划持久状态已更新；不代表已确认或执行",
        encoded,
        &now_stamp(),
    )?;
    Ok(())
}

fn checked_snapshot(
    db: &Connection,
    snapshot: &MissionView,
    record: &PlanningGeneration,
) -> Result<MissionView, Box<dyn Error>> {
    let current = load_mission(db, &snapshot.mission_id)?.ok_or("mission missing")?;
    if current.plan_revision != record.base_revision
        || fingerprint(&current)? != record.input_sha256
        || fingerprint(snapshot)? != record.input_sha256
    {
        return Err("planning input changed; preserve evidence and request manual review".into());
    }
    Ok(current)
}

impl MissionStore {
    pub(crate) fn manual_plan_expected_revision(
        &self,
        mission: &str,
        request: &str,
    ) -> Result<Option<u64>, Box<dyn Error>> {
        request_id(request)?;
        let db = self.connection()?;
        let event = decision_event(
            &db,
            "mission_id=?1 AND event_type='manual_plan_proposed' AND json_extract(payload_json,'$.request_id')=?2",
            params![mission, request],
            false,
        )?;
        event
            .map(|e| {
                e.payload["input"]["expected_revision"]
                    .as_u64()
                    .ok_or_else(|| "original manual expected revision missing".into())
            })
            .transpose()
    }

    pub(crate) fn plan_generation_request(
        &self,
        mission: &str,
        request: &str,
    ) -> Result<Option<PlanningGeneration>, Box<dyn Error>> {
        request_id(request)?;
        request_on(&self.connection()?, mission, request)
    }

    pub(crate) fn check_plan_generation_snapshot(
        &self,
        snapshot: &MissionView,
        generation: &str,
    ) -> Result<(), Box<dyn Error>> {
        let db = self.connection()?;
        let record = generation_on(&db, &snapshot.mission_id, generation)?
            .ok_or("planner generation missing")?;
        checked_snapshot(&db, snapshot, &record)?;
        Ok(())
    }

    pub(crate) fn admit_plan_generation(
        &self,
        snapshot: &MissionView,
        request: &str,
        legacy: &[Value],
    ) -> Result<PlanningAdmission, Box<dyn Error>> {
        request_id(request)?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Request replay precedes current-revision checks after a lost ACK.
        if let Some(old) = request_on(&tx, &snapshot.mission_id, request)? {
            tx.commit()?;
            return Ok(PlanningAdmission::Existing(old));
        }
        if decision_event(&tx,
            "mission_id=?1 AND event_type='manual_plan_proposed' AND json_extract(payload_json,'$.request_id')=?2",
            params![snapshot.mission_id,request],false)?.is_some() {
            return Err("native planning request_id collides with a manual request".into());
        }
        let current = load_mission(&tx, &snapshot.mission_id)?.ok_or("mission missing")?;
        if fingerprint(&current)? != fingerprint(snapshot)? {
            return Err("stale planning snapshot".into());
        }
        if let Some(old) = revision_on(&tx, &current.mission_id, current.plan_revision)? {
            return Err(format!(
                "plan revision already has request {} ({}) — reconcile that request or submit a manual proposal",
                old.request_id, old.state
            ).into());
        }
        if !matches!(
            current.status,
            MissionStatus::Draft | MissionStatus::Planned | MissionStatus::AwaitingConfirmation
        ) {
            return Err("mission status does not admit a planning request".into());
        }
        let run_id = format!(
            "mission-plan-{}-{}:PLAN",
            current.mission_id, current.plan_revision
        );
        // The provider accepts ':PLAN', but Mission usage records require a
        // <=160 byte ID with no colon. Reject before opening a paid run.
        require_id(
            "plan_usage_run_id",
            run_id
                .strip_suffix(":PLAN")
                .ok_or("planner run ID invalid")?,
        )?;
        let held = !legacy.is_empty();
        let record = PlanningGeneration {
            schema_version: SCHEMA.into(),
            generation_id: format!("plan:{}:{}", current.mission_id, current.plan_revision),
            mission_id: current.mission_id.clone(),
            base_revision: current.plan_revision,
            request_id: request.into(),
            input_sha256: fingerprint(&current)?,
            state: if held { "legacy_hold" } else { "started" }.into(),
            attempts: if held {
                vec![]
            } else {
                vec![PlanningAttempt {
                    run_id,
                    state: "started".into(),
                    reply: None,
                    reply_sha256: String::new(),
                    validated_proposal: None,
                    validation_error: String::new(),
                }]
            },
            legacy_evidence: legacy.to_vec(),
            manual_resolution: None,
            applied_revision: None,
            applied_plan_sha256: None,
        };
        persist(&tx, &record)?;
        tx.commit()?;
        Ok(if held {
            PlanningAdmission::Existing(record)
        } else {
            PlanningAdmission::Launch(record)
        })
    }

    pub(crate) fn record_plan_reply(
        &self,
        mission: &str,
        generation: &str,
        run: &str,
        reply: &PlanningReply,
    ) -> Result<PlanningGeneration, Box<dyn Error>> {
        self.update_planning(mission, generation, |record| {
            let attempt = record
                .attempts
                .last_mut()
                .ok_or("planner attempt missing")?;
            if attempt.run_id != run {
                return Err("planner reply run mismatch".into());
            }
            let reply_hash = digest(reply.text.as_bytes());
            if let Some(existing) = &attempt.reply {
                if serde_json::to_value(existing)? != serde_json::to_value(reply)? {
                    return Err("planner reply conflicts with immutable complete output".into());
                }
                return Ok(false);
            }
            if attempt.state != "started" || record.manual_resolution.is_some() {
                return Err("planner attempt cannot accept a late completion".into());
            }
            attempt.reply = Some(reply.clone());
            attempt.reply_sha256 = reply_hash;
            attempt.state = "response_complete".into();
            record.state = "response_complete".into();
            Ok(true)
        })
    }

    pub(crate) fn record_plan_unknown(
        &self,
        mission: &str,
        generation: &str,
        run: &str,
        reason: &str,
    ) -> Result<PlanningGeneration, Box<dyn Error>> {
        self.update_planning(mission, generation, |record| {
            let attempt = record
                .attempts
                .last_mut()
                .ok_or("planner attempt missing")?;
            if attempt.run_id != run {
                return Err("planner failure run mismatch".into());
            }
            if attempt.reply.is_some() {
                return Ok(false);
            } // never erase a durable complete reply
            if attempt.state != "started" || record.manual_resolution.is_some() {
                return Err(
                    "cannot overwrite a terminal or manually resolved planning attempt".into(),
                );
            }
            attempt.state = "unknown".into();
            attempt.validation_error = reason.chars().take(2000).collect();
            record.state = "unknown".into();
            Ok(true)
        })
    }

    pub(crate) fn record_plan_validation(
        &self,
        mission: &str,
        generation: &str,
        proposal: Option<&MissionPlanProposal>,
        error: &str,
    ) -> Result<PlanningGeneration, Box<dyn Error>> {
        self.update_planning(mission, generation, |record| {
            let attempt = record
                .attempts
                .last_mut()
                .ok_or("planner attempt missing")?;
            if attempt.state != "response_complete"
                || attempt.reply.is_none()
                || record.manual_resolution.is_some()
            {
                return Err("only a complete reply can be validated".into());
            }
            if let Some(proposal) = proposal {
                // Caller has applied the existing scheduler/assignment checks.
                validate_proposal(proposal)?;
                attempt.validated_proposal = Some(proposal.clone());
                attempt.state = "validated".into();
                record.state = "validated".into();
            } else {
                if error.trim().is_empty() {
                    return Err("explicit validation error required".into());
                }
                // Strong boundary: this minimal draft grants one paid retry only
                // for the exact pure parser/shape/contract error of the stored
                // complete text. Scheduler, authority, time, I/O and store errors
                // cannot be laundered through this method into format rejection.
                let actual = crate::mission::parse_validated_plan_json(
                    &attempt
                        .reply
                        .as_ref()
                        .ok_or("complete response missing")?
                        .text,
                )
                .err()
                .ok_or("stored output has no deterministic parser/contract rejection")?;
                if actual != error {
                    return Err(
                        "format rejection differs from the stored response's pure contract result"
                            .into(),
                    );
                }
                attempt.validation_error = error.chars().take(2000).collect();
                attempt.state = "rejected".into();
                record.state = "rejected".into();
            }
            Ok(true)
        })
    }

    pub(crate) fn admit_plan_format_retry(
        &self,
        snapshot: &MissionView,
        generation: &str,
    ) -> Result<PlanningGeneration, Box<dyn Error>> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut record = generation_on(&tx, &snapshot.mission_id, generation)?
            .ok_or("planner generation missing")?;
        checked_snapshot(&tx, snapshot, &record)?;
        if record.manual_resolution.is_some()
            || record.state != "rejected"
            || record.attempts.len() != 1
            || record.attempts[0].reply.is_none()
            || record.attempts[0].validation_error.is_empty()
        {
            return Err(
                "format retry requires one durable complete, deterministically rejected reply"
                    .into(),
            );
        }
        let run_id = format!(
            "mission-plan-{}-{}-format-retry-1:PLAN",
            record.mission_id, record.base_revision
        );
        require_id(
            "plan_usage_run_id",
            run_id
                .strip_suffix(":PLAN")
                .ok_or("planner retry run ID invalid")?,
        )?;
        record.attempts.push(PlanningAttempt {
            run_id,
            state: "started".into(),
            reply: None,
            reply_sha256: String::new(),
            validated_proposal: None,
            validation_error: String::new(),
        });
        record.state = "started".into();
        persist(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    }

    pub(crate) fn commit_generated_plan(
        &self,
        snapshot: &MissionView,
        generation: &str,
    ) -> Result<MissionView, Box<dyn Error>> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut record = generation_on(&tx, &snapshot.mission_id, generation)?
            .ok_or("planner generation missing")?;
        if record.state == "applied" {
            let revision = record.applied_revision.ok_or("applied revision missing")?;
            let hash = record
                .applied_plan_sha256
                .as_deref()
                .ok_or("applied plan hash missing")?;
            let original = replay_applied(&tx, &snapshot.mission_id, revision, hash)?;
            tx.commit()?;
            return Ok(original);
        }
        let current = checked_snapshot(&tx, snapshot, &record)?;
        if record.state != "validated" || record.manual_resolution.is_some() {
            return Err("no durable validated planner output".into());
        }
        let proposal = record
            .attempts
            .last()
            .and_then(|a| a.validated_proposal.as_ref())
            .ok_or("validated proposal missing")?;
        propose_plan_tx(&tx, &current, proposal)?;
        let applied =
            load_mission(&tx, &current.mission_id)?.ok_or("mission missing after proposal")?;
        record.state = "applied".into();
        record.applied_revision = Some(applied.plan_revision);
        record.applied_plan_sha256 = Some(applied.plan_sha256.clone());
        persist(&tx, &record)?;
        let result = replay_applied(
            &tx,
            &current.mission_id,
            applied.plan_revision,
            &applied.plan_sha256,
        )?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn propose_manual_plan(
        &self,
        mission: &str,
        expected_revision: u64,
        request: &str,
        proposal: &MissionPlanProposal,
        reason: &str,
        source_reference: Option<&str>,
    ) -> Result<MissionView, Box<dyn Error>> {
        request_id(request)?;
        if reason.trim().is_empty()
            || reason.chars().count() > 2000
            || reason.chars().any(char::is_control)
            || source_reference.is_some_and(|s| {
                s.trim().is_empty() || s.chars().count() > 1024 || s.chars().any(char::is_control)
            })
        {
            return Err(
                "manual proposal requires a bounded reason and optional client-provided reference"
                    .into(),
            );
        }
        let input = json!({"expected_revision":expected_revision,"proposal":proposal,"reason":reason,
            "source_reference":source_reference,"source_reference_trust":"client_provided"});
        let input_hash = digest(&serde_json::to_vec(&input)?);
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(previous) = decision_event(
            &tx,
            "mission_id=?1 AND event_type='manual_plan_proposed' AND json_extract(payload_json,'$.request_id')=?2",
            params![mission, request],
            false,
        )? {
            if previous.payload["input_sha256"] != input_hash {
                return Err("manual request_id conflicts with its original payload".into());
            }
            let revision = previous.payload["plan_revision"]
                .as_u64()
                .ok_or("original manual revision missing")?;
            let hash = previous.payload["plan_sha256"]
                .as_str()
                .ok_or("original manual plan hash missing")?;
            let original = replay_applied(&tx, mission, revision, hash)?;
            tx.commit()?;
            return Ok(original);
        }
        let current = load_mission(&tx, mission)?.ok_or("mission missing")?;
        if current.plan_revision != expected_revision {
            return Err("manual proposal revision changed".into());
        }
        if !matches!(
            current.status,
            MissionStatus::Draft | MissionStatus::Planned | MissionStatus::AwaitingConfirmation
        ) {
            return Err("manual proposal requires an unconfirmed draft".into());
        }
        if request_on(&tx, mission, request)?.is_some() {
            return Err("manual request_id collides with a native planning request".into());
        }
        // This is a host read-only observation, separate from the untrusted
        // source_reference. It never includes raw native output or proves success.
        let legacy = crate::runtime::codex_usage::legacy_plan_reservations(
            &crate::runtime::codex_usage::default_root(),
            mission,
            expected_revision,
        )?;
        propose_plan_tx(&tx, &current, proposal)?;
        let applied = load_mission(&tx, mission)?.ok_or("mission missing after manual proposal")?;
        let manual = json!({"request_id":request,"input_sha256":input_hash,"input":input,
            "plan_revision":applied.plan_revision,"plan_sha256":applied.plan_sha256,
            "plan_source":"manual","native_business_success":false,"legacy_meter_evidence":legacy});
        append_event_tx(
            &tx,
            mission,
            "manual_plan_proposed",
            "",
            "人工修订已存为待确认草案；未执行",
            manual.clone(),
            &now_stamp(),
        )?;
        if let Some(mut record) = revision_on(&tx, mission, expected_revision)? {
            record.manual_resolution = Some(manual); // preserve prior unknown/rejected/native outcome
            persist(&tx, &record)?;
        }
        let result = replay_applied(&tx, mission, applied.plan_revision, &applied.plan_sha256)?;
        tx.commit()?;
        Ok(result)
    }

    fn update_planning(
        &self,
        mission: &str,
        generation: &str,
        change: impl FnOnce(&mut PlanningGeneration) -> Result<bool, Box<dyn Error>>,
    ) -> Result<PlanningGeneration, Box<dyn Error>> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut record =
            generation_on(&tx, mission, generation)?.ok_or("planner generation missing")?;
        if change(&mut record)? {
            persist(&tx, &record)?;
        }
        tx.commit()?;
        Ok(record)
    }
}

pub(super) fn propose_plan_tx(
    transaction: &rusqlite::Transaction<'_>,
    mission: &MissionView,
    proposal: &MissionPlanProposal,
) -> Result<(), Box<dyn Error>> {
    let mission_id = &mission.mission_id;
    validate_proposal(proposal)?;
    let assigned = if mission.workflow.is_some() {
        let assignment = mission
            .assignment
            .as_ref()
            .ok_or("mission roles must be assigned before planning")?;
        apply_assignment_to_plan(
            proposal,
            &MissionAssignmentInput {
                roles: assignment.roles.clone(),
                task_roles: assignment.task_roles.clone(),
                applied_by: assignment.applied_by.clone(),
                recommended: assignment.recommended,
            },
        )?
    } else {
        proposal.clone()
    };
    let proposal = &assigned;
    if mission.plan_mode == MissionPlanMode::Imported && !mission.plan_sha256.is_empty() {
        return Err("an imported plan cannot be silently replaced by a generated plan".into());
    }
    validate_task_paths(&proposal.tasks, &mission.workspace.root)?;
    if matches!(
        mission.status,
        MissionStatus::Completed | MissionStatus::Canceled
    ) {
        return Err("completed or canceled mission cannot accept a new plan".into());
    }
    if mission.tasks.iter().any(|task| {
        matches!(
            task.status,
            TaskStatus::Running | TaskStatus::AwaitingVerification
        )
    }) {
        return Err(
            "cannot replace a plan with an active implementation or verification attempt".into(),
        );
    }
    let revision = mission.plan_revision.saturating_add(1);
    let now = now_stamp();
    let current = load_mission(transaction, mission_id)?.ok_or("mission missing")?;
    if current.plan_revision != mission.plan_revision
        || current.plan_sha256 != mission.plan_sha256
        || current.status != mission.status
        || current.assignment != mission.assignment
        || current.workspace != mission.workspace
        || current.confirmation != mission.confirmation
        || current.tasks.iter().any(|task| {
            matches!(
                task.status,
                TaskStatus::Running | TaskStatus::AwaitingVerification
            )
        })
    {
        return Err(
            "mission changed while preparing the plan; read the current revision before retrying"
                .into(),
        );
    }
    // Shared integration dependency supplied by root. Scheduled human drafts
    // hash the prepared-workspace receipt; ordinary plans keep their old hash.
    let plan_sha256 = plan_hash_with_prepared_workspace_on(transaction, &current, proposal)?;
    transaction.execute(
        "UPDATE mission_runs SET status=?2,plan_revision=?3,plan_sha256=?4,plan_json=?5,
         confirmation_json=NULL,budget_json=?6,updated_at=?7 WHERE mission_id=?1",
        params![
            mission_id,
            MissionStatus::AwaitingConfirmation.as_str(),
            revision as i64,
            plan_sha256,
            serde_json::to_string(proposal)?,
            serde_json::to_string(&proposal.budget)?,
            now
        ],
    )?;
    append_event_tx(
        transaction,
        mission_id,
        "plan_proposed",
        "",
        format!(
            "计划修订 r{revision} 已生成，等待确认 {} 项任务",
            proposal.tasks.len()
        ),
        serde_json::json!({"plan_revision":revision,"plan_sha256":plan_sha256,
            "task_ids":proposal.tasks.iter().map(|task|task.id.clone()).collect::<Vec<_>>()}),
        &now,
    )?;
    Ok(())
}
