//! Black-box tests for the scheduler: fake-clock ticks and catch-up.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn fresh(test: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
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
        .env_remove("TIDE_QUEUE_CAP")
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

fn ok(data: &Path, args: &[&str]) -> String {
    let out = dev(data, args);
    assert!(out.status.success(), "tide dev {args:?}: {}", text(&out));
    text(&out)
}

fn create_job(data: &Path) {
    ok(
        data,
        &[
            "create-job",
            "game",
            "--repo",
            "file:///nonexistent/repo.git",
        ],
    );
}

#[test]
fn a_due_scheduled_job_enqueues_one_run_and_advances_to_the_next_time() {
    let root = fresh("scheduler_due");
    let data = root.join("data");
    create_job(&data);
    ok(
        &data,
        &[
            "set-schedule",
            "game",
            "0 3 * * *",
            "--at",
            "2026-01-01T00:00:00Z",
        ],
    );

    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-01T03:00:00Z"]);
    assert!(out.contains("queued scheduled run #1 of game"), "{out}");

    // A second tick at the same instant does not fire again.
    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-01T03:00:00Z"]);
    assert!(!out.contains("queued"), "{out}");
    let runs = ok(&data, &["list-runs", "game"]);
    assert_eq!(
        runs.lines()
            .filter(|line| line.contains("schedule"))
            .count(),
        1,
        "{runs}"
    );

    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-02T03:00:00Z"]);
    assert!(out.contains("queued scheduled run #2 of game"), "{out}");
}

fn schedule(data: &Path, path: &str, cron: &str, at: &str, catch_up: Option<&str>) {
    let mut args = vec!["set-schedule", path, cron, "--at", at];
    if let Some(value) = catch_up {
        args.push("--catch-up");
        args.push(value);
    }
    ok(data, &args);
}

#[test]
fn missed_triggers_are_skipped_silently_or_caught_up_once() {
    let root = fresh("scheduler_missed");
    let data = root.join("data");
    create_job(&data);
    ok(
        &data,
        &["create-job", "eager", "--repo", "file:///nonexistent"],
    );
    schedule(&data, "game", "0 3 * * *", "2026-01-01T00:00:00Z", None);
    schedule(
        &data,
        "eager",
        "0 3 * * *",
        "2026-01-01T00:00:00Z",
        Some("true"),
    );

    // Two days pass while the daemon is down; startup runs once.
    let out = ok(
        &data,
        &[
            "scheduler-tick",
            "--at",
            "2026-01-03T12:00:00Z",
            "--startup",
        ],
    );
    assert!(
        out.contains("missed scheduled run of game (catch-up off)"),
        "{out}"
    );
    assert!(out.contains("queued scheduled run #1 of eager"), "{out}");
    let quiet = ok(&data, &["list-runs", "game"]);
    assert_eq!(quiet.trim(), "", "{quiet}");
    let eager = ok(&data, &["list-runs", "eager"]);
    assert_eq!(eager.lines().count(), 1, "{eager}");

    // A live tick at the next due time still runs normally for both.
    let next = "2026-01-04T03:00:00Z";
    let out = ok(&data, &["scheduler-tick", "--at", next]);
    assert!(out.contains("queued scheduled run #1 of game"), "{out}");
    assert!(out.contains("queued scheduled run #2 of eager"), "{out}");
}

#[test]
fn a_missed_catch_up_run_still_respects_the_queue_cap() {
    let root = fresh("scheduler_catch_up_cap");
    let data = root.join("data");
    ok(
        &data,
        &[
            "create-job",
            "eager",
            "--repo",
            "file:///nonexistent",
            "--queue-cap",
            "1",
        ],
    );
    schedule(
        &data,
        "eager",
        "0 3 * * *",
        "2026-01-01T00:00:00Z",
        Some("true"),
    );
    ok(&data, &["run", "eager", "--scheduled"]);

    let out = ok(
        &data,
        &[
            "scheduler-tick",
            "--at",
            "2026-01-02T12:00:00Z",
            "--startup",
        ],
    );
    assert!(
        out.contains("skipped scheduled run #2 of eager: queue full"),
        "{out}"
    );
    let runs = ok(&data, &["list-runs", "eager"]);
    assert!(runs.contains("queue is full"), "{runs}");
}

