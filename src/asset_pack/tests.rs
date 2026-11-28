use super::*;
use std::io::Write;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("himind-asset-pack-{:016x}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn pack(&self, id: &str, version: &str, text: &str) -> PathBuf {
        let root = self.0.join("workspace/asset-packs").join(id).join(version);
        fs::create_dir_all(&root).unwrap();
        image::RgbaImage::from_pixel(3, 4, image::Rgba([20, 80, 120, 255]))
            .save(root.join("preview.png"))
            .unwrap();
        fs::write(root.join("style.json"), text).unwrap();
        let manifest = json!({"schema":"himind.asset-pack.v1","id":id,"version":version,"name":"测试品牌",
            "license":"MIT","resources":[{"id":"preview","type":"image","role":"preview","path":"preview.png"},
            {"id":"style","type":"template","role":"cover-template","runtime":"test-cover-v1","path":"style.json"}]});
        fs::write(
            root.join("asset-pack.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        root
    }
    fn store(&self) -> Store {
        Store {
            install_root: self.0.join("installed"),
            roots: vec![
                (self.0.join("installed"), "installed".into()),
                (self.0.join("workspace/asset-packs"), "workspace".into()),
            ],
        }
    }
    fn package(&self, id: &str, version: &str, name: &str) -> PathBuf {
        let digest =
            catalog::content_digest(&self.0.join("workspace/asset-packs").join(id).join(version))
                .unwrap();
        let value = self
            .store()
            .invoke(
                "package",
                &json!({"workspace_root":self.0.join("workspace"),
            "pack_id":id,"version":version,"content_sha256":digest,"output":format!("{name}.hmpack")}),
            )
            .unwrap();
        PathBuf::from(value["package_path"].as_str().unwrap())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn deterministic_packages_install_idempotently_without_executing_resources() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "arbitrary text is never executed");
    let a = f.package("brand-one", "1.0.0", "a");
    let b = f.package("brand-one", "1.0.0", "b");
    assert_eq!(fs::read(&a).unwrap(), fs::read(&b).unwrap());
    let tested = f
        .store()
        .invoke("candidate.test", &json!({"package_path":a}))
        .unwrap();
    assert_eq!(tested["valid"], true);
    assert_eq!(tested["executed"], false);
    assert!(!f.0.join("installed").exists());
    let installed = f
        .store()
        .invoke("install", &json!({"package_path":a}))
        .unwrap();
    assert_eq!(installed["state"], "installed");
    assert_eq!(
        f.store()
            .invoke("install", &json!({"package_path":b}))
            .unwrap()["state"],
        "already_installed"
    );
    assert!(f.0.join("installed/brand-one/1.0.0/install.json").is_file());
    let development = f
        .store()
        .invoke("list", &json!({"source":"workspace"}))
        .unwrap();
    assert_eq!(development["items"][0]["source"], "workspace");
    assert_eq!(development["items"][0]["installed"], false);
}

#[test]
fn versions_coexist_and_fixed_resolution_never_falls_back() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "old");
    f.pack("brand-one", "2.0.0", "new");
    for version in ["1.0.0", "2.0.0"] {
        let path = f.package("brand-one", version, version);
        f.store()
            .invoke("install", &json!({"package_path":path}))
            .unwrap();
    }
    let items = f
        .store()
        .invoke(
            "versions",
            &json!({"pack_id":"brand-one","installed_only":true}),
        )
        .unwrap();
    assert_eq!(items["total"], 2);
    assert_eq!(items["items"][0]["version"], "2.0.0");
    assert!(f
        .store()
        .invoke(
            "describe",
            &json!({"pack_id":"brand-one","version":"1.1.0"})
        )
        .is_err());
    let result = f
        .store()
        .invoke(
            "read",
            &json!({"pack_id":"brand-one","version":"1.0.0","resource_id":"style"}),
        )
        .unwrap();
    assert_eq!(result["base64"], "b2xk");
}

