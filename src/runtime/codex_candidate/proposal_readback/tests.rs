use super::*;
use serde_json::json;

const THREAD: &str = "01a1ff4a-1f92-7963-b5a8-1e09bba1f07c";
const TURN: &str = "01a1ff4a-1fce-7c51-8fc4-76a5f2903f4a";
const REQUEST: &str = "fixture-localrun:implement:1";
const WORKSPACE: &str = "C:/HiMind fixtures/candidate";
const PROMPT: &str = "Return one JSON object.\n";
const OUTPUT: &str = r#"{"ack":"HIMIND_R51_APP_SERVER"}"#;

fn binding<'a>(input_hash: &'a str, ack: Option<&'a str>) -> Binding<'a> {
    Binding {
        thread_id: THREAD,
        request_id: REQUEST,
        accepted_turn_id: ack,
        workspace: WORKSPACE,
        input_sha256: input_hash,
    }
}

fn meta() -> Value {
    json!({"thread":{"id":THREAD,"cwd":WORKSPACE}})
}

fn page() -> Value {
    json!({"nextCursor":null,"data":[{"id":TURN,"status":"completed","itemsView":"full",
    "items":[
        {"type":"userMessage","id":"user","clientId":REQUEST,
         "content":[{"type":"text","text":PROMPT,"text_elements":[]}]},
        {"type":"agentMessage","id":"final","phase":"final_answer","text":OUTPUT}
    ]}]})
}

fn input_hash() -> String {
    format!("{:x}", Sha256::digest(PROMPT.as_bytes()))
}

#[test]
fn native_unphased_whitespace_is_not_a_proposal_or_a_second_final_answer() {
    let hash = input_hash();
    let binding = binding(&hash, Some(TURN));
    for phase in [None, Some(Value::Null)] {
        let mut padding = json!({"type":"agentMessage","id":"padding","text":" \n\t\u{2003}"});
        if let Some(phase) = phase {
            padding["phase"] = phase;
        }
        let mut result = page();
        result["data"][0]["items"]
            .as_array_mut()
            .unwrap()
            .insert(1, padding.clone());
        assert_eq!(
            observe(&binding, &meta(), &result),
            Ok(Observation::Completed {
                turn_id: TURN,
                proposal: OUTPUT
            })
        );
        result["data"][0]["items"].as_array_mut().unwrap().remove(2);
        assert_eq!(
            observe(&binding, &meta(), &result),
            Err("CODEX_PROPOSAL_INVALID_OUTPUT")
        );
        for invalid in [
            json!("not whitespace"),
            json!({}),
            json!("x".repeat(MAX_PROPOSAL_BYTES + 1)),
            json!(" ".repeat(MAX_PROPOSAL_BYTES + 1)),
            Value::Null,
        ] {
            let mut result = page();
            let mut bad = padding.clone();
            bad["text"] = invalid;
            result["data"][0]["items"]
                .as_array_mut()
                .unwrap()
                .insert(1, bad);
            assert!(observe(&binding, &meta(), &result).is_err());
        }
        for index in [0, 2] {
            let mut result = page();
            result["data"][0]["items"]
                .as_array_mut()
                .unwrap()
                .insert(index, padding.clone());
            assert!(observe(&binding, &meta(), &result).is_err());
        }
        let mut result = page();
        padding["phase"] = json!("unknown");
        result["data"][0]["items"]
            .as_array_mut()
            .unwrap()
            .insert(1, padding);
        assert!(observe(&binding, &meta(), &result).is_err());
    }
}

fn receipt(ack: Option<&str>) -> MissionProposalReadback {
    use crate::store::local_runs::mission_proposals::{
        MissionProposalBinding, MissionProposalObservation,
    };
    let digest = "a".repeat(64);
    MissionProposalReadback {
        binding: MissionProposalBinding {
            run_id: "run".into(),
            step_id: "implement".into(),
            attempt: 1,
            mission_id: "mission".into(),
            occurrence_id: "occurrence".into(),
            mission_plan_sha256: digest.clone(),
            workflow_plan_digest: format!("sha256:{digest}"),
            workspace_ref: WORKSPACE.into(),
            workspace_claim_sha256: digest.clone(),
            relative_file: "src/file.rs".into(),
            base_sha256: digest.clone(),
            input_sha256: input_hash(),
            provider: "personal.codex".into(),
            instance_id: "owned-instance".into(),
            native_provider_id: "himind".into(),
            native_config_sha256: digest.clone(),
            model: "gpt-6.1-sol".into(),
            native_session_id: THREAD.into(),
            native_input_id: REQUEST.into(),
            scope_sha256: None,
            pinned_scope_sha256: None,
            host_descriptor_sha256: None,
            purpose: None,
            readonly_review_packet_sha256: None,
        },
        observation: MissionProposalObservation {
            binding_sha256: digest,
            accepted_turn_id: ack.map(str::to_owned),
            terminal_sha256: None,
            target_sha256: None,
        },
        usage: None,
        frozen_sparse: None,
    }
}