#[test]
fn legacy_schedules_start_from_now_without_catch_up_and_invalid_ones_are_ignored() {
    let root = fresh("scheduler_legacy");
    let data = root.join("data");
    create_job(&data);
    ok(
        &data,
        &["create-job", "later", "--repo", "file:///nonexistent"],
    );
    schedule(
        &data,
        "game",
        "0 3 * * *",
        "2026-01-01T00:00:00Z",
        Some("true"),
    );
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool =
            sqlx::SqlitePool::connect(&format!("sqlite:{}", data.join("tideci.db").display()))
                .await
                .unwrap();
        sqlx::query("UPDATE jobs SET next_due_at = NULL")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE jobs SET schedule = 'not a cron', next_due_at = 0 WHERE name = 'later'",
        )
        .execute(&pool)
        .await
        .unwrap();
    });

    let out = ok(
        &data,
        &[
            "scheduler-tick",
            "--at",
            "2026-01-03T12:00:00Z",
            "--startup",
        ],
    );
    assert!(!out.contains("queued"), "{out}");
    assert!(!out.contains("later"), "{out}");
    assert_eq!(ok(&data, &["list-runs", "later"]).trim(), "");
    assert_eq!(ok(&data, &["list-runs", "game"]).trim(), "");

    // The valid legacy schedule is live again from the next occurrence on.
    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-04T03:00:00Z"]);
    assert!(out.contains("queued scheduled run #1 of game"), "{out}");
    assert_eq!(ok(&data, &["list-runs", "later"]).trim(), "");
}

struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        // SAFETY: the pid belongs to the child this struct owns.
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let _ = self.0.wait();
    }
}

fn start_daemon(data: &Path) -> Daemon {
    let child = Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("serve")
        .env("TIDE_LISTEN", "localhost:0")
        .env("TIDE_DATA_DIR", data)
        .spawn()
        .expect("failed to start tide serve");
    Daemon(child)
}

fn repo_with(root: &Path, lua: &str) -> String {
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("tide.lua"), lua).unwrap();
    let git = |dir: &Path, args: &[&str]| {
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
    };
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "tide.lua"]);
    git(&work, &["commit", "-q", "-m", "job"]);
    let bare = root.join("repo.git");
    git(root, &["clone", "-q", "--bare", "work", "repo.git"]);
    format!("file://{}", bare.display())
}

fn passing_repo(root: &Path) -> String {
    repo_with(
        root,
        "return { steps = { { name = \"ok\", run = { \"true\" } } } }\n",
    )
}

#[test]
fn daemon_startup_catches_up_once_and_skips_jobs_with_catch_up_off() {
    let root = fresh("scheduler_daemon_startup");
    let data = root.join("data");
    let url = passing_repo(&root);
    ok(
        &data,
        &["create-job", "eager", "--repo", &url, "--queue-cap", "5"],
    );
    ok(&data, &["create-job", "quiet", "--repo", &url]);
    // Saved in 2020, so the first schedule time is long past by the time the daemon starts.
    schedule(
        &data,
        "eager",
        "0 3 * * *",
        "2020-01-01T00:00:00Z",
        Some("true"),
    );
    schedule(&data, "quiet", "0 3 * * *", "2020-01-01T00:00:00Z", None);

    let daemon = start_daemon(&data);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let runs = text(&dev(&data, &["list-runs", "eager"]));
        if runs.contains("passed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "catch-up run never passed: {runs}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(2));
    let eager = ok(&data, &["list-runs", "eager"]);
    assert_eq!(
        eager.lines().count(),
        1,
        "catch-up ran more than once: {eager}"
    );
    assert_eq!(ok(&data, &["list-runs", "quiet"]).trim(), "");
    drop(daemon);
}

