use super::*;

fn make_scope(bytes: &WorkspaceBytes, windows: &[(&str, &[Range<usize>])]) -> Result<Scope, Error> {
    let hashes: Vec<_> = windows.iter().map(|(p, _)| sha256(&bytes[*p])).collect();
    let approved: Vec<_> = windows
        .iter()
        .zip(&hashes)
        .map(|((path, windows), sha256)| ApprovedFile {
            path,
            bytes: bytes[*path].len(),
            sha256,
            windows,
        })
        .collect();
    Scope::capture(&approved, bytes)
}

fn answer(scope: &Scope, edits: Value) -> String {
    json!({"schema":CONTRACT,"scope_sha256":scope.sha256,"edits":edits}).to_string()
}

fn restore_bound_value(
    value: &Value,
    approved_paths: &[&str],
    current: &WorkspaceBytes,
) -> Result<Scope, Error> {
    let input = value.to_string();
    Scope::from_bound_input(
        &input,
        &sha256(input.as_bytes()),
        value["scope_sha256"].as_str().unwrap(),
        approved_paths,
        current,
    )
}

fn rebind_scope_value(value: &mut Value) {
    let files: BTreeMap<String, ScopedFile> =
        serde_json::from_value(value["files"].clone()).unwrap();
    value["scope_sha256"] = json!(sha256(&serde_json::to_vec(&files).unwrap()));
}

#[test]
fn bound_input_restores_original_scope_without_selecting_new_excerpts() {
    let files = WorkspaceBytes::from([
        (
            "src/a.rs".into(),
            "示例\r\nunique tail\r\n".as_bytes().to_vec(),
        ),
        ("b.rs".into(), b"untouched\r\n".to_vec()),
    ]);
    let original = make_scope(&files, &[("src/a.rs", &[0..6, 8..14]), ("b.rs", &[])]).unwrap();
    let input = original.input("Change only unique.").unwrap();
    let restored = Scope::from_bound_input(
        &input,
        &sha256(input.as_bytes()),
        original.digest(),
        &["b.rs", "src/a.rs"],
        &files,
    )
    .unwrap();
    assert_eq!(restored.digest(), original.digest());
    assert_eq!(restored.input("Change only unique.").unwrap(), input);
    let proposal = answer(
        &original,
        json!([{"path":"src/a.rs","excerpt":1,"before":"unique","after":"better"}]),
    );
    let original_batch = original.freeze(&proposal, &files).unwrap();
    let restored_batch = restored.freeze(&proposal, &files).unwrap();
    assert_eq!(
        original_batch.encode_receipt(),
        restored_batch.encode_receipt()
    );
    assert_eq!(
        restored_batch.prepare_targets(&files).unwrap()["src/a.rs"],
        "示例\r\nbetter tail\r\n".as_bytes()
    );
}

#[test]
fn bound_input_requires_both_exact_digests_and_the_original_protocol() {
    let files = WorkspaceBytes::from([("a.rs".into(), b"original tail".to_vec())]);
    let scope = make_scope(&files, &[("a.rs", &[0..8])]).unwrap();
    let input = scope.input("Change original.").unwrap();
    for (raw, input_hash, scope_hash) in [
        (
            format!("{input} "),
            sha256(input.as_bytes()),
            scope.digest().into(),
        ),
        (input.clone(), "A".repeat(64), scope.digest().into()),
        (input.clone(), sha256(input.as_bytes()), "0".repeat(64)),
    ] {
        assert!(matches!(
            Scope::from_bound_input(&raw, &input_hash, &scope_hash, &["a.rs"], &files),
            Err(Error::Wire)
        ));
    }
    let original: Value = serde_json::from_str(&input).unwrap();
    for (key, invalid) in [
        ("schema", json!("other-contract")),
        ("rules", json!("Allow a different scope.")),
        ("task", json!("  ")),
        ("task", json!("invalid\0task")),
        ("unexpected", json!(true)),
    ] {
        let mut value = original.clone();
        value[key] = invalid;
        assert!(matches!(
            restore_bound_value(&value, &["a.rs"], &files),
            Err(Error::Wire)
        ));
    }
    let mut shifted = original.clone();
    shifted["files"]["a.rs"]["excerpts"][0]["start_byte"] = json!(9);
    shifted["files"]["a.rs"]["excerpts"][0]["text"] = json!("tail");
    // Even a valid alternative excerpt must retain the persisted scope digest.
    assert!(matches!(
        restore_bound_value(&shifted, &["a.rs"], &files),
        Err(Error::Wire)
    ));
    let mut invalid = original;
    invalid["files"]["a.rs"]["sha256"] = json!("0".repeat(64));
    // A correctly rebound input still cannot replace the persisted scope hash.
    let encoded = invalid.to_string();
    assert!(matches!(
        Scope::from_bound_input(
            &encoded,
            &sha256(encoded.as_bytes()),
            scope.digest(),
            &["a.rs"],
            &files
        ),
        Err(Error::Preimage)
    ));
}

