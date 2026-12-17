//! Black-box tests for `tide serve` running queued runs, using a local bare git repo for the job
//! file. Each test gets its own data folder and repo.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::thread;
use std::time::{Duration, Instant};

/// A `tide serve` that is stopped with SIGTERM when it goes out of scope.
struct Daemon(Child);

impl Daemon {
    fn start(data: &Path) -> Self {
        Self::start_with(data, |command| command)
    }

    /// Like `start`, but with `HOME` set, to show what the daemon's environment can change.
    fn start_with_home(data: &Path, home: &Path) -> Self {
        Self::start_with(data, |command| command.env("HOME", home))
    }

    fn start_with(data: &Path, configure: impl FnOnce(&mut Command) -> &mut Command) -> Self {
        let child = configure(
            Command::new(env!("CARGO_BIN_EXE_tide"))
                .arg("serve")
                .env("TIDE_LISTEN", "localhost:0")
                .env("TIDE_DATA_DIR", data),
        )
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

/// A fresh folder for one test, with a bare repo whose `tide.lua` is `job`. Returns the repo's
/// `file://` URL and the folder holding it.
fn setup(test: &str, job: &str) -> (PathBuf, String) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&root);
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("tide.lua"), job).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "tide.lua"]);
    git(&work, &["commit", "-q", "-m", "job"]);
    let bare = root.join("repo.git");
    git(&root, &["clone", "-q", "--bare", "work", "repo.git"]);
    // Filters only apply when the server allows them, as GitHub does.
    git(
        &bare_path(&root),
        &["config", "uploadpack.allowFilter", "true"],
    );
    (root.clone(), format!("file://{}", bare.display()))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .expect("failed to run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn dev(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("dev")
        .args(args)
        .env("TIDE_DATA_DIR", data)
        .output()
        .expect("failed to run tide dev")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Queues a run of `path`, returning its number.
fn queue(data: &Path, path: &str) -> i64 {
    let out = dev(data, &["run", path]);
    assert!(out.status.success(), "{}", text(&out));
    let text = text(&out);
    let start = text.find("run #").expect("queue message") + "run #".len();
    text[start..]
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// Waits until run `number` of `path` reaches a final status, then returns its `list-runs` line.
fn wait_for_run(data: &Path, path: &str, number: i64) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let out = dev(data, &["list-runs", path]);
        let listing = text(&out);
        let line = listing
            .lines()
            .find(|line| line.starts_with(&format!("#{number} ")))
            .unwrap_or("")
            .to_string();
        let finished = [
            "passed",
            "failed",
            "config_error",
            "cancelled",
            "timed_out",
            "interrupted",
        ]
        .iter()
        .any(|status| line.contains(&format!(" {status} ")));
        if finished {
            return line;
        }
        assert!(
            Instant::now() < deadline,
            "run #{number} did not finish: {listing}"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

fn run_log(data: &Path, job_id: i64, number: i64) -> String {
    fs::read_to_string(
        data.join("jobs")
            .join(job_id.to_string())
            .join("runs")
            .join(format!("{number}.log")),
    )
    .unwrap_or_default()
}

#[test]
fn a_queued_run_is_picked_up_and_passes() {
    let (root, url) = setup(
        "tracer_passes",
        r#"return {
  steps = {
    { name = "hello", run = function(ctx)
        log("job " .. ctx.job.name .. " run " .. ctx.run_number .. " id " .. ctx.run_id)
        log("commit " .. ctx.git.commit)
      end },
  },
}"#,
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "sites/game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let number = queue(&data, "sites/game");
    let line = wait_for_run(&data, "sites/game", number);
    assert!(line.contains(" passed "), "{line}");

    let log = run_log(&data, 1, number);
    let lines: Vec<&str> = log.lines().collect();
    assert!(
        lines[0].starts_with("0001 20"),
        "numbered and timestamped: {log}"
    );
    assert!(log.contains("job game run 1 id 1"), "{log}");
    assert!(log.contains("commit "), "{log}");
    assert!(log.contains("status: passed"), "{log}");
    drop(daemon);
}

#[test]
fn an_invalid_log_limit_reports_the_setting_error() {
    let (root, url) = setup(
        "invalid_log_limit",
        r#"return { steps = { { name = "hello", run = { "sh", "-c", "true" } } } }"#,
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "output", "--repo", &url])
            .status
            .success()
    );
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool =
            sqlx::SqlitePool::connect(&format!("sqlite:{}", data.join("tideci.db").display()))
                .await
                .unwrap();
        sqlx::query("INSERT INTO settings (key, value) VALUES ('max_log_mb', '0')")
            .execute(&pool)
            .await
            .unwrap();
    });
    let daemon = Daemon::start(&data);
    let number = queue(&data, "output");
    assert!(wait_for_run(&data, "output", number).contains(" failed "));
    let shown = text(&dev(&data, &["show-run", "output", "1"]));
    assert!(
        shown.contains("max_log_mb must be between 1 and 1024"),
        "{shown}"
    );
    assert!(!shown.contains("cannot create the run log"), "{shown}");
    drop(daemon);
}

