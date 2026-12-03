//! Native CLI observations, bound to the init catalog and tool_use_id.
//! Assistant claims are never converted into tool or command receipts.
use super::{claude_access::Access, events::native_item_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Tools {
    names: Vec<String>,
    calls: HashMap<String, Call>,
}

struct Call {
    name: String,
    input: Value,
    completed: Option<Value>,
}

pub(super) struct Event {
    pub kind: &'static str,
    pub id: String,
    pub payload: Value,
}

impl Tools {
    pub(super) fn initialize(&mut self, row: &Value, access: Access) -> Result<(), String> {
        if !self.names.is_empty() || row["permissionMode"] != access.permission_mode() {
            return Err("CLAUDE_SCOPE_MISMATCH".into());
        }
        let values = row["tools"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 512)
            .ok_or("CLAUDE_SCOPE_MISMATCH")?;
        let mut names = Vec::new();
        for value in values {
            let name = value
                .as_str()
                .and_then(native_item_id)
                .ok_or("CLAUDE_SCOPE_MISMATCH")?;
            if names.iter().any(|prior| prior == name) {
                return Err("CLAUDE_SCOPE_MISMATCH".into());
            }
            names.push(name.to_string());
        }
        let valid = match access {
            Access::ReadOnly => {
                names.len() == 3
                    && ["Read", "Glob", "Grep"]
                        .iter()
                        .all(|n| names.iter().any(|v| v == n))
                    && row["mcp_servers"].as_array().is_some_and(Vec::is_empty)
            }
            Access::Full | Access::Approval => ["Read", "Write", "Edit", "Bash"]
                .iter()
                .all(|n| names.iter().any(|v| v == n)),
            Access::Legacy => false,
        };
        if !valid {
            return Err("CLAUDE_SCOPE_MISMATCH".into());
        }
        self.names = names;
        Ok(())
    }

    pub(super) fn names(&self) -> Vec<&str> {
        self.names.iter().map(String::as_str).collect()
    }

    pub(super) fn project(&mut self, row: &Value) -> Result<Vec<Event>, String> {
        if !row["parent_tool_use_id"].is_null() {
            return Ok(Vec::new());
        }
        let Some(blocks) = row["message"]["content"].as_array() else {
            return Ok(Vec::new());
        };
        let mut events = Vec::new();
        for block in blocks {
            if row["type"] == "assistant" && block["type"] == "tool_use" {
                let name = block["name"]
                    .as_str()
                    .filter(|n| self.names.iter().any(|v| v == n))
                    .ok_or("CLAUDE_SCOPE_MISMATCH")?;
                let id = block["id"]
                    .as_str()
                    .and_then(native_item_id)
                    .ok_or("CLAUDE_FRAME_INVALID")?;
                if !block["input"].is_object() {
                    return Err("CLAUDE_FRAME_INVALID".into());
                }
                if let Some(prior) = self.calls.get(id) {
                    if prior.name != name || prior.input != block["input"] {
                        return Err("CLAUDE_TOOL_ID_CONFLICT".into());
                    }
                    continue;
                }
                if self.calls.len() >= 4096 {
                    return Err("CLAUDE_FRAME_INVALID".into());
                }
                self.calls.insert(
                    id.to_string(),
                    Call {
                        name: name.into(),
                        input: block["input"].clone(),
                        completed: None,
                    },
                );
                events.push(Event {
                    kind: "tool.started",
                    id: id.into(),
                    payload: json!({"activity_id":id,"label":name,"native_tool_name":name}),
                });
            } else if row["type"] == "user" && block["type"] == "tool_result" {
                let Some(id) = block["tool_use_id"].as_str().and_then(native_item_id) else {
                    return Err("CLAUDE_FRAME_INVALID".into());
                };
                // A transcript replay or orphan result is not a current-turn receipt.
                let Some(call) = self.calls.get_mut(id) else {
                    continue;
                };
                let digest = json!(format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(block).map_err(|_| "CLAUDE_FRAME_INVALID")?)
                ));
                if let Some(prior) = &call.completed {
                    if prior != &digest {
                        return Err("CLAUDE_TOOL_ID_CONFLICT".into());
                    }
                    continue;
                }
                let failed = match block.get("is_error") {
                    None => false,
                    Some(value) => value.as_bool().ok_or("CLAUDE_FRAME_INVALID")?,
                };
                let outcome = if failed { "failed" } else { "succeeded" };
                let mut payload = json!({"activity_id":id,"label":call.name,"outcome":outcome,"native_tool_error":failed});
                if call.name == "Bash" {
                    if let Some(command) = call.input["command"].as_str() {
                        if let Some(review) = super::native_review::claude_command(
                            command,
                            &block["content"],
                            outcome,
                        ) {
                            payload["review"] = review;
                        }
                    }
                }
                // Store only a digest for replay equality; raw output is not retained here.
                call.completed = Some(digest);
                events.push(Event {
                    kind: "tool.completed",
                    id: id.into(),
                    payload,
                });
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(access: Access) -> Tools {
        let mut tools = Tools::default();
        tools.initialize(&json!({"permissionMode":access.permission_mode(),"tools":if access == Access::Full {json!(["Read","Glob","Grep","Write","Edit","Bash","mcp__configured__tool"])} else {json!(["Read","Glob","Grep"])},"mcp_servers":[]}), access).unwrap();
        tools
    }

    #[test]
    fn read_only_requires_exact_tools_and_cannot_inherit_write_or_mcp() {
        for extra in ["Bash", "Write", "mcp__configured__tool"] {
            let mut tools = Tools::default();
            assert!(tools.initialize(&json!({"permissionMode":"dontAsk","tools":["Read","Glob","Grep",extra],"mcp_servers":[]}), Access::ReadOnly).is_err());
        }
        assert!(Tools::default().initialize(&json!({"permissionMode":"default","tools":["Read","Glob","Grep"],"mcp_servers":[]}), Access::ReadOnly).is_err());
        let mut read = tools(Access::ReadOnly);
        assert!(read.project(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Write","input":{}}]}})).is_err());
    }

    #[test]
    fn tool_receipts_correlate_by_native_id_without_inventing_command_exit_codes() {
        let mut tools = tools(Access::Full);
        let start = json!({"type":"assistant","message":{"content":[{"type":"text","text":"tests passed"},{"type":"tool_use","id":"tool-1","name":"Bash","input":{"command":"node --test"}}]}});
        let events = tools.project(&start).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "tool.started");
        assert!(tools.project(&start).unwrap().is_empty());
        let end = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool-1","content":"observed output","is_error":true}]}});
        let events = tools.project(&end).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["outcome"], "failed");
        assert!(events[0].payload["review"]["exit_code"].is_null());
        assert_eq!(events[0].payload["review"]["origin"], "claude");
        assert!(tools.project(&end).unwrap().is_empty());
        assert!(tools.project(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"exit code 0"}]}})).unwrap().is_empty());
    }

    #[test]
    fn foreign_or_nested_receipts_and_changed_tool_ids_are_not_current_facts() {
        let mut tools = tools(Access::Full);
        let orphan = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"unknown","content":"success"}]}});
        assert!(tools.project(&orphan).unwrap().is_empty());
        let mut call = json!({"type":"assistant","parent_tool_use_id":"parent","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Read","input":{}}]}});
        assert!(tools.project(&call).unwrap().is_empty());
        call["parent_tool_use_id"] = Value::Null;
        assert_eq!(tools.project(&call).unwrap().len(), 1);
        call["message"]["content"][0]["name"] = json!("Write");
        assert_eq!(
            tools.project(&call).err().as_deref(),
            Some("CLAUDE_TOOL_ID_CONFLICT")
        );
    }
}
