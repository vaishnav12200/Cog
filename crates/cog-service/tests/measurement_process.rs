use std::process::Command;
#[test]
fn sandboxed_measurements_complete_and_preserve_expected_workloads() {
    let output = Command::new(env!("CARGO_BIN_EXE_cog-measure"))
        .args(["--processes", "--samples", "1", "--warmup", "0"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<serde_json::Value> = output
        .stdout
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 20);
    assert_eq!(
        rows.iter()
            .filter(|r| r["mode"] == "unix_socket_processes")
            .count(),
        10
    );
    for row in rows {
        assert_eq!(row["cleanup_ok"], true);
        for tenant in row["tenants"].as_array().unwrap() {
            assert_eq!(tenant["completed"], 1);
            assert_eq!(tenant["samples_ns"].as_array().unwrap().len(), 1);
        }
    }
}
#[test]
fn unsupported_process_profile_combination_fails_before_running() {
    let output = Command::new(env!("CARGO_BIN_EXE_cog-measure"))
        .args(["--processes", "--balanced"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}