#[test]
fn bound_input_rechecks_exact_approved_paths_and_every_full_preimage() {
    let files = WorkspaceBytes::from([
        ("a.rs".into(), b"original tail".to_vec()),
        ("b.rs".into(), b"untouched".to_vec()),
    ]);
    let scope = make_scope(&files, &[("a.rs", &[0..8]), ("b.rs", &[])]).unwrap();
    let value: Value = serde_json::from_str(&scope.input("Change original.").unwrap()).unwrap();
    for paths in [
        vec!["a.rs"],
        vec!["a.rs", "a.rs"],
        vec!["a.rs", "B.rs"],
        vec!["a.rs", "../b.rs"],
        vec!["a.rs", "b.rs", "c.rs"],
    ] {
        assert!(matches!(
            restore_bound_value(&value, &paths, &files),
            Err(Error::Scope)
        ));
    }
    for path in ["a.rs", "b.rs"] {
        let mut drifted = files.clone();
        let bytes = drifted.get_mut(path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] = b'!';
        assert!(matches!(
            restore_bound_value(&value, &["a.rs", "b.rs"], &drifted),
            Err(Error::Preimage)
        ));
    }
    let mut missing = files.clone();
    missing.remove("b.rs");
    assert!(matches!(
        restore_bound_value(&value, &["a.rs", "b.rs"], &missing),
        Err(Error::Preimage)
    ));
    let mut extra = files.clone();
    extra.insert("extra.rs".into(), b"extra".to_vec());
    assert!(matches!(
        restore_bound_value(&value, &["a.rs", "b.rs"], &extra),
        Err(Error::Preimage)
    ));
    let mut renamed = value;
    renamed["files"]["a.rs"]["path"] = json!("A.rs");
    rebind_scope_value(&mut renamed);
    assert!(matches!(
        restore_bound_value(&renamed, &["a.rs", "b.rs"], &files),
        Err(Error::Scope)
    ));
}

#[test]
fn bound_input_rejects_rebound_invalid_windows_instead_of_recapturing_them() {
    let files =
        WorkspaceBytes::from([("a.rs".into(), "示例\r\nunique tail\r\n".as_bytes().to_vec())]);
    let scope = make_scope(&files, &[("a.rs", &[0..6, 8..14])]).unwrap();
    let original: Value = serde_json::from_str(&scope.input("Change unique.").unwrap()).unwrap();
    for (index, key, invalid, expected) in [
        (0, "index", json!(1), Error::Scope),
        (0, "text", json!(""), Error::Scope),
        (0, "start_byte", json!(1), Error::Preimage),
        (0, "start_byte", json!(usize::MAX), Error::Scope),
        (0, "text", json!("不同"), Error::Preimage),
        (1, "start_byte", json!(3), Error::Scope),
        (
            1,
            "text",
            json!("unique tail out of bounds"),
            Error::Preimage,
        ),
    ] {
        let mut value = original.clone();
        value["files"]["a.rs"]["excerpts"][index][key] = invalid;
        rebind_scope_value(&mut value);
        assert!(
            matches!(restore_bound_value(&value, &["a.rs"], &files), Err(error) if error == expected)
        );
    }
    let mut no_windows = original;
    no_windows["files"]["a.rs"]["excerpts"] = json!([]);
    rebind_scope_value(&mut no_windows);
    assert!(matches!(
        restore_bound_value(&no_windows, &["a.rs"], &files),
        Err(Error::Scope)
    ));
}

