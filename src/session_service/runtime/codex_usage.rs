use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub reasoning: Option<u64>,
}

pub(super) fn supported_version(version: Option<&str>) -> bool {
    // This opt-in is internal to Codex. Enable it on the release whose
    // raw usage and server-side raw item filtering have both been verified.
    version == Some("codex-cli 0.150.1")
}

pub(super) fn response(params: &Value) -> Option<(String, Tokens)> {
    let id = super::events::native_item_id(params["responseId"].as_str()?)?;
    let usage = &params["usage"];
    let counter = |key| {
        usage[key]
            .as_u64()
            .filter(|value| *value <= u64::from(u32::MAX))
    };
    let input = counter("inputTokens")?;
    let output = counter("outputTokens")?;
    if input + output != counter("totalTokens")? {
        return None;
    }
    let tokens = Tokens {
        input,
        output,
        cache_read: counter("cachedInputTokens").filter(|value| *value <= input),
        cache_write: counter("cacheWriteInputTokens").filter(|value| *value <= input),
        reasoning: counter("reasoningOutputTokens").filter(|value| *value <= output),
    };
    Some((response_key(id), tokens))
}

pub(crate) fn response_key(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_response_usage_requires_identity_and_balanced_tokens() {
        let mut frame = json!({"responseId":"private-response-1","usage":{"inputTokens":13,
            "outputTokens":7,"totalTokens":20,"cachedInputTokens":3,"reasoningOutputTokens":0},
            "usageMetadata":{"metadata":{"raw":"not retained"}}});
        let (id, usage) = response(&frame).unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(usage.input, 13);
        assert_eq!(usage.cache_read, Some(3));
        assert_eq!(usage.cache_write, None);
        assert_eq!(usage.reasoning, Some(0));
        frame["usage"]["totalTokens"] = json!(19);
        assert!(response(&frame).is_none());
        assert!(!supported_version(Some("codex-cli 0.150.2")));
    }
}