#[test]
fn conflicting_workspace_content_is_visible_and_requires_exact_digest() {
    let f = Fixture::new();
    let root = f.pack("brand-one", "1.0.0", "old");
    let path = f.package("brand-one", "1.0.0", "old");
    let installed = f
        .store()
        .invoke("install", &json!({"package_path":path}))
        .unwrap();
    fs::write(root.join("style.json"), "changed").unwrap();
    let list = f.store().invoke("list", &json!({})).unwrap();
    assert_eq!(list["items"][0]["conflicted"], true);
    let mut input = json!({"pack_id":"brand-one","version":"1.0.0","resource_id":"style"});
    assert!(f.store().invoke("read", &input).is_err());
    input["content_sha256"] = installed["content_sha256"].clone();
    assert_eq!(f.store().invoke("read", &input).unwrap()["base64"], "b2xk");
    let replacement = f.package("brand-one", "1.0.0", "changed");
    assert!(f
        .store()
        .invoke("install", &json!({"package_path":replacement}))
        .is_err());
    assert_eq!(
        fs::read_to_string(f.0.join("installed/brand-one/1.0.0/style.json")).unwrap(),
        "old"
    );
}

#[test]
fn only_requested_resource_roles_match_and_search_handles_chinese() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "{}");
    assert_eq!(
        f.store()
            .invoke("search", &json!({"query":"品牌","role":"cover-template"}))
            .unwrap()["total"],
        1
    );
    assert_eq!(
        f.store()
            .invoke("search", &json!({"role":"unknown"}))
            .unwrap()["total"],
        0
    );
    assert_eq!(
        f.store()
            .invoke("list", &json!({"installed_only":true}))
            .unwrap()["total"],
        0
    );
}

#[test]
fn unsafe_resource_paths_are_rejected_before_reading_outside_pack() {
    let f = Fixture::new();
    let root = f.pack("brand-one", "1.0.0", "{}");
    let manifest_path = root.join("asset-pack.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["resources"][1]["path"] = json!("../private.txt");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(f
        .store()
        .invoke(
            "read",
            &json!({"pack_id":"brand-one","version":"1.0.0","resource_id":"style"})
        )
        .is_err());
    assert!(f
        .store()
        .invoke(
            "validate",
            &json!({"pack_id":"brand-one","version":"1.0.0"})
        )
        .is_err());
    for value in [
        "../outside",
        "C:/secret",
        "a\\b",
        "a/./b",
        "a//b",
        "/root",
        "CON.txt",
        "a/LPT1",
    ] {
        assert!(relative(value).is_err(), "{value}");
    }
}

#[test]
fn installed_tampering_is_visible_and_cannot_resolve_even_without_a_pin() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "original");
    let archive = f.package("brand-one", "1.0.0", "original");
    f.store()
        .invoke("install", &json!({"package_path":archive}))
        .unwrap();
    fs::write(f.0.join("installed/brand-one/1.0.0/style.json"), "tampered").unwrap();
    assert_eq!(
        f.store().invoke("list", &json!({})).unwrap()["items"][0]["integrity"],
        "invalid"
    );
    assert!(f
        .store()
        .invoke(
            "read",
            &json!({"pack_id":"brand-one","version":"1.0.0","resource_id":"style"})
        )
        .is_err());
}

#[test]
fn incompatible_runtime_is_rejected_before_reading() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "{}");
    assert!(f.store().invoke("resolve", &json!({"pack_id":"brand-one","version":"1.0.0","resource_id":"style","runtime":"unknown"})).is_err());
}

