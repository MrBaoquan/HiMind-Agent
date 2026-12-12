use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Serialize)]
pub(crate) struct Command {
    name: String,
    description: String,
    argument_hint: Option<String>,
    revision: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn invocation(content: &str) -> Option<(&str, &str)> {
    let line = content.trim().strip_prefix('/')?;
    let boundary = line.find(char::is_whitespace).unwrap_or(line.len());
    let (name, arguments) = line.split_at(boundary);
    (valid_name(name) && !line.chars().any(char::is_control)).then_some((name, arguments.trim()))
}

pub(crate) fn valid_revision(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn update(row: &Value, managed: &str, native: &str) -> Option<Vec<Command>> {
    let update = &row["params"]["update"];
    if row["method"] != "session/update"
        || row.get("id").is_some()
        || row["params"]["sessionId"] != native
        || update["sessionUpdate"] != "available_commands_update"
    {
        return None;
    }
    let mut commands = Vec::new();
    // An empty or malformed replacement withdraws the preceding directory.
    let Some(entries) = update["availableCommands"]
        .as_array()
        .filter(|rows| rows.len() <= 1024)
    else {
        return Some(commands);
    };
    let mut names = HashMap::new();
    for name in entries.iter().filter_map(|entry| entry["name"].as_str()) {
        *names.entry(name.to_ascii_lowercase()).or_insert(0usize) += 1;
    }
    for entry in entries {
        let (Some(name), Some(description)) =
            (entry["name"].as_str(), entry["description"].as_str())
        else {
            continue;
        };
        if !valid_name(name)
            || description.len() > 1536
            || names[&name.to_ascii_lowercase()] != 1
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "clear" | "side" | "fork" | "new" | "resume" | "revert" | "undo" | "redo"
            )
        {
            continue;
        }
        let argument_hint = match &entry["input"] {
            Value::Null => None,
            input => match input["hint"].as_str().filter(|hint| hint.len() <= 256) {
                Some(hint) => Some(hint.to_owned()),
                None => continue,
            },
        };
        let identity =
            serde_json::to_vec(&(managed, native, name, description, &argument_hint)).ok()?;
        commands.push(Command {
            name: name.into(),
            description: description.into(),
            argument_hint,
            revision: format!("{:x}", Sha256::digest(identity)),
        });
    }
    Some(commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_catalog_keeps_large_directories_with_unambiguous_names() {
        let mut rows: Vec<_> = (0..305)
            .map(|i| json!({"name":format!("command-{i}"),"description":"example"}))
            .collect();
        rows.push(json!({"name":"COMMAND-42","description":"same native name"}));
        rows.push(json!({"name":"unsafe/name","description":"invalid"}));
        rows.push(json!({"name":"clear","description":"session lifecycle"}));
        let frame = json!({"method":"session/update","params":{"sessionId":"a","update":{
            "sessionUpdate":"available_commands_update","availableCommands":rows}}});
        let catalog = update(&frame, "managed:a", "a").unwrap();
        assert_eq!(catalog.len(), 304);
        assert_eq!(catalog.last().unwrap().name, "command-304");
        assert!(catalog
            .iter()
            .all(|command| !command.name.eq_ignore_ascii_case("command-42")));
        assert!(update(&frame, "managed:a", "b").is_none());
        let other = update(&frame, "managed:b", "a").unwrap();
        assert_eq!(
            authorize(&other, "/command-0", &catalog[0].revision),
            Err("SESSION_COMMAND_STALE".into())
        );
    }
}

pub(super) fn authorize(commands: &[Command], content: &str, revision: &str) -> Result<(), String> {
    let (name, arguments) = invocation(content).ok_or("SESSION_COMMAND_INVALID")?;
    let command = commands
        .iter()
        .find(|command| command.name == name && command.revision == revision)
        .ok_or("SESSION_COMMAND_STALE")?;
    if !arguments.is_empty() && command.argument_hint.is_none() {
        return Err("SESSION_COMMAND_INVALID".into());
    }
    Ok(())
}

pub(super) fn message_prompt(content: &str) -> String {
    // ACP has no distinct wire method for slash commands. Protect ordinary
    // sends (including plugin messages) from implicit slash interpretation.
    let text = content.trim_start();
    if text
        .split_whitespace()
        .next()
        .is_some_and(|token| token.strip_prefix('/').is_some_and(valid_name))
    {
        format!("User message:\n{content}")
    } else {
        content.into()
    }
}