#[test]
fn configured_log_limit_is_enforced_while_the_process_finishes() {
    let (root, url) = setup(
        "configured_log_limit",
        r#"return { steps = { { name = "output", run = { "sh", "-c", "yes 12345678901234567890123456789012345678901234567890 | head -n 30000" } } } }"#,
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "output", "--repo", &url])
            .status
            .success()
    );
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool =
            sqlx::SqlitePool::connect(&format!("sqlite:{}", data.join("tideci.db").display()))
                .await
                .unwrap();
        sqlx::query("INSERT INTO settings (key, value) VALUES ('max_log_mb', '1')")
            .execute(&pool)
            .await
            .unwrap();
    });
    let daemon = Daemon::start(&data);
    let number = queue(&data, "output");
    assert!(wait_for_run(&data, "output", number).contains(" passed "));
    let log = run_log(&data, 1, number);
    assert!(
        log.contains("log truncated"),
        "the configured cap must be enforced"
    );
    assert!(log.len() < 1_100_000, "log exceeded its cap: {}", log.len());
    drop(daemon);
}

#[test]
fn the_workspace_persists_between_runs_and_numbers_count_per_job() {
    let (root, url) = setup(
        "tracer_workspace",
        r#"return {
  steps = {
    { name = "write", run = { "sh", "-c", "echo x >> marker.txt" } },
    { name = "check", run = { "sh", "-c", "test -f marker.txt && cat marker.txt" } },
  },
}"#,
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "one", "--repo", &url])
            .status
            .success()
    );
    assert!(
        dev(&data, &["create-job", "two", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let first = queue(&data, "one");
    let second = queue(&data, "one");
    let other = queue(&data, "two");
    wait_for_run(&data, "one", first);
    wait_for_run(&data, "one", second);
    wait_for_run(&data, "two", other);

    assert_eq!((first, second, other), (1, 2, 1));
    let marker = fs::read_to_string(data.join("jobs/1/workspace/marker.txt")).unwrap();
    assert_eq!(
        marker.lines().count(),
        2,
        "the workspace survives the first run"
    );
    drop(daemon);
}

#[test]
fn a_failing_step_is_recorded_on_the_run_and_its_steps() {
    let (root, url) = setup(
        "tracer_fails",
        r#"return {
  steps = {
    { name = "fine", run = { "true" } },
    { name = "broken", run = { "false" } },
    { name = "never", run = { "true" } },
  },
}"#,
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" failed "), "{line}");
    assert!(line.contains("failed step `broken`"), "{line}");

    let shown = text(&dev(&data, &["show-run", "game", &number.to_string()]));
    assert!(shown.contains("1. fine passed"), "{shown}");
    assert!(shown.contains("2. broken failed"), "{shown}");
    assert!(!shown.contains("never"), "{shown}");
    drop(daemon);
}

#[test]
fn a_broken_job_file_is_a_config_error_with_the_errors_in_the_log() {
    let (root, url) = setup("tracer_config", "return { steps = { { name = \"a\" } } }\n");
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" config_error "), "{line}");
    let log = run_log(&data, 1, number);
    assert!(
        log.contains("steps[1] (a): run must be a function"),
        "{log}"
    );
    drop(daemon);
}

