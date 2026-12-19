use super::*;
use serde_json::json;

#[test]
fn requires_explicit_current_write_access() {
    for denied in [
        None,
        Some("read_only"),
        Some("approval_required"),
        Some("workspace_tools"),
        Some("unknown"),
    ] {
        assert!(!writes_allowed(denied));
    }
    assert!(writes_allowed(Some("workspace_write")));
    assert!(writes_allowed(Some("full_access")));
}

fn snapshot() -> Value {
    json!({"turns":[{"turnId":"t","partial":false,"restoreEligible":true,"files":[
        {"path":"a.txt","before":"旧","after":"new\r\n"},
        {"path":"b.txt","before":"","after":"b"}
    ]}]})
}

#[test]
fn rejects_ambiguous_or_incomplete_turns() {
    for flag in ["partial", "concurrent"] {
        let mut data = snapshot();
        data["turns"][0][flag] = json!(true);
        assert!(select(&data, "t", Some("a.txt")).is_err());
    }
    let mut data = snapshot();
    assert!(select(&data, "t", Some("A.txt")).is_err());
    data["turns"][0]["files"][1]["path"] = json!("A.txt");
    assert!(select(&data, "t", Some("a.txt")).is_err());
    let mut data = snapshot();
    data["turns"][0]["restoreEligible"] = Value::Null;
    assert!(select(&data, "t", None).is_err());
}

#[test]
fn rejects_unsafe_names_and_non_modifications() {
    for path in [
        "",
        "../a",
        "C:/a",
        "a:b",
        "a//b",
        "a\\b",
        "a.",
        "NUL.txt",
        ".Git/config",
        "dir/./a",
        "COM¹",
    ] {
        let mut data = snapshot();
        data["turns"][0]["files"][0]["path"] = json!(path);
        assert!(select(&data, "t", None).is_err(), "{path}");
    }
    for key in ["before", "after"] {
        let mut data = snapshot();
        data["turns"][0]["files"][1][key] = Value::Null;
        assert!(select(&data, "t", None).is_err());
        assert_eq!(select(&data, "t", Some("a.txt")).unwrap().len(), 1);
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::fs;

    fn isolated(test: impl FnOnce(&Path)) {
        let root = std::env::temp_dir().join(format!("undo-{:x}", rand::random::<u128>()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"new\r\n").unwrap();
        fs::write(root.join("b.txt"), b"b").unwrap();
        test(&root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restores_only_selected_or_all() {
        for path in [Some("a.txt"), None] {
            isolated(|root| {
                let data = snapshot();
                let plan = select(&data, "t", path).unwrap();
                guarded::apply(root, &plan).unwrap();
                assert_eq!(fs::read(root.join("a.txt")).unwrap(), "旧".as_bytes());
                assert_eq!(
                    fs::read_to_string(root.join("b.txt")).unwrap(),
                    if path.is_some() { "b" } else { "" }
                );
                assert!(guarded::apply(root, &plan).is_err());
            });
        }
    }

    #[test]
    fn preflights_all_before_writing() {
        isolated(|root| {
            let data = snapshot();
            let plan = select(&data, "t", None).unwrap();
            let b = root.join("b.txt");
            let busy = fs::File::open(&b).unwrap();
            assert!(guarded::apply(root, &plan).is_err());
            drop(busy);
            fs::write(&b, b"B").unwrap();
            assert!(guarded::apply(root, &plan).is_err());
            fs::write(&b, b"b").unwrap();
            fs::hard_link(&b, root.join("alias")).unwrap();
            assert!(guarded::apply(root, &plan).is_err());
            assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"new\r\n");
        });
    }

    #[test]
    fn rolls_back_partial_write_and_prior_files() {
        isolated(|root| {
            let data = snapshot();
            let plan = select(&data, "t", None).unwrap();
            let mut calls = 0;
            let result = guarded::transaction(root, &plan, |file, bytes| {
                calls += 1;
                if calls == 2 {
                    file.set_len(0)?;
                    return Err(std::io::Error::other("injected"));
                }
                guarded::replace(file, bytes)
            });
            assert!(result.is_err());
            assert_eq!(calls, 2);
            assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"new\r\n");
            assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"b");
        });
    }
}