#[test]
fn bound_input_exposes_only_original_qualified_user_bytes_with_or_without_ack() {
    for accepted in [None, Some(TURN)] {
        let receipt = receipt(accepted);
        for status in ["completed", "inProgress", "failed", "interrupted"] {
            let mut turns = page();
            turns["data"][0]["status"] = json!(status);
            let history = History {
                receipt: &receipt,
                metadata: meta(),
                turns,
            };
            assert_eq!(history.bound_input(), Ok(Some(PROMPT)));
            assert_eq!(history.qualified_usage(), Ok(None));
        }
    }
}

#[test]
fn bound_input_returns_none_when_history_has_no_matched_user() {
    let receipt = receipt(None);
    for turns in [
        json!({"nextCursor":null,"data":[]}),
        json!({"nextCursor":null,"data":[{"id":TURN,"status":"inProgress","items":[]}]}),
    ] {
        let history = History {
            receipt: &receipt,
            metadata: meta(),
            turns,
        };
        assert_eq!(history.bound_input(), Ok(None));
    }
}

#[test]
fn bound_input_cannot_bypass_history_identity_items_or_terminal_qualification() {
    let receipt = receipt(Some(TURN));
    let mut invalid = Vec::new();
    for (pointer, value) in [
        ("/nextCursor", json!("more")),
        ("/data/0/id", json!("other-turn")),
        ("/data/0/itemsView", json!("summary")),
        ("/data/0/items/0/clientId", json!("other-request")),
        ("/data/0/items/0/content/0/text", json!("Different bytes.")),
        ("/data/0/items/1/text", json!("not JSON")),
    ] {
        let mut turns = page();
        *turns.pointer_mut(pointer).unwrap() = value;
        invalid.push((meta(), turns));
    }
    let mut other_workspace = meta();
    other_workspace["thread"]["cwd"] = json!("C:/other");
    invalid.push((other_workspace, page()));
    for extra in [
        json!({"id":"tool","type":"commandExecution"}),
        json!({"id":"another-user","type":"userMessage","clientId":REQUEST,"content":[{"type":"text","text":PROMPT}]}),
    ] {
        let mut turns = page();
        turns["data"][0]["items"]
            .as_array_mut()
            .unwrap()
            .push(extra);
        invalid.push((meta(), turns));
    }
    for (metadata, turns) in invalid {
        let history = History {
            receipt: &receipt,
            metadata,
            turns,
        };
        assert_eq!(
            history.bound_input().unwrap_err(),
            history.observe().unwrap_err()
        );
    }
}

#[test]
fn lookup_without_ack_uses_only_two_read_methods_on_same_thread() {
    let receipt = receipt(None);
    let mut calls = Vec::new();
    let history = read_history(
        &receipt,
        "owned-instance",
        &receipt.binding.native_config_sha256,
        |method, params| {
            calls.push((method, params));
            Ok(match method {
                "thread/read" => {
                    json!({"thread":{"id":THREAD,"cwd":WORKSPACE,"modelProvider":"himind"}})
                }
                "thread/turns/list" => page(),
                _ => panic!("lookups must not send or resume native input"),
            })
        },
    )
    .unwrap();
    assert_eq!(
        history.observe(),
        Ok(Observation::Completed {
            turn_id: TURN,
            proposal: OUTPUT
        })
    );
    assert_eq!(history.qualified_usage(), Ok(None));
    assert_eq!(
        calls,
        vec![
            (
                "thread/read",
                json!({"threadId":THREAD,"includeTurns":false})
            ),
            (
                "thread/turns/list",
                json!({"threadId":THREAD,"limit":2,"itemsView":"full"})
            ),
        ]
    );
}

