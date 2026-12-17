//! Black-box tests for `tide serve` startup and `tide dev`. Each test gets its own data folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

fn data_dir(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn dev(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("dev")
        .args(args)
        .env("TIDE_DATA_DIR", data)
        .output()
        .expect("failed to run tide dev")
}

fn create(data: &Path, path: &str) -> Output {
    dev(data, &["create-job", path, "--repo", "file:///repo.git"])
}

fn list(data: &Path) -> String {
    let out = dev(data, &["list-jobs"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn serve_on_an_empty_folder_creates_the_layout_and_database() {
    let data = data_dir("serve_layout");
    let mut child = Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("serve")
        .env("TIDE_LISTEN", "localhost:0")
        .env("TIDE_DATA_DIR", &data)
        .spawn()
        .expect("failed to start tide serve");

    let deadline = Instant::now() + Duration::from_secs(20);
    while !data.join("tideci.db").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(data.join("tideci.db").exists());
    assert!(data.join("jobs").is_dir());
    assert!(data.join("ssh").is_dir());

    // SIGTERM is a clean stop, so the daemon exits with success.
    // SAFETY: the pid belongs to the child we just started.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let status = child.wait().expect("tide serve did not exit");
    assert!(status.success());
}

#[test]
fn create_job_makes_missing_folders_and_a_job_folder_named_by_id() {
    let data = data_dir("create_nested");
    assert!(create(&data, "sites/blog/game").status.success());
    assert!(data.join("jobs").join("1").is_dir());
    assert_eq!(
        list(&data),
        "sites/\n  blog/\n    game  (main tide.lua file:///repo.git)\n"
    );
}

#[test]
fn a_duplicate_job_name_in_the_same_folder_is_refused() {
    let data = data_dir("duplicate_job");
    assert!(create(&data, "sites/game").status.success());
    let out = create(&data, "sites/game");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));
}

#[test]
fn a_job_cannot_share_a_name_with_a_folder_at_the_same_level() {
    let data = data_dir("folder_clash");
    assert!(create(&data, "sites/blog/game").status.success());
    let out = create(&data, "sites/blog");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("a folder named `blog`"));
}

#[test]
fn a_folder_cannot_be_used_under_a_job() {
    let data = data_dir("job_as_folder");
    assert!(create(&data, "build").status.success());
    let out = create(&data, "build/x");
    assert!(!out.status.success());
}

#[test]
fn the_tree_is_the_same_after_a_restart() {
    let data = data_dir("tree_restart");
    assert!(create(&data, "sites/blog/game").status.success());
    assert!(create(&data, "build").status.success());
    let before = list(&data);
    let after = list(&data);
    assert_eq!(before, after);
    assert!(before.starts_with("build  "));
}