#[test]
fn a_missing_required_param_fails_and_names_it() {
    let (root, url) = setup(
        "tracer_required",
        "return { params = { api_key = required() }, steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" failed "), "{line}");
    assert!(line.contains("missing required param `api_key`"), "{line}");
    drop(daemon);
}

fn bare_path(root: &Path) -> PathBuf {
    root.join("repo.git")
}

/// Commits `content` to `file` in the work repo, pushes it, and returns the new commit.
fn push(root: &Path, file: &str, content: &[u8]) -> String {
    let work = root.join("work");
    fs::write(work.join(file), content).unwrap();
    git(&work, &["add", file]);
    git(&work, &["commit", "-q", "-m", file]);
    git(
        &work,
        &["push", "-q", &bare_path(root).display().to_string(), "main"],
    );
    head(root)
}

fn head(root: &Path) -> String {
    git(&root.join("work"), &["rev-parse", "HEAD"])
        .trim()
        .to_string()
}

/// Makes the repo unreachable, as if it were moved or deleted.
fn repo_away(root: &Path) {
    fs::rename(bare_path(root), root.join("repo.away")).unwrap();
}

fn log_of(data: &Path, job_id: i64, number: i64) -> String {
    run_log(data, job_id, number)
}

#[test]
fn the_job_clone_does_not_download_unrelated_blobs() {
    let (root, url) = setup(
        "partial_clone",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    push(&root, "big.bin", &noise(2 * 1024 * 1024));
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    assert!(wait_for_run(&data, "game", number).contains(" passed "));
    let cache = data.join("jobs/1/.gitcache");
    let work = root.join("work");
    // The job file's blob is fetched, so the check below can tell a download from none.
    assert!(has_object(
        &cache,
        &git(&work, &["hash-object", "tide.lua"])
    ));
    assert!(!has_object(
        &cache,
        &git(&work, &["hash-object", "big.bin"])
    ));
    drop(daemon);
}

/// Whether the git repo at `dir` holds `object`. Lazy fetching is off, or the check would fetch it.
fn has_object(dir: &Path, object: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "-e", object.trim()])
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .unwrap()
        .status
        .success()
}

/// Pseudo-random bytes, which compress poorly, so the object store shows what was downloaded.
fn noise(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[test]
fn a_file_unchanged_by_a_push_makes_no_new_version_and_a_change_does() {
    let (root, url) = setup(
        "versions",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let first = queue(&data, "game");
    wait_for_run(&data, "game", first);
    push(&root, "README", b"unrelated\n");
    let second = queue(&data, "game");
    wait_for_run(&data, "game", second);
    assert_eq!(
        text(&dev(&data, &["list-versions", "game"]))
            .lines()
            .count(),
        1
    );

    push(
        &root,
        "tide.lua",
        b"return { steps = { { name = \"changed\", run = { \"true\" } } } }\n",
    );
    let third = queue(&data, "game");
    wait_for_run(&data, "game", third);
    assert_eq!(
        text(&dev(&data, &["list-versions", "game"]))
            .lines()
            .count(),
        2
    );
    assert!(
        fs::read_to_string(data.join("jobs/1/job.lua"))
            .unwrap()
            .contains("changed")
    );
    drop(daemon);
}

#[test]
fn a_pinned_job_ignores_newer_commits() {
    let (root, url) = setup(
        "pinned",
        "return { steps = { { name = \"a\", run = function(ctx) log(ctx.git.commit) end } } }\n",
    );
    let pin = head(&root);
    let data = root.join("data");
    assert!(
        dev(
            &data,
            &["create-job", "game", "--repo", &url, "--pin", &pin]
        )
        .status
        .success()
    );
    push(&root, "tide.lua", b"return { steps = { { name = \"newer\", run = function(ctx) log(ctx.git.commit) end } } }\n");
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    assert!(wait_for_run(&data, "game", number).contains(" passed "));
    assert!(log_of(&data, 1, number).contains(&pin));
    assert!(
        !fs::read_to_string(data.join("jobs/1/job.lua"))
            .unwrap()
            .contains("newer")
    );
    drop(daemon);
}

#[test]
fn a_one_off_version_runs_once_and_the_next_run_goes_back_to_the_newest() {
    let (root, url) = setup(
        "one_off",
        "return { steps = { { name = \"a\", run = function(ctx) log(ctx.git.commit) end } } }\n",
    );
    let old = head(&root);
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let newest = push(
        &root,
        "tide.lua",
        b"return { steps = { { name = \"b\", run = function(ctx) log(ctx.git.commit) end } } }\n",
    );
    let daemon = Daemon::start(&data);

    let one_off = text(&dev(&data, &["run", "game", "--version", &old]));
    assert!(one_off.contains("queued run #1"), "{one_off}");
    wait_for_run(&data, "game", 1);
    assert!(log_of(&data, 1, 1).contains(&old));

    let next = queue(&data, "game");
    wait_for_run(&data, "game", next);
    assert!(log_of(&data, 1, next).contains(&newest));
    drop(daemon);
}

#[test]
fn a_failed_fetch_runs_the_saved_copy_with_a_warning() {
    let (root, url) = setup(
        "fallback",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);
    let first = queue(&data, "game");
    wait_for_run(&data, "game", first);

    repo_away(&root);
    let second = queue(&data, "game");
    let line = wait_for_run(&data, "game", second);
    assert!(line.contains(" passed "), "{line}");
    assert!(line.contains("warning: fetch failed"), "{line}");
    let log = log_of(&data, 1, second);
    assert!(
        log.lines()
            .next()
            .unwrap()
            .contains("fetch failed, using the saved copy"),
        "{log}"
    );
    drop(daemon);
}

#[test]
fn a_pinned_job_with_no_saved_copy_fails_and_names_the_commit() {
    let (root, url) = setup(
        "pinned_missing",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let pin = head(&root);
    let data = root.join("data");
    assert!(
        dev(
            &data,
            &["create-job", "game", "--repo", &url, "--pin", &pin]
        )
        .status
        .success()
    );
    repo_away(&root);
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" failed "), "{line}");
    assert!(
        line.contains(&format!("saved copy of commit {pin}")),
        "{line}"
    );
    drop(daemon);
}

#[test]
fn a_never_fetched_job_fails_clearly_when_its_repo_is_gone() {
    let (root, url) = setup(
        "never_fetched",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    repo_away(&root);
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" failed "), "{line}");
    assert!(
        line.contains("there is no saved copy of the job file"),
        "{line}"
    );
    drop(daemon);
}