#[test]
fn prepared_catalog_entries_are_visible_but_cannot_download_or_install() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("workspace/catalog")).unwrap();
    fs::write(f.0.join("workspace/catalog/asset-packs.json"), serde_json::to_vec(&json!({"schema":"himind.asset-catalog.v1","name":"本地素材目录","assets":[{"id":"brand-one","version":"1.0.0","status":"prepared","download_url":"https://example.invalid/never.hmpack","sha256":"0".repeat(64)}]})).unwrap()).unwrap();
    let list = f.store().invoke("catalog.list", &json!({})).unwrap();
    assert_eq!(list["assets"][0]["available"], false);
    assert_eq!(list["assets"][0]["installed"], false);
    assert!(f
        .store()
        .invoke(
            "catalog.install",
            &json!({"pack_id":"brand-one","version":"1.0.0"})
        )
        .unwrap_err()
        .to_string()
        .contains("尚未发布"));
    assert!(!f.0.join("installed").exists());
}

#[test]
fn legacy_install_without_package_inventory_is_verified_read_only() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "original");
    let archive = f.package("brand-one", "1.0.0", "original");
    f.store()
        .invoke("install", &json!({"package_path":archive}))
        .unwrap();
    let receipt = f.0.join("installed/brand-one/1.0.0/install.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    value.as_object_mut().unwrap().remove("content_sha256");
    value["package_path"] = json!(archive);
    let inventory = f.0.join("installed/brand-one/1.0.0/package.json");
    fs::remove_file(&inventory).unwrap();
    let before = serde_json::to_vec(&value).unwrap();
    fs::write(&receipt, &before).unwrap();
    assert_eq!(
        f.store()
            .invoke(
                "describe",
                &json!({"pack_id":"brand-one","version":"1.0.0"})
            )
            .unwrap()["pack"]["integrity"],
        "verified"
    );
    assert_eq!(fs::read(&receipt).unwrap(), before);
    assert!(!inventory.exists());
    fs::write(f.0.join("installed/brand-one/1.0.0/style.json"), "tampered").unwrap();
    assert!(f
        .store()
        .invoke(
            "describe",
            &json!({"pack_id":"brand-one","version":"1.0.0"})
        )
        .is_err());
    fs::write(f.0.join("installed/brand-one/1.0.0/style.json"), "original").unwrap();
    fs::remove_file(&archive).unwrap();
    assert!(f
        .store()
        .invoke(
            "describe",
            &json!({"pack_id":"brand-one","version":"1.0.0"})
        )
        .unwrap_err()
        .to_string()
        .contains("原始制品不可用"));
}

#[test]
fn undeclared_zip_entry_and_digest_mismatch_cannot_be_installed() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "{}");
    let path = f.package("brand-one", "1.0.0", "original");
    assert!(f
        .store()
        .invoke(
            "install",
            &json!({"package_path":path,"package_sha256":"0".repeat(64)})
        )
        .is_err());
    let modified = f.0.join("modified.hmpack");
    let mut source = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
    let mut output = zip::ZipWriter::new(fs::File::create(&modified).unwrap());
    for i in 0..source.len() {
        let mut file = source.by_index(i).unwrap();
        output
            .start_file(file.name(), zip::write::FileOptions::default())
            .unwrap();
        std::io::copy(&mut file, &mut output).unwrap();
    }
    output
        .start_file("undeclared.txt", zip::write::FileOptions::default())
        .unwrap();
    output.write_all(b"unlisted").unwrap();
    output.finish().unwrap();
    assert!(f
        .store()
        .invoke("install", &json!({"package_path":modified}))
        .is_err());
    assert!(!f.0.join("installed/brand-one/1.0.0").exists());
}

#[test]
fn uninstall_checks_content_digest_and_preserves_other_versions_and_project_outputs() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "old");
    f.pack("brand-one", "2.0.0", "new");
    let mut digest = Value::Null;
    for version in ["1.0.0", "2.0.0"] {
        let path = f.package("brand-one", version, version);
        let result = f
            .store()
            .invoke("install", &json!({"package_path":path}))
            .unwrap();
        if version == "1.0.0" {
            digest = result["content_sha256"].clone();
        }
    }
    fs::write(f.0.join("workspace/cover.png"), "approved output").unwrap();
    assert!(f
        .store()
        .invoke(
            "uninstall",
            &json!({"pack_id":"brand-one","version":"1.0.0","content_sha256":"bad"})
        )
        .is_err());
    f.store()
        .invoke(
            "uninstall",
            &json!({"pack_id":"brand-one","version":"1.0.0","content_sha256":digest}),
        )
        .unwrap();
    assert!(!f.0.join("installed/brand-one/1.0.0").exists());
    assert!(f.0.join("installed/brand-one/2.0.0").exists());
    assert_eq!(
        fs::read_to_string(f.0.join("workspace/cover.png")).unwrap(),
        "approved output"
    );
}