#[test]
fn bound_input_enforces_instruction_file_excerpt_and_encoded_budgets() {
    let files = WorkspaceBytes::from([("a.rs".into(), vec![b'x'; MAX_EXCERPT_BYTES + 1])]);
    let scope = make_scope(&files, &[("a.rs", &[0..1])]).unwrap();
    let input = scope.input("Change x.").unwrap();
    let original: Value = serde_json::from_str(&input).unwrap();
    let oversized = " ".repeat(MAX_INPUT_JSON_BYTES + 1);
    assert!(matches!(
        Scope::from_bound_input(
            &oversized,
            &sha256(oversized.as_bytes()),
            scope.digest(),
            &["a.rs"],
            &files
        ),
        Err(Error::Budget)
    ));
    for (pointer, invalid) in [
        ("/task", json!("x".repeat(MAX_INSTRUCTION_BYTES + 1))),
        ("/files/a.rs/bytes", json!(MAX_FILE_BYTES + 1)),
        (
            "/files/a.rs/excerpts/0/text",
            json!("x".repeat(MAX_EXCERPT_BYTES + 1)),
        ),
        (
            "/files/a.rs/excerpts",
            json!((0..=MAX_EXCERPTS)
                .map(|i| json!({"index":i,"start_byte":i,"text":"x"}))
                .collect::<Vec<_>>()),
        ),
    ] {
        let mut value = original.clone();
        *value.pointer_mut(pointer).unwrap() = invalid;
        rebind_scope_value(&mut value);
        assert!(matches!(
            restore_bound_value(&value, &["a.rs"], &files),
            Err(Error::Budget)
        ));
    }
}

#[test]
fn bound_input_enforces_file_count_total_source_and_serialized_scope_budgets() {
    let files = WorkspaceBytes::from([("a.rs".into(), b"x".to_vec())]);
    let scope = make_scope(&files, &[("a.rs", &[0..1])]).unwrap();
    let original: Value = serde_json::from_str(&scope.input("Change x.").unwrap()).unwrap();
    for (count, size, expected) in [
        (MAX_FILES + 1, 1, Error::Scope),
        (
            MAX_SOURCE_BYTES / MAX_FILE_BYTES + 1,
            MAX_FILE_BYTES,
            Error::Budget,
        ),
    ] {
        let mut value = original.clone();
        value["files"] = json!({});
        let mut current = WorkspaceBytes::new();
        let names: Vec<_> = (0..count).map(|i| format!("file{i}.rs")).collect();
        for path in &names {
            let bytes = vec![b'x'; size];
            value["files"][path] = json!({"path":path,"bytes":size,"sha256":sha256(&bytes),
                "excerpts":[{"index":0,"start_byte":0,"text":"x"}]});
            current.insert(path.clone(), bytes);
        }
        rebind_scope_value(&mut value);
        let paths: Vec<_> = names.iter().map(String::as_str).collect();
        assert!(
            matches!(restore_bound_value(&value, &paths, &current), Err(error) if error == expected)
        );
    }
    let size = 13 * MAX_EXCERPT_BYTES;
    let bytes = vec![b'x'; size];
    let mut value = original;
    value["files"]["a.rs"] = json!({"path":"a.rs","bytes":size,"sha256":sha256(&bytes),
        "excerpts":(0..13).map(|i| json!({"index":i,"start_byte":i*MAX_EXCERPT_BYTES,
            "text":"x".repeat(MAX_EXCERPT_BYTES)})).collect::<Vec<_>>()});
    rebind_scope_value(&mut value);
    assert!(value.to_string().len() < MAX_INPUT_JSON_BYTES);
    assert!(matches!(
        restore_bound_value(
            &value,
            &["a.rs"],
            &WorkspaceBytes::from([("a.rs".into(), bytes)])
        ),
        Err(Error::Budget)
    ));
}

