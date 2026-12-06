//! Explicitly opt-in smoke test against installed local transcript stores.

use std::process::Command;

#[test]
#[ignore = "reads local transcript stores; opt in with cargo test --test live -- --ignored"]
fn local_projects_command_succeeds_and_returns_json() {
    let output = Command::new(env!("CARGO_BIN_EXE_claugrep"))
        .args(["projects", "--json"])
        .output()
        .expect("run claugrep");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let projects: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid projects JSON");
    assert!(projects.is_array(), "expected a projects array: {projects}");
}