#[test]
fn a_late_live_tick_still_fires_a_due_run_with_catch_up_off() {
    let root = fresh("scheduler_late_live");
    let data = root.join("data");
    create_job(&data);
    ok(
        &data,
        &[
            "set-schedule",
            "game",
            "0 3 * * *",
            "--at",
            "2026-01-01T00:00:00Z",
        ],
    );

    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-01T03:00:10Z"]);
    assert!(out.contains("queued scheduled run #1 of game"), "{out}");
    assert_eq!(ok(&data, &["list-runs", "game"]).lines().count(), 1);
}

#[test]
fn a_late_live_tick_fires_each_occurrence_since_the_last_tick() {
    let root = fresh("scheduler_live_many");
    let data = root.join("data");
    create_job(&data);
    ok(
        &data,
        &[
            "set-schedule",
            "game",
            "* * * * *",
            "--at",
            "2026-01-01T00:00:00Z",
        ],
    );

    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-01T00:04:30Z"]);
    assert!(out.contains("queued scheduled run #4 of game"), "{out}");
    assert_eq!(ok(&data, &["list-runs", "game"]).lines().count(), 4);

    let out = ok(&data, &["scheduler-tick", "--at", "2026-01-01T00:05:00Z"]);
    assert!(out.contains("queued scheduled run #5 of game"), "{out}");
}

#[test]
fn a_bad_global_queue_cap_is_rejected_and_does_not_skip_runs() {
    let root = fresh("scheduler_bad_cap");
    let data = root.join("data");
    create_job(&data);
    schedule(&data, "game", "0 3 * * *", "2026-01-01T00:00:00Z", None);

    let zero = dev_env(
        &data,
        &["scheduler-tick", "--at", "2026-01-01T03:00:00Z"],
        "TIDE_QUEUE_CAP",
        "0",
    );
    assert!(!zero.status.success());
    assert!(text(&zero).contains("at least 1"), "{}", text(&zero));
    let ten = dev_env(
        &data,
        &["scheduler-tick", "--at", "2026-01-01T03:00:00Z"],
        "TIDE_QUEUE_CAP",
        "ten",
    );
    assert!(!ten.status.success());
    assert!(text(&ten).contains("whole number"), "{}", text(&ten));
    assert_eq!(ok(&data, &["list-runs", "game"]).trim(), "");

    let good = dev_env(
        &data,
        &["scheduler-tick", "--at", "2026-01-01T03:00:00Z"],
        "TIDE_QUEUE_CAP",
        "3",
    );
    assert!(good.status.success(), "{}", text(&good));
    assert!(text(&good).contains("queued scheduled run #1 of game"));
}

#[test]
fn a_zero_job_queue_cap_is_refused_when_created() {
    let root = fresh("scheduler_job_cap_zero");
    let data = root.join("data");
    let out = dev(
        &data,
        &[
            "create-job",
            "game",
            "--repo",
            "file:///nonexistent",
            "--queue-cap",
            "0",
        ],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("at least 1"), "{}", text(&out));
}

#[test]
fn serve_refuses_an_invalid_global_queue_cap() {
    let root = fresh("scheduler_serve_bad_cap");
    let data = root.join("data");
    let out = Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("serve")
        .env("TIDE_DATA_DIR", &data)
        .env("TIDE_LISTEN", "localhost:0")
        .env("TIDE_QUEUE_CAP", "0")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("at least 1"), "{}", text(&out));
}

#[test]
fn a_scheduled_job_sees_its_schedule_in_ctx() {
    let root = fresh("scheduler_ctx_schedule");
    let data = root.join("data");
    let url = repo_with(
        &root,
        r#"return { steps = { { name = "show", run = function(ctx)
  log("schedule=" .. tostring(ctx.job.schedule))
end } } }"#,
    );
    ok(&data, &["create-job", "game", "--repo", &url]);
    schedule(
        &data,
        "game",
        "0 3 * * *",
        "2020-01-01T00:00:00Z",
        Some("true"),
    );
    let daemon = start_daemon(&data);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let runs = text(&dev(&data, &["list-runs", "game"]));
        if runs.contains("passed") {
            break;
        }
        assert!(Instant::now() < deadline, "run never passed: {runs}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = fs::read_to_string(data.join("jobs/1/runs/1.log")).unwrap();
    assert!(log.contains("schedule=0 3 * * *"), "{log}");
    drop(daemon);
}
