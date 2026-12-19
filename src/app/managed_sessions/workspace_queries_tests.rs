use super::*;
use std::{fs, path::PathBuf};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("himind-query-{:016x}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn git(&self, args: &[&str]) {
        let mut cmd = browser::git(&self.0, &[]).unwrap();
        cmd.args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args);
        assert!(
            browser::git_output(cmd, 8192).unwrap().status.success(),
            "{args:?}"
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn search_literal_text_with_unicode_offsets_and_limits() {
    let temp = Fixture::new();
    let root = temp.0.to_str().unwrap();
    fs::create_dir(temp.0.join("src")).unwrap();
    fs::write(temp.0.join("src/test.txt"), "first\r\n中A.*\n").unwrap();
    fs::write(temp.0.join("binary"), b"A.*\0").unwrap();
    fs::write(temp.0.join(".hidden"), "A.*").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(temp.0.join("src"), temp.0.join("link")).unwrap();
    let result = search_text(root, "A.*").unwrap();
    assert_eq!(
        result["matches"],
        json!([{"path":"src/test.txt","line":2,"column":2,"preview":"中A.*"}])
    );
    fs::write(temp.0.join("many"), "x\n".repeat(MAX_MATCHES + 1)).unwrap();
    let limited = search_text(root, "x").unwrap();
    assert_eq!(limited["matches"].as_array().unwrap().len(), MAX_MATCHES);
    assert_eq!(limited["truncated"], true);
    for bad in [" ", "x\ny", &"x".repeat(241)] {
        assert!(search_text(root, bad).is_err());
    }
}

#[test]
fn reject_revision_expressions_and_outside_paths() {
    for base in [
        "--help", "a..b", "HEAD~1", "main:foo", "a@{1}", "/main", "x/.git",
    ] {
        assert!(!valid_base(base));
    }
    for path in ["../outside", ".git/config", "/root", "a\\b"] {
        assert!(branch_diff("", &json!({"base":"main","path":path}).to_string()).is_err());
    }
}

#[test]
fn committed_diff_stays_in_nested_workspace() {
    let temp = Fixture::new();
    temp.git(&["init", "-b", "feature"]);
    temp.git(&["commit", "--allow-empty", "-m", "initial"]);
    temp.git(&["branch", "baseline"]);
    let sub = temp.0.join("nested");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("item.txt"), "committed\n").unwrap();
    fs::write(temp.0.join("outside"), "outside\n").unwrap();
    temp.git(&["add", "."]);
    temp.git(&["commit", "-m", "feature"]);
    fs::write(sub.join("item.txt"), "uncommitted\n").unwrap();
    let root = sub.to_str().unwrap();
    let result = branch_diff(root, r#"{"base":"baseline","path":"item.txt"}"#).unwrap();
    assert_eq!(result["files"], json!([{"path":"item.txt","status":"A"}]));
    let patch = result["patch"].as_str().unwrap();
    assert!(patch.contains("+committed"));
    assert!(!patch.contains("outside") && !patch.contains("uncommitted"));
    assert!(branch_diff(root, r#"{"base":"missing"}"#).is_err());
}