#[test]
fn source_rights_are_preserved_but_do_not_authorize_repackaging() {
    let f = Fixture::new();
    let root = f.pack("brand-one", "1.0.0", "source-bearing asset");
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(root.join("asset-pack.json")).unwrap()).unwrap();
    manifest["resources"][1]["source_manifest_refs"] = json!(["sources/example.json"]);
    fs::write(
        root.join("asset-pack.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let mut input = json!({"workspace_root":f.0.join("workspace"),"pack_id":"brand-one","version":"1.0.0","output":"rights.hmpack"});
    assert!(f.store().invoke("package", &input).is_err());
    input["source_rights"] = json!([{"source_manifest_ref":"sources/example.json", "source_manifest_sha256":"a".repeat(64), "rights_status":"verified", "checked_scope":"asset_redistribution", "permissions":{"asset_redistribution":"allowed"}}]);
    let package = f.store().invoke("package", &input).unwrap();
    let installed = f
        .store()
        .invoke("install", &json!({"package_path":package["package_path"]}))
        .unwrap();
    let provenance: Value = serde_json::from_slice(
        &fs::read(
            Path::new(installed["installed_path"].as_str().unwrap()).join("rights-provenance.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(provenance["source_rights"], input["source_rights"]);
    input.as_object_mut().unwrap().remove("source_rights");
    input["output"] = json!("repack.hmpack");
    assert!(f.store().invoke("package", &input).is_err());
}

#[test]
fn generated_provenance_cannot_be_declared_by_an_archive() {
    let f = Fixture::new();
    let path = f.0.join("reserved.hmpack");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    let manifest = json!({"schema":"himind.asset-package.v1","id":"brand-one","version":"1.0.0","files":[{"path":"rights-provenance.json","size":2,"sha256":"a".repeat(64)}]});
    zip.start_file("package.json", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("rights-provenance.json", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(b"{}").unwrap();
    zip.finish().unwrap();
    for operation in ["candidate.test", "install"] {
        assert!(f
            .store()
            .invoke(operation, &json!({"package_path":path}))
            .unwrap_err()
            .to_string()
            .contains("保留"));
    }
    assert!(!f.0.join("installed/brand-one").exists());
}

#[test]
fn absolute_package_outputs_stay_within_the_workspace() {
    let f = Fixture::new();
    f.pack("brand-one", "1.0.0", "{}");
    let mut input = json!({"workspace_root":f.0.join("workspace"),"pack_id":"brand-one","version":"1.0.0","output":f.0.join("workspace/new/output.hmpack")});
    assert!(f.store().invoke("package", &input).is_ok());
    input["output"] = json!(f.0.join("outside.hmpack"));
    assert!(f.store().invoke("package", &input).is_err());
    assert!(!f.0.join("outside.hmpack").exists());
}

#[test]
fn entrypoint_files_must_exist_inside_the_declared_resource() {
    let f = Fixture::new();
    let root = f.pack("brand-one", "1.0.0", "{}");
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(root.join("asset-pack.json")).unwrap()).unwrap();
    manifest["entrypoints"] = json!([{"id":"render","resource":"style","runtime":"test-cover-v1","entry":"../outside.js"}]);
    fs::write(
        root.join("asset-pack.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    assert!(f
        .store()
        .invoke(
            "validate",
            &json!({"pack_id":"brand-one","version":"1.0.0"})
        )
        .is_err());
    assert!(!f.0.join("installed").exists());
}