/// Creates a job from a repo whose `tide.lua` is `job`, with extra `create-job` arguments, and
/// returns the data folder and the daemon's handle.
fn job_with(test: &str, job: &str, extra: &[&str]) -> (PathBuf, Daemon) {
    let (root, url) = setup(test, job);
    let data = root.join("data");
    let mut args = vec!["create-job", "game", "--repo", &url];
    args.extend_from_slice(extra);
    assert!(
        dev(&data, &args).status.success(),
        "{}",
        text(&dev(&data, &args))
    );
    let daemon = Daemon::start(&data);
    (data, daemon)
}

#[test]
fn a_saved_override_beats_the_default_and_a_run_value_beats_the_override() {
    let job = "return { params = { greeting = \"default\" }, steps = { { name = \"a\", run = function(ctx) log(ctx.params.greeting) end } } }\n";
    let (data, daemon) = job_with("layers", job, &["--param", "greeting=saved"]);

    let plain = queue(&data, "game");
    wait_for_run(&data, "game", plain);
    assert!(log_of(&data, 1, plain).contains("saved"));

    let once = text(&dev(&data, &["run", "game", "--param", "greeting=once"]));
    let once: i64 = once
        .split("queued run #")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    wait_for_run(&data, "game", once);
    let log = log_of(&data, 1, once);
    assert!(log.contains("once") && !log.contains("saved"), "{log}");
    drop(daemon);
}

#[test]
fn job_env_reaches_every_command_and_can_override_a_default() {
    let job = "return { steps = { { name = \"env\", run = { \"sh\", \"-c\", \"echo $FOO $GIT_SSH_COMMAND\" } } } }\n";
    let (data, daemon) = job_with(
        "job_env",
        job,
        &["--env", "FOO=bar", "--env", "GIT_SSH_COMMAND=mine"],
    );

    let number = queue(&data, "game");
    wait_for_run(&data, "game", number);
    let log = log_of(&data, 1, number);
    assert!(log.contains("bar mine"), "{log}");
    drop(daemon);
}

