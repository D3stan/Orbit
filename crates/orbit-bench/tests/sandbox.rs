use std::process::Command;

#[test]
fn child_rejects_a_conflicting_override_before_creating_any_store() -> anyhow::Result<()> {
    let sandbox = tempfile::tempdir()?;
    let base = sandbox.path();
    let output = Command::new(env!("CARGO_BIN_EXE_orbit-bench"))
        .env("ORBIT_BENCH_SANDBOX", base)
        .env("ORBIT_STORE_DIR", base.join("outside"))
        .env("ORBIT_V2_INDEX_DIR", base.join("indexes"))
        .env("LOCALAPPDATA", base)
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("missing private index directory override"));
    assert_eq!(std::fs::read_dir(base)?.count(), 0);
    Ok(())
}