#[test]
fn cumulative_usage_decodes_strictly_and_history_must_match_sealed_answer() {
    let event = json!({"method":"thread/tokenUsage/updated","params":{
        "threadId":THREAD, "turnId":TURN, "tokenUsage":{
            "total":{"inputTokens":19,"outputTokens":8,"cachedInputTokens":3,
                "reasoningOutputTokens":1,"totalTokens":27},
            "last":{"inputTokens":10,"outputTokens":4,"cachedInputTokens":1,
                "reasoningOutputTokens":0,"totalTokens":14},
        }
    }});
    let (thread, turn, totals) = decode_live_usage(&event).unwrap();
    assert_eq!((thread, turn, totals.total_tokens), (THREAD, TURN, 27));
    for (field, value) in [
        ("totalTokens", json!(28)),
        ("outputTokens", json!(-1)),
        ("cachedInputTokens", json!(20)),
        ("reasoningOutputTokens", json!(9)),
        ("inputTokens", json!("19")),
    ] {
        let mut invalid = event.clone();
        invalid["params"]["tokenUsage"]["total"][field] = value;
        assert!(decode_live_usage(&invalid).is_err());
    }
    let mut missing = event;
    missing["params"]["tokenUsage"]
        .as_object_mut()
        .unwrap()
        .remove("total");
    assert!(decode_live_usage(&missing).is_err());

    let mut receipt = receipt(Some(TURN));
    receipt.usage = Some(
        crate::store::local_runs::mission_proposals::SealedMissionProposalUsage {
            native_turn_id: TURN.into(),
            proposal_sha256: proposal_digest(OUTPUT),
            totals,
        },
    );
    let mut history = History {
        receipt: &receipt,
        metadata: meta(),
        turns: page(),
    };
    assert_eq!(history.qualified_usage(), Ok(Some(totals)));
    history.turns["data"][0]["items"][1]["text"] = json!("{\"different\":true}");
    assert_eq!(
        history.qualified_usage(),
        Err("CODEX_PROPOSAL_USAGE_READBACK_MISMATCH")
    );
}

#[test]
fn lookup_rejects_configuration_provider_and_thread_before_asking_for_turns() {
    let receipt = receipt(Some(TURN));
    for (instance, configuration) in [
        (
            "other-instance",
            receipt.binding.native_config_sha256.as_str(),
        ),
        ("owned-instance", "wrong-config"),
    ] {
        assert_eq!(
            read_history(&receipt, instance, configuration, |_, _| panic!(
                "unexpected lookup"
            ))
            .err()
            .as_deref(),
            Some("CODEX_PROPOSAL_IDENTITY_MISMATCH")
        );
    }
    for (thread, native_provider) in [("other-thread", "himind"), (THREAD, "other-provider")] {
        assert_eq!(
            read_history(&receipt, "owned-instance", &receipt.binding.native_config_sha256, |method, _| {
                assert_eq!(method, "thread/read");
                Ok(json!({"thread":{"id":thread,"cwd":WORKSPACE,"modelProvider":native_provider}}))
            }).err().as_deref(),
            Some("CODEX_PROPOSAL_IDENTITY_MISMATCH")
        );
    }
}