#[test]
fn secret_values_are_masked_in_the_log_and_on_the_run() {
    let job = "return { params = { token = required() }, steps = { { name = \"echo\", run = function(ctx) log(ctx.params.token) end }, { name = \"env\", run = { \"sh\", \"-c\", \"echo $API\" } } } }\n";
    let (data, daemon) = job_with(
        "secrets",
        job,
        &[
            "--secret-param",
            "token=s3cr3t",
            "--secret-env",
            "API=topsecret",
        ],
    );

    let number = queue(&data, "game");
    assert!(wait_for_run(&data, "game", number).contains(" passed "));
    let log = log_of(&data, 1, number);
    assert!(
        !log.contains("s3cr3t") && !log.contains("topsecret"),
        "{log}"
    );
    assert!(log.contains("***"), "{log}");
    let shown = text(&dev(&data, &["show-run", "game", &number.to_string()]));
    assert!(shown.contains("param token=***"), "{shown}");
    drop(daemon);
}

#[test]
fn an_override_for_a_removed_param_does_not_break_the_run() {
    let job = "return { steps = { { name = \"a\", run = { \"true\" } } } }\n";
    let (data, daemon) = job_with("orphan", job, &["--param", "gone=1"]);

    let number = queue(&data, "game");
    assert!(wait_for_run(&data, "game", number).contains(" passed "));
    drop(daemon);
}

fn wait_for_status(data: &Path, path: &str, number: i64, status: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let line = text(&dev(data, &["list-runs", path]))
            .lines()
            .find(|line| line.starts_with(&format!("#{number} ")))
            .unwrap_or("")
            .to_string();
        if line.contains(&format!(" {status} ")) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "run #{number} never became {status}: {line}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

const SLEEPER: &str = "return { steps = { { name = \"sleep\", run = { \"sh\", \"-c\", \"sleep 100\" } } }, always = function(ctx) log(\"always \" .. ctx.status) end }\n";

#[test]
fn cancelling_a_queued_run_marks_it_cancelled_and_it_never_starts() {
    let (root, url) = setup("cancel_queued", SLEEPER);
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let number = queue(&data, "game");
    let run_id = number;
    assert!(
        dev(&data, &["cancel", &run_id.to_string()])
            .status
            .success()
    );

    let daemon = Daemon::start(&data);
    wait_for_status(&data, "game", number, "cancelled");
    assert!(
        !data.join("jobs/1/runs/1.log").exists(),
        "a cancelled queued run never starts"
    );
    drop(daemon);
}

#[test]
fn cancelling_a_running_run_ends_it_cancelled_and_always_still_runs() {
    // A duration no other test uses, so the process check below sees only this run.
    let (root, url) = setup("cancel_running", &SLEEPER.replace("sleep 100", "sleep 317"));
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let number = queue(&data, "game");
    wait_for_status(&data, "game", number, "running");
    thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    assert!(
        dev(&data, &["cancel", &number.to_string()])
            .status
            .success()
    );
    wait_for_status(&data, "game", number, "cancelled");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(run_log(&data, 1, number).contains("always cancelled"));
    // The status is written once the job process has exited, and its children are reaped a moment
    // later, so give them a few seconds before calling anything left behind.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = Command::new("pgrep")
            .args(["-f", "sleep 317"])
            .output()
            .unwrap();
        if left.stdout.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "processes left behind: {}",
            String::from_utf8_lossy(&left.stdout)
        );
        thread::sleep(Duration::from_millis(100));
    }
    drop(daemon);
}

