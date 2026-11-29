//! Reversible Responses namespace adaptation. Tool arguments and call IDs stay opaque.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
pub(crate) struct NamespaceTools {
    names: BTreeMap<String, (String, String)>,
}

impl NamespaceTools {
    pub(crate) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub(crate) fn flatten(request: &mut Value) -> Result<Self, String> {
        let mut mapping = Self::default();
        let Some(tools) = request.get("tools").and_then(Value::as_array) else {
            return Ok(mapping);
        };
        let mut taken = tools
            .iter()
            .filter(|tool| tool["type"] != "namespace")
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect::<HashSet<_>>();
        let mut flattened = Vec::new();
        for tool in tools {
            if tool["type"] != "namespace" {
                flattened.push(tool.clone());
                continue;
            }
            let namespace = tool["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or("工具命名空间缺少名称")?;
            let children = tool["tools"].as_array().ok_or("工具命名空间缺少工具定义")?;
            for child in children {
                if !matches!(child["type"].as_str(), Some("function" | "custom")) {
                    return Err("工具命名空间包含无法转换的工具类型".into());
                }
                let name = child["name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .ok_or("命名空间工具缺少名称")?;
                let flat = format!("{namespace}__{name}");
                if flat.len() > 64
                    || !flat
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err("工具名称超出当前上游可转换的格式，请使用支持命名空间的服务".into());
                }
                if !taken.insert(flat.clone()) {
                    return Err("工具名称转换发生冲突，请使用支持命名空间的服务".into());
                }
                mapping
                    .names
                    .insert(flat.clone(), (namespace.to_string(), name.to_string()));
                let mut translated = child.clone();
                translated["name"] = json!(flat);
                flattened.push(translated);
            }
        }
        if flattened.len() != tools.len() || !mapping.is_empty() {
            request["tools"] = Value::Array(flattened);
        }
        if let Some(input) = request.get_mut("input").and_then(Value::as_array_mut) {
            for item in input {
                if matches!(
                    item["type"].as_str(),
                    Some("function_call" | "custom_tool_call")
                ) {
                    mapping.flatten_call(item)?;
                }
            }
        }
        if let Some(choice) = request.get_mut("tool_choice") {
            mapping.flatten_call(choice)?;
            if let Some(allowed) = choice.get_mut("tools").and_then(Value::as_array_mut) {
                for tool in allowed {
                    mapping.flatten_call(tool)?;
                }
            }
        }
        Ok(mapping)
    }

    fn flatten_call(&self, call: &mut Value) -> Result<(), String> {
        let Some(namespace) = call.get("namespace").and_then(Value::as_str) else {
            return Ok(());
        };
        let name = call["name"].as_str().unwrap_or_default();
        let flat = self
            .names
            .iter()
            .find(|(_, (ns, original))| ns == namespace && original == name)
            .map(|(flat, _)| flat.clone())
            .ok_or("工具历史或选择引用了未声明的命名空间工具")?;
        call["name"] = json!(flat);
        call.as_object_mut()
            .expect("named call object")
            .remove("namespace");
        Ok(())
    }

    fn restore_call(&self, call: &mut Value) {
        let Some((namespace, name)) = call
            .get("name")
            .and_then(Value::as_str)
            .and_then(|flat| self.names.get(flat))
        else {
            return;
        };
        call["name"] = json!(name);
        call["namespace"] = json!(namespace);
    }

    pub(crate) fn restore_response(&self, response: &mut Value) {
        if let Some(output) = response.get_mut("output").and_then(Value::as_array_mut) {
            for item in output {
                if matches!(
                    item["type"].as_str(),
                    Some("function_call" | "custom_tool_call")
                ) {
                    self.restore_call(item);
                }
            }
        }
    }

    pub(crate) fn restore_json(&self, raw: &[u8]) -> Vec<u8> {
        if self.names.is_empty() {
            return raw.to_vec();
        }
        let Ok(mut response) = serde_json::from_slice(raw) else {
            return raw.to_vec();
        };
        self.restore_response(&mut response);
        serde_json::to_vec(&response).unwrap_or_else(|_| raw.to_vec())
    }

    pub(crate) fn restore_events(&self, events: &str) -> String {
        if self.names.is_empty() {
            return events.to_string();
        }
        events
            .split_inclusive('\n')
            .map(|line| {
                let Some(data) = line.strip_prefix("data:") else {
                    return line.to_string();
                };
                let Ok(mut event) = serde_json::from_str::<Value>(data.trim()) else {
                    return line.to_string();
                };
                if let Some(item) = event.get_mut("item") {
                    if matches!(
                        item["type"].as_str(),
                        Some("function_call" | "custom_tool_call")
                    ) {
                        self.restore_call(item);
                    }
                }
                if let Some(response) = event.get_mut("response") {
                    self.restore_response(response);
                }
                if event["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("response.function_call_arguments."))
                {
                    self.restore_call(&mut event);
                }
                format!(
                    "data: {event}{}",
                    if line.ends_with('\n') { "\n" } else { "" }
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_definition_history_choice_and_reply_round_trip() {
        let mut request = json!({"tools":[{"type":"namespace","name":"files","tools":[
            {"type":"function","name":"read","parameters":{"type":"object"},"strict":true}
        ]}],"input":[{"type":"function_call","namespace":"files","name":"read","call_id":"original","arguments":"{\"name\":\"files__read\"}"},
            {"type":"function_call_output","call_id":"original","output":"file bytes"}],
            "tool_choice":{"type":"allowed_tools","tools":[{"type":"function","namespace":"files","name":"read"}]}});
        let mapping = NamespaceTools::flatten(&mut request).unwrap();
        assert_eq!(request["tools"][0]["name"], "files__read");
        assert_eq!(request["tools"][0]["strict"], true);
        assert_eq!(request["input"][0]["name"], "files__read");
        assert_eq!(request["input"][1]["call_id"], "original");
        assert_eq!(request["tool_choice"]["tools"][0]["name"], "files__read");
        let mut response = json!({"output":[{"type":"function_call","name":"files__read","call_id":"next","arguments":"{\"name\":\"files__read\"}"}]});
        mapping.restore_response(&mut response);
        assert_eq!(response["output"][0]["namespace"], "files");
        assert_eq!(response["output"][0]["name"], "read");
        assert_eq!(
            response["output"][0]["arguments"],
            request["input"][0]["arguments"]
        );
        assert_eq!(response["output"][0]["call_id"], "next");
    }

    #[test]
    fn streaming_tool_items_and_terminal_response_keep_namespace() {
        let mut request = json!({"tools":[{"type":"namespace","name":"files","tools":[{"type":"function","name":"read"}]}]});
        let mapping = NamespaceTools::flatten(&mut request).unwrap();
        let item = json!({"type":"function_call","name":"files__read","call_id":"same"});
        let events = format!(
            "event: response.output_item.added\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"type":"response.output_item.added","item":item}),
            json!({"type":"response.completed","response":{"output":[item]}})
        );
        let restored = mapping.restore_events(&events);
        assert_eq!(restored.matches("\"namespace\":\"files\"").count(), 2);
        assert_eq!(restored.matches("\"call_id\":\"same\"").count(), 2);
        assert!(restored.ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn ambiguous_names_and_unbound_history_are_rejected() {
        let namespace =
            json!({"type":"namespace","name":"files","tools":[{"type":"function","name":"read"}]});
        assert!(NamespaceTools::flatten(
            &mut json!({"tools":[namespace,{"type":"function","name":"files__read"}]})
        )
        .is_err());
        assert!(NamespaceTools::flatten(&mut json!({"tools":[namespace],"input":[{"type":"function_call","namespace":"other","name":"read"}]})).is_err());
    }
}