#[test]
fn owned_rpc_only_reads_and_refuses_an_interactive_server_request() {
    let receipt = receipt(None);
    let metadata = json!({"thread":{"id":THREAD,"cwd":WORKSPACE,"modelProvider":"himind"}});
    let fixture = r#"
const [thread, metadata, page, interactive] = process.argv.slice(1);
const readline = require('readline').createInterface({input: process.stdin});
const send = message => process.stdout.write(JSON.stringify(message)+'\n');
readline.on('line', line => {
  const m = JSON.parse(line);
  const reply = result => send({id:m.id,result});
  if (m.method === 'initialize') return reply({userAgent:'private-proposal-fixture'});
  if (m.method === 'initialized') return;
  if (m.params?.threadId !== thread) process.exit(2);
  if (m.method === 'thread/read' && m.params.includeTurns === false) {
    return reply(JSON.parse(metadata));
  }
  if (m.method === 'thread/turns/list' && m.params.limit === 2 && m.params.itemsView === 'full') {
    if (interactive === 'interactive') send({id:999,method:'item/commandExecution/requestApproval',params:{}});
    return reply(JSON.parse(page));
  }
  process.exit(3);
});
"#;
    let node = crate::runtime::process::resolve_executable("node").unwrap();
    for mode in ["quiet", "interactive"] {
        let mut command = std::process::Command::new(&node);
        command.args([
            "-e",
            fixture,
            THREAD,
            &metadata.to_string(),
            &page().to_string(),
            mode,
        ]);
        let result = read_owned_history(
            &receipt,
            "owned-instance",
            &receipt.binding.native_config_sha256,
            &mut command,
            std::time::Duration::from_secs(5),
        );
        if mode == "quiet" {
            assert_eq!(
                result.unwrap().observe(),
                Ok(Observation::Completed {
                    turn_id: TURN,
                    proposal: OUTPUT
                })
            );
        } else {
            assert_eq!(result.err().as_deref(), Some("CODEX_RPC_DISCONNECTED"));
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "manual lookup of one previously completed synthetic App Server turn; no provider call"]
fn installed_owned_rpc_reads_durable_synthetic_turn_without_ack() {
    use std::path::PathBuf;
    let fixture = PathBuf::from(std::env::var_os("HIMIND_CODEX_READBACK_FIXTURE").unwrap());
    let spec: Value =
        serde_json::from_slice(&std::fs::read(fixture.join("lookup.json")).unwrap()).unwrap();
    let field = |name: &str| spec[name].as_str().unwrap();
    let executable = PathBuf::from(field("executable"));
    assert_eq!(
        super::super::executable_sha256(executable.as_os_str()).unwrap(),
        field("native_sha256")
    );
    let mut receipt = receipt(None);
    receipt.binding.workspace_ref = field("workspace").into();
    receipt.binding.native_provider_id = "isolated_capture".into();
    receipt.binding.native_session_id = field("thread").into();
    receipt.binding.native_input_id = field("request_id").into();
    receipt.binding.input_sha256 = field("input_sha256").into();
    let mut command = std::process::Command::new(executable);
    command.env_clear().current_dir(&fixture);
    for key in [
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "SYSTEMDRIVE",
        "OS",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in [
        ("CODEX_HOME", "codex"),
        ("USERPROFILE", "user"),
        ("HOME", "user"),
        ("APPDATA", "roaming"),
        ("LOCALAPPDATA", "local"),
        ("TEMP", "temp"),
        ("TMP", "temp"),
    ] {
        command.env(key, fixture.join(value));
    }
    command
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .args(["app-server", "--strict-config", "--listen", "stdio://"]);
    crate::runtime::process::configure_hidden_process(&mut command);
    let history = read_owned_history(
        &receipt,
        "owned-instance",
        &receipt.binding.native_config_sha256,
        &mut command,
        std::time::Duration::from_secs(20),
    )
    .unwrap();
    let Observation::Completed { turn_id, proposal } = history.observe().unwrap() else {
        panic!("native history did not contain the original completed turn");
    };
    assert_eq!(turn_id, field("turn"));
    assert_eq!(
        serde_json::from_str::<Value>(proposal).unwrap(),
        serde_json::from_str::<Value>(OUTPUT).unwrap()
    );
}

#[test]
fn exact_history_recovers_completed_turn_with_or_without_ack() {
    let metadata = meta();
    let page = page();
    for accepted in [None, Some(TURN)] {
        assert_eq!(
            observe(&binding(&input_hash(), accepted), &metadata, &page),
            Ok(Observation::Completed {
                turn_id: TURN,
                proposal: OUTPUT
            })
        );
    }
}

#[test]
fn receipt_from_another_workspace_thread_turn_request_or_input_is_rejected() {
    let hash = input_hash();
    let meta = meta();
    let page = page();
    let no_ack = binding(&hash, None);
    let mut other_workspace = meta.clone();
    other_workspace["thread"]["cwd"] = json!("C:/HiMind fixtures/another candidate");
    let mut other_thread = meta.clone();
    other_thread["thread"]["id"] = json!("other-thread");
    for metadata in [other_workspace, other_thread] {
        assert_eq!(
            observe(&no_ack, &metadata, &page),
            Err("CODEX_PROPOSAL_IDENTITY_MISMATCH")
        );
    }
    assert_eq!(
        observe(&binding(&hash, Some("other-turn")), &meta, &page),
        Err("CODEX_PROPOSAL_IDENTITY_MISMATCH")
    );
    for (key, value) in [
        ("clientId", json!("fixture-localrun:implement:2")),
        (
            "content",
            json!([{"type":"text","text":"Return one JSON object."}]),
        ),
    ] {
        let mut mismatched = page.clone();
        mismatched["data"][0]["items"][0][key] = value;
        assert_eq!(
            observe(&no_ack, &meta, &mismatched),
            Err("CODEX_PROPOSAL_IDENTITY_MISMATCH")
        );
    }
}

#[test]
fn partial_and_empty_history_never_claim_success() {
    let hash = input_hash();
    let binding = binding(&hash, None);
    let meta = meta();
    let mut partial = page();
    partial["nextCursor"] = json!("opaque-page-cursor");
    assert_eq!(
        observe(&binding, &meta, &partial),
        Err("CODEX_PROPOSAL_HISTORY_INCOMPLETE")
    );
    partial["nextCursor"] = Value::Null;
    partial["data"][0]["itemsView"] = json!("summary");
    assert_eq!(
        observe(&binding, &meta, &partial),
        Err("CODEX_PROPOSAL_HISTORY_INCOMPLETE")
    );
    partial["data"] = json!([]);
    assert_eq!(
        observe(&binding, &meta, &partial),
        Ok(Observation::NoEvidence)
    );
    let mut multiple = page();
    let another = multiple["data"][0].clone();
    multiple["data"].as_array_mut().unwrap().push(another);
    assert_eq!(
        observe(&binding, &meta, &multiple),
        Err("CODEX_PROPOSAL_IDENTITY_MISMATCH")
    );
}

#[test]
fn tools_unknown_events_duplicate_user_and_duplicate_final_reject_the_receipt() {
    let hash = input_hash();
    let binding = binding(&hash, None);
    let meta = meta();
    for kind in [
        "fileChange",
        "commandExecution",
        "mcpToolCall",
        "dynamicToolCall",
        "unexpected",
    ] {
        let mut contaminated = page();
        contaminated["data"][0]["items"]
            .as_array_mut()
            .unwrap()
            .insert(1, json!({"id":"unwanted","type":kind}));
        assert_eq!(
            observe(&binding, &meta, &contaminated),
            Err("CODEX_PROPOSAL_UNEXPECTED_ITEMS")
        );
    }
    for index in [0, 1] {
        let mut duplicated = page();
        let items = duplicated["data"][0]["items"].as_array_mut().unwrap();
        let mut copy = items[index].clone();
        copy["id"] = json!("duplicate-logical-item");
        items.push(copy);
        assert_eq!(
            observe(&binding, &meta, &duplicated),
            Err("CODEX_PROPOSAL_UNEXPECTED_ITEMS")
        );
    }
}

#[test]
fn failed_interrupted_and_active_turns_expose_identity_without_proposal_bytes() {
    let hash = input_hash();
    let binding = binding(&hash, Some(TURN));
    let meta = meta();
    for (status, expected) in [
        ("failed", Observation::Failed { turn_id: TURN }),
        ("interrupted", Observation::Interrupted { turn_id: TURN }),
        ("inProgress", Observation::InProgress { turn_id: TURN }),
    ] {
        let mut result = page();
        result["data"][0]["status"] = json!(status);
        assert_eq!(observe(&binding, &meta, &result), Ok(expected));
    }
}

#[test]
fn completed_turn_requires_a_bounded_final_object_and_no_error() {
    let hash = input_hash();
    let binding = binding(&hash, Some(TURN));
    let meta = meta();
    for invalid in [
        String::new(),
        "[]".into(),
        "not JSON".into(),
        format!(r#"{{"a":"{}"}}"#, "a".repeat(MAX_PROPOSAL_BYTES)),
    ] {
        let mut result = page();
        result["data"][0]["items"][1]["text"] = json!(invalid);
        assert_eq!(
            observe(&binding, &meta, &result),
            Err("CODEX_PROPOSAL_INVALID_OUTPUT")
        );
    }
    let mut result = page();
    result["data"][0]["items"][1]["phase"] = json!("commentary");
    assert_eq!(
        observe(&binding, &meta, &result),
        Err("CODEX_PROPOSAL_INVALID_OUTPUT")
    );
    result["data"][0]["items"][1]["phase"] = json!("final_answer");
    result["data"][0]["error"] = json!({"message":"contradictory native result"});
    assert_eq!(
        observe(&binding, &meta, &result),
        Err("CODEX_PROPOSAL_INVALID_OUTPUT")
    );
}
