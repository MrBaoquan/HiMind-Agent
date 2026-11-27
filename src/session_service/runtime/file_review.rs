//! Bounded, host-observed file evidence. Never infers results from model prose
//! or unrelated working-tree changes.
use serde_json::{json, Value};

const MAX_DIFF_BYTES: usize = 8 * 1024;

pub(super) fn verified_change(
    path: &str,
    before: &str,
    after: &str,
    before_sha256: &str,
    after_sha256: &str,
) -> Value {
    let old: Vec<_> = before.split_inclusive('\n').collect();
    let new: Vec<_> = after.split_inclusive('\n').collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let removed = old.len() - prefix - suffix;
    let added = new.len() - prefix - suffix;
    let mut diff = String::new();
    if before != after {
        let start = prefix.saturating_sub(3);
        let context_end = suffix.min(3);
        let old_end = old.len() - suffix + context_end;
        let new_end = new.len() - suffix + context_end;
        // One exact replacement hunk, with bounded context. Counts describe
        // this hunk, not a claim that it is the minimal edit script.
        diff.push_str(&format!(
            "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@\n",
            if old_end == start { start } else { start + 1 },
            old_end - start,
            if new_end == start { start } else { start + 1 },
            new_end - start
        ));
        for line in &old[start..prefix] {
            push_line(&mut diff, ' ', line);
        }
        for line in &old[prefix..old.len() - suffix] {
            push_line(&mut diff, '-', line);
        }
        for line in &new[prefix..new.len() - suffix] {
            push_line(&mut diff, '+', line);
        }
        for line in &old[old.len() - suffix..old_end] {
            push_line(&mut diff, ' ', line);
        }
    }
    let truncated = diff.len() > MAX_DIFF_BYTES;
    if truncated {
        let mut end = MAX_DIFF_BYTES;
        while !diff.is_char_boundary(end) {
            end -= 1;
        }
        // This is a labelled preview, never advertised as an applicable patch.
        diff.truncate(end);
    }
    json!({
        "version":1, "kind":"file_change", "origin":"host_file_tool", "path":path,
        "before_sha256":before_sha256, "after_sha256":after_sha256,
        "unified_diff":diff, "truncated":truncated,
        "removed_lines":removed, "added_lines":added,
        "check":{"kind":"file_readback", "outcome":"succeeded", "sha256":after_sha256}
    })
}

fn push_line(diff: &mut String, marker: char, line: &str) {
    diff.push(marker);
    diff.push_str(line);
    if !line.ends_with('\n') {
        diff.push_str("\n\\ No newline at end of file\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_contains_real_replacement_and_exact_line_endings() {
        let review = verified_change(
            "src/合成.py",
            "a\r\nold\n尾",
            "a\r\nnew\n尾",
            "before",
            "after",
        );
        assert_eq!(review["unified_diff"], "--- a/src/合成.py\n+++ b/src/合成.py\n@@ -1,3 +1,3 @@\n a\r\n-old\n+new\n 尾\n\\ No newline at end of file\n");
        assert_eq!(review["removed_lines"], 1);
        assert_eq!(review["added_lines"], 1);
        assert_eq!(review["check"]["sha256"], review["after_sha256"]);
        assert_eq!(review["truncated"], false);
    }

    #[test]
    fn empty_and_unchanged_files_are_not_invented_changes() {
        let empty = verified_change("a.py", "", "x\n", "before", "after");
        assert!(empty["unified_diff"]
            .as_str()
            .unwrap()
            .contains("@@ -0,0 +1,1 @@\n+x\n"));
        let removed = verified_change("a.py", "x", "", "before", "after");
        assert!(removed["unified_diff"]
            .as_str()
            .unwrap()
            .contains("@@ -1,1 +0,0 @@\n-x\n"));
        let unchanged = verified_change("a.py", "x\n", "x\n", "same", "same");
        assert_eq!(unchanged["unified_diff"], "");
        assert_eq!(unchanged["removed_lines"], 0);
        assert_eq!(unchanged["added_lines"], 0);
    }

    #[test]
    fn large_unicode_diff_is_explicitly_bounded_without_invalid_utf8() {
        let review = verified_change(
            "large.py",
            &"原".repeat(5000),
            &"新".repeat(5000),
            "before",
            "after",
        );
        assert_eq!(review["truncated"], true);
        assert!(review["unified_diff"].as_str().unwrap().len() <= MAX_DIFF_BYTES);
        assert!(review.to_string().len() < 12 * 1024);
        assert_eq!(review["check"]["outcome"], "succeeded");
    }
}