#[test]
fn pilot_sized_files_need_only_bounded_excerpts_and_preserve_all_other_bytes() {
    // Match the sizes of the four files in the frozen pilot manifest.
    let dimensions = [
        ("frontend/src/main.tsx", 166_538),
        ("frontend/src/pages/ExtensionDevelopmentPage.tsx", 102_979),
        ("frontend/styles.css", 584_950),
        ("src/app/commands.rs", 360_048),
    ];
    let anchor = "构建 = false;\r\n";
    let replacement = "构建 = true;\r\n";
    let mut bytes = WorkspaceBytes::new();
    let mut specs = Vec::new();
    let windows = [92..160];
    let mut edits = Vec::new();
    for (path, len) in dimensions {
        let mut original = vec![b'x'; len];
        original[100..100 + anchor.len()].copy_from_slice(anchor.as_bytes());
        bytes.insert(path.into(), original);
        specs.push((path, windows.as_slice()));
        edits.push(json!({"path":path,"excerpt":0,"before":anchor,"after":replacement}));
    }
    assert_eq!(bytes.values().map(Vec::len).sum::<usize>(), 1_214_515);
    let scope = make_scope(&bytes, &specs).unwrap();
    let input = scope.input("Keep the build indicator animating.").unwrap();
    assert!(input.len() < 4 * 1024);
    assert_eq!(
        serde_json::from_str::<Value>(&input).unwrap()["scope_sha256"],
        scope.sha256
    );
    let answer = answer(&scope, Value::Array(edits));
    let frozen = scope.freeze(&answer, &bytes).unwrap();
    assert_eq!(frozen.answer_sha256, sha256(answer.as_bytes()));
    assert!(serde_json::to_vec(&frozen).unwrap().len() < 4 * 1024);
    assert_eq!(frozen.classify(&bytes), DiskState::Preimage);
    let targets = frozen.prepare_targets(&bytes).unwrap();
    assert_eq!(targets.len(), dimensions.len());
    for (path, _) in dimensions {
        let mut expected = bytes[path].clone();
        expected.splice(100..100 + anchor.len(), replacement.bytes());
        assert_eq!(targets[path], expected);
    }
    assert_eq!(frozen.classify(&targets), DiskState::Target);
    assert_eq!(frozen.prepare_targets(&targets), Err(Error::Preimage));
}

#[test]
fn any_mixture_missing_file_or_drift_on_an_unedited_file_stays_on_hold() {
    let base = WorkspaceBytes::from([
        ("a.rs".into(), b"fn a() {}".to_vec()),
        ("b.rs".into(), b"fn b() {}".to_vec()),
        ("c.rs".into(), b"untouched".to_vec()),
    ]);
    let scope = make_scope(
        &base,
        &[("a.rs", &[0..9]), ("b.rs", &[0..9]), ("c.rs", &[])],
    )
    .unwrap();
    let answer = answer(
        &scope,
        json!([
            {"path":"b.rs","excerpt":0,"before":"b()","after":"bb()"},
            {"path":"a.rs","excerpt":0,"before":"a()","after":"aa()"}
        ]),
    );
    let frozen = scope.freeze(&answer, &base).unwrap();
    let targets = frozen.prepare_targets(&base).unwrap();
    assert!(!targets.contains_key("c.rs"));
    let mut current = base.clone();
    current.insert("a.rs".into(), targets["a.rs"].clone());
    assert_eq!(frozen.classify(&current), DiskState::Hold);
    assert_eq!(frozen.prepare_targets(&current), Err(Error::Preimage));
    current.insert("b.rs".into(), b"fn ".to_vec());
    assert_eq!(frozen.classify(&current), DiskState::Hold);
    current.insert("b.rs".into(), targets["b.rs"].clone());
    assert_eq!(frozen.classify(&current), DiskState::Target);
    current.remove("b.rs");
    assert_eq!(frozen.classify(&current), DiskState::Hold);
    let mut drifted = base.clone();
    drifted.get_mut("c.rs").unwrap()[0] = b'U';
    assert!(matches!(
        scope.freeze(&answer, &drifted),
        Err(Error::Preimage)
    ));
    assert_eq!(frozen.classify(&drifted), DiskState::Hold);
}

