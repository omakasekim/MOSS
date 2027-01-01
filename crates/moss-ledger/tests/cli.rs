//! Runs the built program the way build scripts do.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("moss-ledger-cli-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ledger(file: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_moss-ledger"));
    command.arg("--file").arg(file).args(args);
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn records_from_parallel_builds_are_all_kept() {
    let dir = temp_dir("parallel");
    let file = dir.join("ledger.json");
    let children: Vec<_> = (0..24)
        .map(|i| {
            let package = format!("package-{i}");
            ledger(&file, &["record-build", &package, "--system", "make"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let shown = ledger(&file, &["show"]).output().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(value["builds"].as_array().unwrap().len(), 24);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_missing_or_damaged_ledger_is_an_error_and_is_left_alone() {
    let dir = temp_dir("damaged");
    let missing = ledger(&dir.join("typo.json"), &["show"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr(&missing).contains("no ledger at"));

    let file = dir.join("ledger.json");
    std::fs::write(&file, b"{\"schema_version\":1,").unwrap();
    let args = ["record-build", "zlib", "--system", "make"];
    let damaged = ledger(&file, &args).output().unwrap();
    assert_eq!(damaged.status.code(), Some(2));
    assert!(stderr(&damaged).contains("ledger.json"));
    assert_eq!(std::fs::read(&file).unwrap(), b"{\"schema_version\":1,");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_ledger_keeps_the_permissions_it_was_given() {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("mode");
    let file = dir.join("ledger.json");
    let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    let args = ["record-build", "zlib", "--system", "make"];
    assert!(ledger(&file, &args).output().unwrap().status.success());
    assert_eq!(mode(), 0o600, "a new ledger is private");
    std::fs::set_permissions(&file, Permissions::from_mode(0o664)).unwrap();
    assert!(ledger(&file, &args).output().unwrap().status.success());
    assert_eq!(mode(), 0o664);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_linked_ledger_stays_a_link() {
    let dir = temp_dir("link");
    let (real, link) = (dir.join("real.json"), dir.join("link.json"));
    assert!(ledger(&real, &["init"]).output().unwrap().status.success());
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let args = ["record-build", "zlib", "--system", "make"];
    assert!(ledger(&link, &args).output().unwrap().status.success());
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(std::fs::read_to_string(&real).unwrap().contains("zlib"));
    std::fs::remove_dir_all(dir).unwrap();
}
