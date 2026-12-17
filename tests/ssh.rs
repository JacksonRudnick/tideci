//! Black-box tests for tideci's SSH key, its built-in known hosts, and the SSH command job
//! commands get.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn data_dir(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn public_key(data: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("public-key")
        .env("TIDE_DATA_DIR", data)
        .output()
        .expect("failed to run tide public-key")
}

#[test]
fn the_public_key_is_an_ed25519_key_and_a_restart_keeps_it() {
    let data = data_dir("ssh_key");
    let first = public_key(&data);
    assert!(first.status.success());
    let key = String::from_utf8_lossy(&first.stdout).into_owned();
    assert!(key.starts_with("ssh-ed25519 "), "{key}");

    let second = public_key(&data);
    assert_eq!(key, String::from_utf8_lossy(&second.stdout));
}

#[test]
fn the_private_key_is_only_readable_by_its_owner() {
    let data = data_dir("ssh_mode");
    assert!(public_key(&data).status.success());
    let mode = fs::metadata(data.join("ssh/id_ed25519"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn known_hosts_has_github_s_published_keys() {
    let data = data_dir("ssh_known_hosts");
    assert!(public_key(&data).status.success());
    let known = fs::read_to_string(data.join("ssh/known_hosts")).unwrap();
    assert!(
        known.contains("github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5"),
        "{known}"
    );
    assert!(known.contains("github.com ecdsa-sha2-nistp256 "), "{known}");
    assert!(known.contains("github.com ssh-rsa "), "{known}");
}

#[test]
fn job_commands_get_strict_ssh_settings_and_no_agent() {
    let data = data_dir("ssh_env");
    let root = data.parent().unwrap().to_path_buf();
    let work = root.join("ssh_env_work");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).unwrap();
    fs::write(
        work.join("tide.lua"),
        "return { steps = { { name = \"env\", run = { \"sh\", \"-c\", \"echo \\\"$GIT_SSH_COMMAND\\\"\" } } } }\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(&work)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "tide.lua"]);
    git(&["commit", "-q", "-m", "job"]);
    let bare = root.join("ssh_env_repo.git");
    let _ = fs::remove_dir_all(&bare);
    git(&["clone", "-q", "--bare", ".", &bare.display().to_string()]);

    let tide = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tide"))
            .args(args)
            .env("TIDE_DATA_DIR", &data)
            .output()
            .unwrap()
    };
    assert!(
        tide(&[
            "dev",
            "create-job",
            "game",
            "--repo",
            &format!("file://{}", bare.display())
        ])
        .status
        .success()
    );
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("serve")
        .env("TIDE_LISTEN", "localhost:0")
        .env("TIDE_DATA_DIR", &data)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !data.join("ssh/known_hosts").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(tide(&["dev", "run", "game"]).status.success());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let listing =
            String::from_utf8_lossy(&tide(&["dev", "list-runs", "game"]).stdout).into_owned();
        if listing.contains(" passed ") || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // SAFETY: the pid belongs to the daemon this test started.
    unsafe {
        libc::kill(daemon.id() as i32, libc::SIGTERM);
    }
    let _ = daemon.wait();

    let log = fs::read_to_string(data.join("jobs/1/runs/1.log")).unwrap();
    assert!(log.contains("StrictHostKeyChecking=yes"), "{log}");
    assert!(log.contains("IdentityAgent=none"), "{log}");
    assert!(log.contains("IdentitiesOnly=yes"), "{log}");
    assert!(log.contains("-F /dev/null"), "{log}");
}