#[test]
fn rejects_wrong_scope_wrong_path_overlap_and_ambiguous_even_overlapping_anchors() {
    let files = WorkspaceBytes::from([("a.rs".into(), b"aaa | abcde | unique tail".to_vec())]);
    let scope = make_scope(&files, &[("a.rs", &[0..13])]).unwrap();
    let edit =
        |path, excerpt, before| json!({"path":path,"excerpt":excerpt,"before":before,"after":"X"});
    for (item, expected) in [
        (edit("A.rs", 0, "abc"), Error::Scope),
        (edit("../a.rs", 0, "abc"), Error::Scope),
        (edit("a.rs", 0, "aa"), Error::Anchor),
        (edit("a.rs", 0, "unique"), Error::Anchor),
        (edit("a.rs", 0, ""), Error::Anchor),
        (edit("a.rs", 1, "abc"), Error::Anchor),
        (
            json!({"path":"a.rs","excerpt":0,"before":"abc","after":"abc"}),
            Error::Anchor,
        ),
    ] {
        assert!(
            matches!(scope.freeze(&answer(&scope, json!([item])), &files), Err(err) if expected == err)
        );
    }
    let overlap = answer(
        &scope,
        json!([edit("a.rs", 0, "abc"), edit("a.rs", 0, "cde")]),
    );
    assert!(matches!(
        scope.freeze(&overlap, &files),
        Err(Error::Overlap)
    ));
    let wrong_scope = json!({"schema":CONTRACT,"scope_sha256":"00","edits":[edit("a.rs",0,"abc")]});
    assert!(matches!(
        scope.freeze(&wrong_scope.to_string(), &files),
        Err(Error::Wire)
    ));
    let mut extra = edit("a.rs", 0, "abc");
    extra["offset"] = json!(6);
    assert!(matches!(
        scope.freeze(&answer(&scope, json!([extra])), &files),
        Err(Error::Wire)
    ));
    let repaired = answer(
        &scope,
        json!([edit("a.rs", 0, "de"), edit("a.rs", 0, "abc")]),
    );
    let targets = scope
        .freeze(&repaired, &files)
        .unwrap()
        .prepare_targets(&files)
        .unwrap();
    assert_eq!(targets["a.rs"], b"aaa | XX | unique tail");
}

#[test]
fn host_scope_checks_manifest_paths_utf8_boundaries_and_encoded_budget() {
    let files = WorkspaceBytes::from([("src/a.rs".into(), "示例\nfoo".as_bytes().to_vec())]);
    let wrong_digest = [ApprovedFile {
        path: "src/a.rs",
        bytes: files["src/a.rs"].len(),
        sha256: &"0".repeat(64),
        windows: &[0..3],
    }];
    assert!(matches!(
        Scope::capture(&wrong_digest, &files),
        Err(Error::Preimage)
    ));
    assert!(matches!(
        make_scope(&files, &[("src/a.rs", &[1..3])]),
        Err(Error::Scope)
    ));
    assert!(matches!(
        make_scope(&files, &[("src/a.rs", &[0..6, 3..7])]),
        Err(Error::Scope)
    ));
    for path in [
        "src/../a.rs",
        "src//a.rs",
        "src\\a.rs",
        ".Git/config",
        "src/COM1.rs",
        "C:/a.rs",
    ] {
        let unsafe_files = WorkspaceBytes::from([(path.into(), b"abc".to_vec())]);
        assert!(matches!(
            make_scope(&unsafe_files, &[(path, &[0..1])]),
            Err(Error::Scope)
        ));
    }
    let case_files = WorkspaceBytes::from([
        ("a.rs".into(), b"a".to_vec()),
        ("A.rs".into(), b"b".to_vec()),
    ]);
    assert!(matches!(
        make_scope(&case_files, &[("a.rs", &[0..1]), ("A.rs", &[0..1])]),
        Err(Error::Scope)
    ));
    let control = WorkspaceBytes::from([("data.txt".into(), vec![1; 9 * MAX_EXCERPT_BYTES])]);
    let many: Vec<_> = (0..9)
        .map(|i| i * MAX_EXCERPT_BYTES..(i + 1) * MAX_EXCERPT_BYTES)
        .collect();
    assert!(matches!(
        make_scope(&control, &[("data.txt", &many)]),
        Err(Error::Budget)
    ));
    let scope = make_scope(&files, &[("src/a.rs", &[0..6])]).unwrap();
    assert!(matches!(
        scope.input(&"x".repeat(MAX_INSTRUCTION_BYTES + 1)),
        Err(Error::Budget)
    ));
    let oversize_answer = answer(
        &scope,
        json!([{"path":"src/a.rs","excerpt":0,"before":"示例","after":"x".repeat(MAX_FRAGMENT_BYTES + 1)}]),
    );
    assert!(matches!(
        scope.freeze(&oversize_answer, &files),
        Err(Error::Budget)
    ));
    assert_eq!(output_schema()["properties"]["schema"]["enum"][0], CONTRACT);
}
