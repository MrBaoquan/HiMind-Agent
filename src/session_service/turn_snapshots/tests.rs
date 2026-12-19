use super::*;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("turn-{:x}", rand::random::<u64>()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn begin(&self, session: &str, turn: &str) {
        let ticket = begin(session, session, self.0.to_str(), None)
            .unwrap()
            .unwrap();
        bind(ticket, Some(turn));
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn captures_dirty_baseline_and_freezes_each_terminal_state() {
    let w = Workspace::new();
    let file = w.0.join("dirty.txt");
    fs::write(&file, "prior").unwrap();
    w.begin("dirty-session", "z");
    fs::write(&file, "edited").unwrap();
    fs::write(w.0.join("new.txt"), "").unwrap();
    terminal("dirty-session", Some("z"), "turn.completed");
    w.begin("dirty-session", "a");
    fs::remove_file(&file).unwrap();
    terminal("dirty-session", Some("z"), "turn.completed");
    terminal("dirty-session", Some("a"), "turn.canceled");
    fs::write(&file, "later").unwrap();
    let result = read("dirty-session", &w.0);
    assert_eq!(
        result["turns"][0]["files"],
        json!([
            {"path":"dirty.txt","before":"prior","after":"edited"},
            {"path":"new.txt","before":null,"after":""}
        ])
    );
    assert_eq!(
        result["turns"][1]["files"],
        json!([{"path":"dirty.txt","before":"edited","after":null}])
    );
    assert_eq!(read("other", &w.0), json!({"turns":[]}));
    assert_eq!(
        read("dirty-session", &Workspace::new().0),
        json!({"turns":[]})
    );
}

#[test]
fn skips_unsafe_or_unknown_sides_without_fabricating_deletions() {
    let w = Workspace::new();
    fs::write(w.0.join("note.txt"), "valid").unwrap();
    w.begin("partial-session", "p");
    fs::write(w.0.join("note.txt"), [0, 1]).unwrap();
    fs::write(w.0.join(".env"), "hidden").unwrap();
    fs::write(w.0.join("large.txt"), vec![b'a'; 300_000]).unwrap();
    terminal("partial-session", Some("p"), "turn.failed");
    let result = read("partial-session", &w.0);
    assert_eq!(result["turns"][0]["partial"], true);
    assert_eq!(result["turns"][0]["files"], json!([]));
}

#[test]
fn overlapping_sessions_are_not_attributed_to_either_writer() {
    let w = Workspace::new();
    w.begin("left", "same");
    w.begin("right", "same");
    fs::write(w.0.join("change.txt"), "ambiguous").unwrap();
    for session in ["left", "right"] {
        terminal(session, Some("same"), "turn.completed");
        let result = read(session, &w.0);
        assert_eq!(result["turns"][0]["concurrent"], true);
        assert_eq!(result["turns"][0]["files"], json!([]));
    }
}

#[test]
fn recovery_excludes_dispatch_and_uses_verified_turn_access() {
    let w = Workspace::new();
    for (turn, access, allowed) in [
        ("r", Some("read_only"), false),
        ("w", Some("workspace_write"), true),
        ("f", Some("full_access"), true),
        ("u", None, false),
    ] {
        let ticket = begin("guard", "guard", w.0.to_str(), access)
            .unwrap()
            .unwrap();
        assert!(with_recovery("guard", &w.0, |_| Ok(())).is_err());
        bind(ticket, Some(turn));
        fs::write(w.0.join("a.txt"), turn).unwrap();
        terminal("guard", Some(turn), "turn.completed");
        with_recovery("guard", &w.0, |data| {
            assert_eq!(
                data["turns"].as_array().unwrap().last().unwrap()["restoreEligible"],
                allowed
            );
            assert!(begin("other", "other", w.0.to_str(), None).is_err());
            assert!(with_recovery("guard", &w.0, |_| Ok(())).is_err());
            Ok(())
        })
        .unwrap();
    }
}