#[test]
fn cancelling_one_of_two_runs_leaves_the_other_running() {
    let (root, url) = setup("cancel_one_of_two", SLEEPER);
    let data = root.join("data");
    let quick = "return { steps = { { name = \"quick\", run = { \"sleep\", \"2\" } } } }\n";
    let work = root.join("work");
    fs::write(work.join("tide.lua"), quick).unwrap();
    git(&work, &["commit", "-q", "-am", "quick"]);
    git(
        &work,
        &[
            "push",
            "-q",
            &bare_path(&root).display().to_string(),
            "main",
        ],
    );
    assert!(
        dev(&data, &["create-job", "slow", "--repo", &url])
            .status
            .success()
    );
    assert!(
        dev(&data, &["create-job", "quick", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);

    let slow = queue(&data, "slow");
    let other = queue(&data, "quick");
    wait_for_status(&data, "slow", slow, "running");
    wait_for_status(&data, "quick", other, "running");
    assert!(dev(&data, &["cancel", &slow.to_string()]).status.success());
    wait_for_status(&data, "slow", slow, "cancelled");
    wait_for_status(&data, "quick", other, "passed");
    drop(daemon);
}

#[test]
fn cancelling_a_finished_run_is_refused_and_changes_nothing() {
    let (root, url) = setup(
        "cancel_finished",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);
    let number = queue(&data, "game");
    wait_for_run(&data, "game", number);

    let out = dev(&data, &["cancel", &number.to_string()]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("already finished (passed)"),
        "{}",
        text(&out)
    );
    wait_for_status(&data, "game", number, "passed");
    drop(daemon);
}

/// Sends `signal` to the daemon and waits for it to exit.
fn stop_with(daemon: &mut Daemon, signal: i32) -> Duration {
    let started = Instant::now();
    // SAFETY: the pid belongs to the child this struct owns.
    unsafe {
        libc::kill(daemon.0.id() as i32, signal);
    }
    let _ = daemon.0.wait();
    started.elapsed()
}

/// Waits up to five seconds for no process matching `pattern` to remain. Killed processes are
/// reaped a moment after the run records its end, so a brief wait is needed before calling one
/// left behind.
fn assert_gone(pattern: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = Command::new("pgrep")
            .args(["-f", pattern])
            .output()
            .unwrap();
        if left.stdout.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            let pids = String::from_utf8_lossy(&left.stdout)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(",");
            let ps = Command::new("ps")
                .args(["-o", "pid,ppid,pgid,stat,command", "-p", &pids])
                .output()
                .unwrap();
            panic!(
                "processes left behind: {pattern}\n{}",
                String::from_utf8_lossy(&ps.stdout)
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn job_with_always(sleep: u32, always: &str) -> String {
    format!(
        "return {{ steps = {{ {{ name = \"sleep\", run = {{ \"sh\", \"-c\", \"sleep {sleep}\" }} }} }}, always = function(ctx) {always} end }}\n"
    )
}

#[test]
fn a_crash_leaves_the_run_interrupted_and_the_queued_run_then_starts() {
    let (root, url) = setup(
        "crash",
        &job_with_always(211, "log(\"always \" .. ctx.status)"),
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let mut first = Daemon::start(&data);
    let one = queue(&data, "game");
    wait_for_status(&data, "game", one, "running");
    let two = queue(&data, "game");

    // SIGKILL gives the daemon no chance to clean up.
    stop_with(&mut first, libc::SIGKILL);
    let second = Daemon::start(&data);
    wait_for_status(&data, "game", one, "interrupted");
    wait_for_status(&data, "game", two, "running");
    let shown = text(&dev(&data, &["list-runs", "game"]));
    assert!(
        shown.contains("the daemon stopped while this run was running"),
        "{shown}"
    );
    drop(second);
}

#[test]
fn sigterm_lets_a_short_always_finish_and_the_run_ends_cancelled() {
    let job = job_with_always(
        223,
        "log(\"always done\"); cmd({ \"sh\", \"-c\", \"sleep 1\" })",
    );
    let (root, url) = setup("sigterm_always", &job);
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let mut daemon = Daemon::start(&data);
    let number = queue(&data, "game");
    wait_for_status(&data, "game", number, "running");

    let took = stop_with(&mut daemon, libc::SIGTERM);
    assert!(took < Duration::from_secs(20), "{took:?}");
    assert!(text(&dev(&data, &["list-runs", "game"])).contains(" cancelled "));
    let log = run_log(&data, 1, number);
    assert!(log.contains("always done"), "{log}");
    assert!(log.contains("status: cancelled"), "{log}");
}

#[test]
fn sigterm_with_a_hanging_always_exits_within_the_grace_and_marks_the_run_interrupted() {
    let (root, url) = setup(
        "sigterm_hang",
        &job_with_always(227, "cmd({ \"sh\", \"-c\", \"sleep 229\" })"),
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let mut daemon = Daemon::start(&data);
    let number = queue(&data, "game");
    wait_for_status(&data, "game", number, "running");
    thread::sleep(Duration::from_millis(300));

    // The steps are cancelled, then `always` gets the 60s grace before its job is killed.
    let took = stop_with(&mut daemon, libc::SIGTERM);
    assert!(took >= Duration::from_secs(55), "{took:?}");
    assert!(took < Duration::from_secs(75), "{took:?}");
    let listing = text(&dev(&data, &["list-runs", "game"]));
    assert!(listing.contains(" interrupted "), "{listing}");
    assert!(
        listing.contains("the daemon stopped before this run finished"),
        "{listing}"
    );
    assert_gone("sleep 229");
}

#[test]
fn no_queued_run_starts_after_sigterm() {
    let (root, url) = setup("sigterm_queue", &job_with_always(233, "log(\"x\")"));
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let mut daemon = Daemon::start(&data);
    let one = queue(&data, "game");
    wait_for_status(&data, "game", one, "running");
    let two = queue(&data, "game");

    stop_with(&mut daemon, libc::SIGTERM);
    assert!(
        text(&dev(&data, &["list-runs", "game"]))
            .lines()
            .any(|l| l.starts_with(&format!("#{two} ")) && l.contains(" queued "))
    );
    assert!(!data.join(format!("jobs/1/runs/{two}.log")).exists());
}

/// Queues a one-off run of `commit`, returning its number.
fn queue_version(data: &Path, path: &str, commit: &str) -> i64 {
    let out = text(&dev(data, &["run", path, "--version", commit]));
    let start = out.find("run #").expect("queue message") + "run #".len();
    out[start..]
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn a_one_off_version_does_not_change_the_fallback_copy() {
    let (root, url) = setup(
        "one_off_fallback",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let old = head(&root);
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);
    let newest = push(
        &root,
        "tide.lua",
        b"return { steps = { { name = \"b\", run = function(ctx) log(ctx.git.commit) end } } }\n",
    );
    let first = queue(&data, "game");
    wait_for_run(&data, "game", first);
    let one_off = queue_version(&data, "game", &old);
    wait_for_run(&data, "game", one_off);

    repo_away(&root);
    let fallback = queue(&data, "game");
    let line = wait_for_run(&data, "game", fallback);
    assert!(line.contains(" passed "), "{line}");
    assert!(log_of(&data, 1, fallback).contains(&format!("saved copy at {newest}")));
    drop(daemon);
}

#[test]
fn a_pinned_commit_with_unchanged_content_falls_back_to_its_own_commit() {
    let (root, url) = setup(
        "same_content",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    assert!(
        dev(&data, &["create-job", "game", "--repo", &url])
            .status
            .success()
    );
    let daemon = Daemon::start(&data);
    let first = queue(&data, "game");
    wait_for_run(&data, "game", first);
    push(&root, "README", b"unrelated\n");
    let second = head(&root);
    let pinned = queue_version(&data, "game", &second);
    wait_for_run(&data, "game", pinned);

    repo_away(&root);
    let again = queue_version(&data, "game", &second);
    let line = wait_for_run(&data, "game", again);
    assert!(line.contains(" passed "), "{line}");
    assert!(line.contains("warning: fetch failed"), "{line}");
    drop(daemon);
}

#[test]
fn the_users_gitconfig_does_not_change_the_fetch() {
    let (root, _) = setup(
        "gitconfig",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    // This config would send the job's URL to the real repo, if git read it.
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join(".gitconfig"),
        format!(
            "[url \"file://{}/\"]\n\tinsteadOf = file:///nonexistent/\n",
            root.display()
        ),
    )
    .unwrap();
    let data = root.join("data");
    assert!(
        dev(
            &data,
            &[
                "create-job",
                "game",
                "--repo",
                "file:///nonexistent/repo.git"
            ]
        )
        .status
        .success()
    );
    let daemon = Daemon::start_with_home(&data, &home);
    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" failed "), "{line}");
    assert!(line.contains("does not"), "{line}");
    drop(daemon);
}

#[test]
fn a_secret_in_a_fetch_error_is_masked_on_the_run_and_in_the_log() {
    let (root, _) = setup(
        "secret_error",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let data = root.join("data");
    let url = "file:///nonexistent/hunter2-token/repo.git";
    assert!(
        dev(
            &data,
            &[
                "create-job",
                "game",
                "--repo",
                url,
                "--secret-env",
                "TOKEN=hunter2-token",
            ]
        )
        .status
        .success()
    );
    let daemon = Daemon::start(&data);
    let number = queue(&data, "game");
    let line = wait_for_run(&data, "game", number);
    assert!(line.contains(" failed "), "{line}");
    assert!(!line.contains("hunter2-token"), "{line}");
    assert!(line.contains("***"), "{line}");
    assert!(!log_of(&data, 1, number).contains("hunter2-token"));
    drop(daemon);
}
