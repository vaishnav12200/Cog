use std::process::Command;
#[test]
fn short_soak_uses_bounded_logs_and_cleans_disconnected_clients() {
    let parent = tempfile::tempdir().unwrap();
    let output = parent.path().join("run");
    let result = Command::new(env!("CARGO_BIN_EXE_cog-soak"))
        .args([
            "--seconds",
            "2",
            "--rate",
            "50",
            "--log-bytes",
            "2048",
            "--log-files",
            "2",
            "--output",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let summary: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("summary.json")).unwrap()).unwrap();
    assert_eq!(summary["status"], "passed");
    assert_eq!(summary["full_24_hour_interval"], false);
    assert_eq!(summary["final_snapshot"]["allocations"], 0);
    assert_eq!(summary["final_snapshot"]["managed_bytes"], 0);
    assert_eq!(summary["audit_errors"], 0);
    for client in summary["clients"].as_array().unwrap() {
        assert!(client["completed"].as_u64().unwrap() > 0);
    }
    let files: Vec<_> = std::fs::read_dir(&output)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(files.len() <= 5);
    for file in files {
        if file.file_name() != "summary.json" {
            assert!(file.metadata().unwrap().len() <= 2048);
            for line in std::fs::read_to_string(file.path()).unwrap().lines() {
                serde_json::from_str::<serde_json::Value>(line).unwrap();
            }
        }
    }
    assert!(!Command::new(env!("CARGO_BIN_EXE_cog-soak"))
        .args(["--seconds", "1", "--output"])
        .arg(output)
        .status()
        .unwrap()
        .success());
}
#[test]
fn injected_disconnect_and_revocation_fail_run_but_release_resources() {
    for fault in ["disconnect", "revoke"] {
        let parent = tempfile::tempdir().unwrap();
        let output = parent.path().join("run");
        let result = Command::new(env!("CARGO_BIN_EXE_cog-soak"))
            .args([
                "--seconds",
                "3",
                "--rate",
                "20",
                "--fault",
                fault,
                "--output",
            ])
            .arg(&output)
            .output()
            .unwrap();
        assert!(!result.status.success());
        let summary: serde_json::Value =
            serde_json::from_slice(&std::fs::read(output.join("summary.json")).unwrap()).unwrap();
        assert_eq!(summary["status"], "failed");
        assert_eq!(summary["full_24_hour_interval"], false);
        assert_eq!(summary["final_snapshot"]["allocations"], 0);
        assert_eq!(summary["final_snapshot"]["managed_bytes"], 0);
    }
}
