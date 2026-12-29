use super::*;
fn registry(state: &Path) -> PreviewManager {
    let plugins = ["web", "lefdef", "offshape"].map(|name| {
        json!({
            "directory":Path::new(env!("CARGO_MANIFEST_DIR")).join("../../preview-plugins").join(name)
        })
    });
    PreviewManager::new(
        serde_json::from_value(json!({
            "domain":"preview.example.test","studio_origin":"https://studio.example.test",
            "plugins":plugins,
        }))
        .unwrap(),
        Some(state),
    )
    .unwrap()
}

#[tokio::test]
async fn file_inputs_include_large_files_but_exclude_links_and_escape_paths() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let m = registry(dir.path());
    let key = Uuid::new_v4().to_string();
    let ws = dir.path().join(&key);
    std::fs::create_dir(&ws).unwrap();
    std::fs::File::create(ws.join("top.def"))
        .unwrap()
        .set_len(2_000_000)
        .unwrap();
    symlink("/etc/passwd", ws.join("link.def")).unwrap();
    assert_eq!(
        super::super::workspace_fs::list_workspace_paths(dir.path(), &key)
            .await
            .unwrap(),
        vec!["top.def"]
    );
    let files = |name: &str| {
        m.plugins["lefdef"].inputs(&ws, BTreeMap::from([("files".into(), json!([name]))]))
    };
    assert!(files("top.def").is_ok());
    for bad in [
        "link.def",
        "../top.def",
        "/top.def",
        "missing.def",
        "top.py",
    ] {
        assert!(files(bad).is_err());
    }
    assert!(
        m.plugins["web"]
            .inputs(&ws, BTreeMap::from([("directory".into(), json!(".."))]))
            .is_err()
    );
    assert!(
        m.plugins["offshape"]
            .inputs(&ws, BTreeMap::from([("command".into(), json!("custom"))]))
            .is_err()
    );
}
