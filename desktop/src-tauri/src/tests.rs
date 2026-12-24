use super::*;
use serde_json::{Value, json};
use std::{env, fs, process::Command};
use tauri::{
    WebviewWindowBuilder,
    ipc::{CallbackFn, InvokeBody},
    test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets},
    webview::InvokeRequest,
};

#[test]
fn only_explicit_locations_are_granted() -> Result<()> {
    let access = Access::default();
    assert!(access.check("Z:").is_err());
    access.grant(r"Z:\Photos");
    access.clone().check(r"Z:\Photos")?;
    for other in ["Z:", r"Z:\photos", r"Z:\Photos\Other", r"Z:\Photos.old"] {
        assert!(access.check(other).is_err());
    }
    Ok(())
}

#[test]
fn mcp_setup_only_reports_a_regular_sibling_without_launching_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("Orbit example 風");
    fs::create_dir(&path)?;
    let host = path.join("orbit-desktop.exe");
    let server = path.join("orbit-mcp.exe");
    assert!(!describe_mcp(&host, None)?.available);
    fs::create_dir(&server)?;
    assert!(!describe_mcp(&host, None)?.available);
    fs::remove_dir(&server)?;
    fs::write(&server, b"a fixture, never executed")?;
    assert_eq!(
        serde_json::to_value(describe_mcp(&host, None)?)?,
        json!({"executable":server,"available":true,"indexDir":null})
    );
    Ok(())
}

#[test]
fn item_ids_are_exact_canonical_strings() {
    for id in [0, 5, (1_i64 << 62) + 1, i64::MAX] {
        assert_eq!(parse_id(&id.to_string()).unwrap(), id);
    }
    for bad in ["", "-1", "0005", "5.0", "+6", "9223372036854775808"] {
        assert!(parse_id(bad).is_err());
    }
}

// Exercise the production command registration and JSON boundary, including a
// genuine standard scan. The Tauri runtime here never creates a browser or UAC UI.
#[test]
fn desktop_commands_on_private_fixture() -> Result<()> {
    const CHILD: &str = "ORBIT_DESKTOP_TEST_ROOT";
    let Some(sandbox) = env::var_os(CHILD) else {
        let temp = tempfile::tempdir()?;
        let child = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "tests::desktop_commands_on_private_fixture",
                "--nocapture",
            ])
            .env(CHILD, temp.path())
            .env("ORBIT_STORE_DIR", temp.path().join("index"))
            .status()?;
        assert!(child.success() && temp.path().join("index").is_dir());
        return Ok(());
    };
    let sandbox = Path::new(&sandbox);
    assert_eq!(storage::location()?, sandbox.join("index"));
    let folder = sandbox.join("Demo");
    fs::create_dir(&folder)?;
    fs::write(folder.join("Studio 風.txt"), b"orbit")?;
    let volume = storage::normalize(folder.to_str().context("Test path must be Unicode")?)?;
    let app = configure(mock_builder()).build(mock_context(noop_assets()))?;
    let window = WebviewWindowBuilder::new(&app, "main", Default::default()).build()?;
    let invoke = |cmd: &str, body: Value| {
        get_ipc_response(
            &window,
            InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        )
        .map(|body| body.deserialize::<Value>().unwrap())
    };
    let setup = invoke("mcp_setup", json!({})).unwrap();
    assert_eq!(
        setup["executable"],
        json!(env::current_exe()?.with_file_name("orbit-mcp.exe"))
    );
    assert_eq!(setup["indexDir"], json!(sandbox.join("index")));
    assert!(setup["available"].is_boolean());
    assert!(!storage::location()?.exists());
    let args = json!({"volume":volume,"fast":false,"force":false,"watch":false});
    assert!(invoke("scan", args.clone()).is_err());
    assert_eq!(
        invoke("folder_view", json!({"volume":volume,"id":"5"})).unwrap_err(),
        "Choose this location first."
    );
    assert!(!storage::location()?.exists());
    app.state::<Access>().grant(&volume);
    let summary = invoke("scan", args.clone()).unwrap();
    assert_eq!(summary["files"], 1);
    assert_eq!(summary["journal"], false);
    let root = invoke("get", json!({"volume":volume,"id":"5"})).unwrap();
    assert_eq!(root["bytes"], 5);
    assert_eq!(root["isDirectory"], true);
    let rows = invoke(
        "search",
        json!({"volume":volume,"query":{"parent":"5","filesOnly":true,"query":"風"}}),
    )
    .unwrap();
    assert_eq!(rows[0]["parentId"], "5");
    assert!(rows[0]["id"].is_string());
    let view = invoke("folder_view", json!({"volume":volume,"id":"5"})).unwrap();
    assert_eq!(view[0], json!([root]));
    assert_eq!(view[1], rows);
    assert!(invoke("folder_view", json!({"volume":volume,"id":rows[0]["id"]})).is_err());
    assert_eq!(
        invoke(
            "reveal",
            json!({"volume":volume,"id":rows[0]["id"],"expectedPath":"obsolete"})
        )
        .unwrap_err(),
        "The indexed item changed. Refresh before revealing it."
    );
    assert_eq!(
        invoke("tree", json!({"volume":volume,"parent":"5"})).unwrap(),
        rows
    );
    assert_eq!(
        invoke("growth", json!({"volume":volume,"days":7})).unwrap()["changes"],
        json!([])
    );
    assert!(invoke("get", json!({"volume":volume,"id":5})).is_err());
    assert!(invoke("search", json!({"volume":volume,"query":{"limit":501}})).is_err());
    let mut requested = args;
    requested["expectedScan"] = json!(1);
    assert_eq!(
        invoke("scan", requested.clone()).unwrap_err(),
        "The saved scan changed. Ask for a new rescan request."
    );
    requested["expectedScan"] = summary["scanned"].clone();
    requested["force"] = json!(true);
    assert!(invoke("scan", requested.clone()).is_err());
    requested["force"] = json!(false);
    assert_eq!(invoke("scan", requested).unwrap()["files"], 1);
    assert!(invoke("stop", json!({})).is_ok());
    Ok(())
}
