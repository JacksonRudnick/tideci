//! Black-box tests for the queue: the concurrency limit, the scheduled queue cap, and where each
//! cap setting comes from.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::thread;
use std::time::{Duration, Instant};

struct Daemon(Child);

impl Daemon {
    fn start(data: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_tide"))
            .arg("serve")
            .env("TIDE_LISTEN", "localhost:0")
            .env("TIDE_DATA_DIR", data)
            .spawn()
            .expect("failed to start tide serve");
        let daemon = Daemon(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !data.join("tideci.db").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        daemon
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // SAFETY: the pid belongs to the child this struct owns.
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let _ = self.0.wait();
    }
}

fn fresh(test: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

/// A bare repo with a `tide.lua` that sleeps for `secs`. Returns its `file://` URL.
fn sleepy_repo(root: &Path, secs: u32) -> String {
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let job = format!(
        "return {{ steps = {{ {{ name = \"sleep\", run = {{ \"sh\", \"-c\", \"sleep {secs}\" }} }} }} }}\n"
    );
    fs::write(work.join("tide.lua"), job).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "tide.lua"]);
    git(&work, &["commit", "-q", "-m", "job"]);
    let bare = root.join("repo.git");
    git(root, &["clone", "-q", "--bare", "work", "repo.git"]);
    format!("file://{}", bare.display())
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

fn dev(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("dev")
        .args(args)
        .env("TIDE_DATA_DIR", data)
        .env_remove("TIDE_QUEUE_CAP")
        .output()
        .unwrap()
}

fn dev_env(data: &Path, args: &[&str], key: &str, value: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("dev")
        .args(args)
        .env("TIDE_DATA_DIR", data)
        .env(key, value)
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn status_of(data: &Path, path: &str, number: i64) -> String {
    let listing = text(&dev(data, &["list-runs", path]));
    listing
        .lines()
        .find(|line| line.starts_with(&format!("#{number} ")))
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
        .to_string()
}

#[test]
fn no_more_runs_than_the_limit_run_at_once() {
    let root = fresh("queue_limit");
    let url = sleepy_repo(&root, 1);
    let data = root.join("data");
    let jobs: Vec<String> = (1..=5).map(|i| format!("job{i}")).collect();
    for job in &jobs {
        assert!(
            dev(&data, &["create-job", job, "--repo", &url])
                .status
                .success()
        );
    }
    assert!(dev(&data, &["set", "max_concurrent", "2"]).status.success());
    for job in &jobs {
        assert!(dev(&data, &["run", job]).status.success());
    }
    let daemon = Daemon::start(&data);

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let statuses: Vec<String> = jobs.iter().map(|job| status_of(&data, job, 1)).collect();
        let running = statuses.iter().filter(|s| s == &"running").count();
        assert!(running <= 2, "{statuses:?}");
        if statuses.iter().all(|s| s == "passed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "runs did not finish: {statuses:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
    drop(daemon);
}

#[test]
fn a_changed_limit_applies_without_a_restart() {
    let root = fresh("queue_live_limit");
    let url = sleepy_repo(&root, 1);
    let data = root.join("data");
    let jobs: Vec<String> = (1..=3).map(|i| format!("job{i}")).collect();
    for job in &jobs {
        assert!(
            dev(&data, &["create-job", job, "--repo", &url])
                .status
                .success()
        );
    }
    let daemon = Daemon::start(&data);
    assert!(dev(&data, &["set", "max_concurrent", "1"]).status.success());
    for job in &jobs {
        assert!(dev(&data, &["run", job]).status.success());
    }

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let statuses: Vec<String> = jobs.iter().map(|job| status_of(&data, job, 1)).collect();
        let running = statuses.iter().filter(|s| s == &"running").count();
        assert!(running <= 1, "{statuses:?}");
        if statuses.iter().all(|s| s == "passed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "runs did not finish: {statuses:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
    drop(daemon);
}

#[test]
fn scheduled_triggers_over_the_cap_are_skipped_and_manual_runs_still_queue() {
    let root = fresh("queue_cap");
    let url = sleepy_repo(&root, 1);
    let data = root.join("data");
    assert!(
        dev(
            &data,
            &["create-job", "game", "--repo", &url, "--queue-cap", "2"]
        )
        .status
        .success()
    );
    assert!(text(&dev(&data, &["run", "game", "--scheduled"])).contains("queued scheduled run #1"));
    assert!(text(&dev(&data, &["run", "game", "--scheduled"])).contains("queued scheduled run #2"));
    let third = text(&dev(&data, &["run", "game", "--scheduled"]));
    assert!(third.contains("skipped scheduled run #3"), "{third}");
    assert!(text(&dev(&data, &["list-runs", "game"])).contains("queue is full"));

    assert!(text(&dev(&data, &["run", "game"])).contains("queued run #4"));
}

#[test]
fn the_per_job_cap_beats_the_global_one_and_the_env_var_beats_the_file() {
    let root = fresh("queue_cap_sources");
    let url = sleepy_repo(&root, 1);
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "plain", "--repo", &url])
            .status
            .success()
    );
    assert!(
        dev(
            &data,
            &["create-job", "tight", "--repo", &url, "--queue-cap", "1"]
        )
        .status
        .success()
    );

    // The global cap comes from the env var here, and it applies to a job without its own cap.
    let out = dev_env(
        &data,
        &["run", "plain", "--scheduled"],
        "TIDE_QUEUE_CAP",
        "1",
    );
    assert!(text(&out).contains("queued scheduled run #1"));
    let out = dev_env(
        &data,
        &["run", "plain", "--scheduled"],
        "TIDE_QUEUE_CAP",
        "1",
    );
    assert!(text(&out).contains("skipped"), "{}", text(&out));

    // The per-job cap of 1 beats a global cap of 5.
    let out = dev_env(
        &data,
        &["run", "tight", "--scheduled"],
        "TIDE_QUEUE_CAP",
        "5",
    );
    assert!(text(&out).contains("queued scheduled run #1"));
    let out = dev_env(
        &data,
        &["run", "tight", "--scheduled"],
        "TIDE_QUEUE_CAP",
        "5",
    );
    assert!(text(&out).contains("skipped"), "{}", text(&out));

    // The env var beats tideci.toml: the file says 1, the env var says 3.
    fs::write(data.join("tideci.toml"), "queue_cap = 1\n").unwrap();
    assert!(
        dev(&data, &["create-job", "from_file", "--repo", &url])
            .status
            .success()
    );
    let out = dev_env(
        &data,
        &["run", "from_file", "--scheduled"],
        "TIDE_QUEUE_CAP",
        "3",
    );
    assert!(text(&out).contains("queued scheduled run #1"));
    let out = dev_env(
        &data,
        &["run", "from_file", "--scheduled"],
        "TIDE_QUEUE_CAP",
        "3",
    );
    assert!(
        text(&out).contains("queued scheduled run #2"),
        "{}",
        text(&out)
    );
}

#[test]
fn queued_runs_of_other_jobs_stay_queued_after_sigterm() {
    let root = fresh("sigterm_other_jobs");
    let repo = sleepy_repo(&root, 233);
    let data = root.join("data");
    for job in ["game", "other", "third"] {
        assert!(
            dev(&data, &["create-job", job, "--repo", &repo])
                .status
                .success()
        );
    }
    assert!(dev(&data, &["set", "max_concurrent", "1"]).status.success());
    let mut daemon = Daemon::start(&data);
    assert!(dev(&data, &["run", "game"]).status.success());
    let deadline = Instant::now() + Duration::from_secs(20);
    while status_of(&data, "game", 1) != "running" {
        assert!(Instant::now() < deadline, "game never started");
        thread::sleep(Duration::from_millis(100));
    }
    assert!(dev(&data, &["run", "other"]).status.success());
    assert!(dev(&data, &["run", "third"]).status.success());

    // SAFETY: the pid belongs to the child this test owns.
    unsafe {
        libc::kill(daemon.0.id() as i32, libc::SIGTERM);
    }
    daemon.0.wait().unwrap();
    assert_eq!(status_of(&data, "other", 1), "queued");
    assert_eq!(status_of(&data, "third", 1), "queued");
}

#[test]
fn runs_of_one_job_never_overlap_and_run_in_number_order() {
    let root = fresh("one_job_order");
    let repo = sleepy_repo(&root, 1);
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &repo])
            .status
            .success()
    );
    assert!(dev(&data, &["set", "max_concurrent", "3"]).status.success());
    for _ in 0..3 {
        assert!(dev(&data, &["run", "game"]).status.success());
    }
    let _daemon = Daemon::start(&data);

    let deadline = Instant::now() + Duration::from_secs(60);
    while (1..=3).any(|number| status_of(&data, "game", number) != "passed") {
        assert!(Instant::now() < deadline, "runs did not all pass");
        thread::sleep(Duration::from_millis(200));
    }
    // Each run's `started` and `finished` times, oldest run first. ISO times sort as text.
    let listing = text(&dev(&data, &["list-runs", "game"]));
    let spans: Vec<(String, String)> = listing
        .lines()
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let after = |key: &str| {
                let at = words.iter().position(|word| *word == key).unwrap();
                words[at + 1].to_string()
            };
            (after("started"), after("finished"))
        })
        .collect();
    assert_eq!(spans.len(), 3, "{listing}");
    for pair in spans.windows(2) {
        assert!(
            pair[0].1 <= pair[1].0,
            "runs overlap or run out of order: {spans:?}"
        );
    }
}
