#[cfg(not(feature = "pack-schedule"))]
#[test]
fn pending_events_requires_schedule_feature() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_kkernel"))
        .args(["exec", "--pending-events"])
        .output()
        .expect("run kkernel");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("--pending-events requires a build with the schedule pack"));
}
