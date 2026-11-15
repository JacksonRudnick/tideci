use std::process::{Command, Output};

fn tide(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(args)
        .output()
        .expect("failed to run tide")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn version_flag_prints_name_and_exits_zero() {
    let out = tide(&["--version"]);
    assert!(out.status.success());
    assert!(stdout(&out).starts_with("tide "));
}

#[test]
fn unknown_subcommand_exits_non_zero() {
    let out = tide(&["frobnicate"]);
    assert!(!out.status.success());
}

#[test]
fn run_requires_a_file() {
    let out = tide(&["run"]);
    assert!(!out.status.success());
}

#[test]
fn run_accepts_the_example_job() {
    let out = tide(&["run", "examples/jobs/hello.lua"]);
    assert!(out.status.success());
}

#[test]
fn run_fails_on_a_missing_file() {
    let out = tide(&["run", "tests/fixtures/nope.lua"]);
    assert!(!out.status.success());
}

#[test]
fn check_prints_the_parsed_job() {
    let out = tide(&["run", "--check", "tests/fixtures/full.lua"]);
    assert!(out.status.success());
    assert_eq!(
        stdout(&out),
        "params:\n  api_key = (required)\n  commit = \"main\"\n\
         steps:\n  1. clone: git clone x\n  2. deploy: (function)\n\
         always: yes\n"
    );
}

#[test]
fn job_files_cannot_use_unsafe_libraries() {
    let out = tide(&["run", "--check", "tests/fixtures/sandbox.lua"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn check_fails_when_the_file_does_not_return_a_table() {
    let out = tide(&["run", "--check", "tests/fixtures/not_a_table.lua"]);
    assert!(!out.status.success());
}

fn check_errors(fixture: &str) -> String {
    let out = tide(&["run", "--check", &format!("tests/fixtures/{fixture}.lua")]);
    assert!(!out.status.success(), "{fixture} should fail");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn each_kind_of_mistake_gets_a_readable_message() {
    let cases = [
        ("unknown_key", "unknown key `step`, did you mean `steps`?"),
        (
            "gappy_steps",
            "steps: must be a list with no gaps or named keys",
        ),
        (
            "named_steps",
            "steps: must be a list with no gaps or named keys",
        ),
        ("duplicate_name", "steps[2] (a): duplicate step name"),
        ("missing_name", "steps[1]: name must be a string"),
        ("empty_name", "steps[1]: name must be a string"),
        (
            "bad_run",
            "steps[1] (a): run must be a function or a non-empty list of strings",
        ),
        (
            "empty_run",
            "steps[1] (a): run must be a function or a non-empty list of strings",
        ),
        (
            "bad_params",
            "params.retries: must be a string or required()",
        ),
        ("unknown_placeholder", "steps[1] (a): unknown param `nope`"),
        ("unknown_placeholder", "steps[1] (a): unknown param `nada`"),
        (
            "unterminated_placeholder",
            "steps[1] (a): `{{` is never closed",
        ),
        ("bad_always", "always: must be a function"),
        ("missing_steps", "missing required key `steps`"),
        ("not_a_table", "job file must return a table"),
    ];
    for (fixture, expected) in cases {
        let err = check_errors(fixture);
        assert!(err.contains(expected), "{fixture}: got {err:?}");
    }
}

#[test]
fn lua_errors_name_the_file_and_line_without_a_traceback() {
    let err = check_errors("syntax_error");
    assert!(err.contains("syntax_error.lua:"), "{err:?}");
    assert!(!err.contains("stack traceback"), "{err:?}");
}

#[test]
fn all_errors_are_reported_in_one_pass() {
    let err = check_errors("three_mistakes");
    assert!(
        err.contains("unknown key `param`, did you mean `params`?"),
        "{err:?}"
    );
    assert!(err.contains("steps[2] (a): duplicate step name"), "{err:?}");
    assert!(err.contains("always: must be a function"), "{err:?}");
}

#[test]
fn errors_come_out_in_a_stable_order() {
    let err = check_errors("unknown_keys");
    let at = |key: &str| err.find(&format!("unknown key `{key}`")).unwrap();
    assert!(at("alpha") < at("mid") && at("mid") < at("zeta"), "{err:?}");
}

#[test]
fn check_shows_placeholders_inside_arguments() {
    let out = tide(&["run", "--check", "tests/fixtures/placeholders.lua"]);
    assert!(out.status.success());
    assert!(
        stdout(&out).contains("1. build: make OUT={{out_dir}} -m {{msg}} {{msg}}-{{out_dir}}!\n")
    );
}

#[test]
fn a_declared_param_with_a_bad_value_is_not_reported_as_unknown() {
    let err = check_errors("bad_param_used");
    assert!(err.contains("params.retries"), "{err:?}");
    assert!(!err.contains("unknown param"), "{err:?}");
}

#[test]
fn a_broken_params_table_does_not_make_every_placeholder_unknown() {
    let err = check_errors("broken_params_used");
    assert!(err.contains("params: must be a table"), "{err:?}");
    assert!(!err.contains("unknown param"), "{err:?}");
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("killed by a signal")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn run_passes_and_exits_zero() {
    let out = tide(&["run", "examples/jobs/hello.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(lines[1].ends_with(" hello"), "{log}");
    assert!(lines[2].ends_with(" status: passed"), "{log}");
}

#[test]
fn param_overrides_the_file_default() {
    let out = tide(&[
        "run",
        "tests/fixtures/fake_build.lua",
        "--param",
        "out=dist",
        "--param",
        "commit=v2",
    ]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(log.contains("fetching v2"), "{log}");
    assert!(!log.contains("fetching main"), "{log}");
    assert!(log.contains("OUT=dist"), "{log}");
}

#[test]
fn file_default_is_used_when_not_overridden() {
    let out = tide(&[
        "run",
        "tests/fixtures/fake_build.lua",
        "--param",
        "out=dist",
    ]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("fetching main"));
}

#[test]
fn missing_required_param_refuses_to_start_and_names_it() {
    let out = tide(&["run", "tests/fixtures/fake_build.lua"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("missing required param `out`"));
    assert!(!stdout(&out).contains("$ "), "nothing should have run");
}

#[test]
fn unknown_param_override_is_a_config_error() {
    let out = tide(&[
        "run",
        "tests/fixtures/fake_build.lua",
        "--param",
        "out=x",
        "--param",
        "nope=1",
    ]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("unknown param `nope`"));
}

#[test]
fn param_without_an_equals_sign_is_a_config_error() {
    let out = tide(&["run", "tests/fixtures/fake_build.lua", "--param", "out"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("must look like name=value"));
}

#[test]
fn a_failing_step_stops_the_run_with_exit_one() {
    let out = tide(&["run", "tests/fixtures/failing_build.lua"]);
    assert_eq!(code(&out), 1);
    let log = stdout(&out);
    assert!(log.contains("$ false"), "{log}");
    assert!(log.contains("step `test` failed"), "{log}");
    assert!(!log.contains("never"), "{log}");
}

#[test]
fn a_job_file_error_exits_two() {
    let out = tide(&["run", "--check", "tests/fixtures/missing_steps.lua"]);
    assert_eq!(code(&out), 2);
}

#[test]
fn log_lines_are_numbered_and_timestamped() {
    let out = tide(&[
        "run",
        "tests/fixtures/fake_build.lua",
        "--param",
        "out=dist",
    ]);
    let log = stdout(&out);
    let lines: Vec<&str> = log.lines().collect();
    assert!(lines.len() >= 4, "{log}");
    for (i, line) in lines.iter().enumerate() {
        let mut parts = line.splitn(3, ' ');
        let n = parts.next().unwrap();
        let ts = parts.next().unwrap();
        assert_eq!(n, format!("{:04}", i + 1), "{line}");
        assert!(
            ts.len() == 20 && ts.ends_with('Z') && ts.contains('T'),
            "{line}"
        );
    }
    assert!(log.contains("$ echo 'fetching main'\n"), "{log}");
}

#[test]
fn function_steps_get_ctx_and_can_log() {
    let out = tide(&["run", "tests/fixtures/function_steps.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(log.contains(" job function_steps out dist\n"), "{log}");
    assert!(log.contains(" task nil\n"), "{log}");
    assert!(log.contains(" notify: done\n"), "{log}");
}

#[test]
fn cmd_raises_on_failure_and_stops_the_run() {
    let out = tide(&["run", "tests/fixtures/cmd_fails.lua"]);
    assert_eq!(code(&out), 1);
    let log = stdout(&out);
    assert!(log.contains("step `work` failed"), "{log}");
    assert!(!log.contains(" never\n"), "{log}");
}

#[test]
fn cmd_ignore_failure_returns_ok_and_code() {
    let out = tide(&["run", "tests/fixtures/cmd_ignore_failure.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains(" ok false 1\n"), "{}", stdout(&out));
}

#[test]
fn cmd_capture_returns_stdout_and_still_logs_it() {
    let out = tide(&["run", "tests/fixtures/cmd_capture.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(log.contains("$ echo hi\n"), "{log}");
    assert!(log.contains(" got hi\n"), "{log}");
    assert_eq!(
        log.lines()
            .filter(|l| l.splitn(3, ' ').nth(2) == Some("hi"))
            .count(),
        1,
        "{log}"
    );
}

#[test]
fn cmd_log_and_notify_are_refused_while_loading() {
    for global in ["cmd", "log", "notify"] {
        let out = tide(&[
            "run",
            "--check",
            &format!("tests/fixtures/load_{global}.lua"),
        ]);
        assert_eq!(code(&out), 2, "{global}");
        let err = stderr(&out);
        assert!(
            err.contains(&format!("`{global}` is only usable inside a step")),
            "{err}"
        );
    }
}

#[test]
fn a_nil_in_cmd_argv_is_an_error_not_a_shorter_command() {
    let out = tide(&["run", "tests/fixtures/cmd_nil_arg.lua"]);
    assert_eq!(code(&out), 1);
    let log = stdout(&out);
    assert!(log.contains("step `work` failed"), "{log}");
    assert!(!log.contains("$ echo\n"), "{log}");
}

#[test]
fn always_runs_after_a_passing_run_with_status_passed() {
    let out = tide(&["run", "tests/fixtures/always_pass.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(log.contains(" always passed nil\n"), "{log}");
    assert!(log.contains(" status: passed\n"), "{log}");
}

#[test]
fn always_runs_after_a_failing_run_with_the_failed_step() {
    let out = tide(&["run", "tests/fixtures/always_after_failure.lua"]);
    assert_eq!(code(&out), 1);
    let log = stdout(&out);
    assert!(log.contains(" always failed test\n"), "{log}");
    assert!(!log.contains(" never\n"), "{log}");
    assert!(log.contains(" status: failed\n"), "{log}");
}

#[test]
fn an_error_in_always_does_not_hide_the_step_failure() {
    let out = tide(&["run", "tests/fixtures/always_error_after_failure.lua"]);
    assert_eq!(code(&out), 1);
    let log = stdout(&out);
    assert!(log.contains("step `test` failed"), "{log}");
    assert!(log.contains("always failed: "), "{log}");
    assert!(log.contains("cleanup broke"), "{log}");
}

#[test]
fn an_error_in_always_fails_a_run_that_passed() {
    let out = tide(&["run", "tests/fixtures/always_error_after_pass.lua"]);
    assert_eq!(code(&out), 1);
    let log = stdout(&out);
    assert!(log.contains("always failed: "), "{log}");
    assert!(log.contains(" status: failed\n"), "{log}");
}

fn tide_with_env(args: &[&str], key: &str, value: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(args)
        .env(key, value)
        .output()
        .expect("failed to run tide")
}

#[test]
fn a_chatty_process_on_both_streams_finishes() {
    let out = tide(&["run", "tests/fixtures/chatty.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).ends_with(" status: passed\n"));
}

#[test]
fn a_secret_param_never_appears_in_output() {
    let out = tide(&[
        "run",
        "tests/fixtures/secret.lua",
        "--secret-param",
        "token=hunter2",
    ]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let (log, err) = (stdout(&out), stderr(&out));
    assert!(
        !log.contains("hunter2") && !err.contains("hunter2"),
        "{log}{err}"
    );
    assert!(log.contains("token is ***\n"), "{log}");
    assert!(log.contains("$ echo ***\n"), "{log}");
}

#[test]
fn children_only_see_the_scrubbed_environment() {
    let out = tide_with_env(
        &["run", "tests/fixtures/env_scrub.lua"],
        "TIDE_LEAK_CHECK",
        "1",
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(log.contains(" PATH="), "{log}");
    assert!(!log.contains("TIDE_LEAK_CHECK"), "{log}");
}

#[test]
fn output_past_the_log_cap_gets_one_marker_and_the_run_still_finishes() {
    let out = tide(&["run", "tests/fixtures/big_output.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    assert_eq!(log.matches("log truncated").count(), 1, "{}", log.len());
    assert!(log.ends_with(" status: passed\n"));
}

#[test]
fn a_step_past_the_timeout_ends_as_timed_out_and_always_still_runs() {
    let start = std::time::Instant::now();
    let out = tide(&[
        "run",
        "--timeout",
        "1",
        "tests/fixtures/sleep_with_cleanup.lua",
    ]);
    assert_eq!(code(&out), 3, "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    let log = stdout(&out);
    assert!(log.contains(" step `work` timed out\n"), "{log}");
    assert!(log.contains(" always timed_out work\n"), "{log}");
    assert!(log.contains(" cleanup\n"), "{log}");
    assert!(log.ends_with(" status: timed_out\n"), "{log}");
}

#[test]
fn background_children_do_not_survive_a_timeout() {
    let out = tide(&["run", "--timeout", "1", "tests/fixtures/background.lua"]);
    assert_eq!(code(&out), 3, "{}", stdout(&out));
    let left = Command::new("pgrep")
        .args(["-f", "sleep 4041[78]"])
        .output()
        .expect("pgrep runs");
    assert!(
        !left.status.success(),
        "left running: {}",
        String::from_utf8_lossy(&left.stdout)
    );
}

#[test]
fn ctrl_c_cancels_the_run_and_always_still_runs() {
    let start = std::time::Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["run", "tests/fixtures/sleep_with_cleanup.lua"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn tide");
    let mut reader = std::io::BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut log = String::new();
    // Interrupt only once the command is running, so the signal is never sent too early.
    loop {
        let before = log.len();
        std::io::BufRead::read_line(&mut reader, &mut log).expect("read log");
        assert!(
            log.len() > before,
            "tide exited before the command started:\n{log}"
        );
        if log.contains("$ sleep 100") {
            break;
        }
    }
    Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill runs");
    std::io::Read::read_to_string(&mut reader, &mut log).expect("read log");
    let status = child.wait().expect("tide exits");
    assert_eq!(status.code(), Some(4), "{log}");
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    assert!(log.contains(" step `work` cancelled\n"), "{log}");
    assert!(log.contains(" always cancelled work\n"), "{log}");
    assert!(log.contains(" cleanup\n"), "{log}");
    assert!(log.ends_with(" status: cancelled\n"), "{log}");
}

#[test]
fn a_child_that_leaves_the_group_cannot_hold_a_timed_out_run() {
    let start = std::time::Instant::now();
    let out = tide(&["run", "--timeout", "1", "tests/fixtures/escape_child.lua"]);
    Command::new("pkill")
        .args(["-f", "sleep 40419"])
        .status()
        .expect("pkill runs");
    assert_eq!(code(&out), 3, "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    assert!(
        stdout(&out).ends_with(" status: timed_out\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_runaway_step_ends_as_timed_out() {
    let start = std::time::Instant::now();
    let out = tide(&["run", "--timeout", "1", "tests/fixtures/spin.lua"]);
    assert_eq!(code(&out), 3, "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    let log = stdout(&out);
    assert!(log.contains(" step `work` timed out\n"), "{log}");
    assert!(log.ends_with(" status: timed_out\n"), "{log}");
}

#[test]
fn a_file_that_loops_while_loading_hits_the_load_deadline() {
    let start = std::time::Instant::now();
    let out = tide(&["run", "--check", "tests/fixtures/spin_load.lua"]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    assert!(
        stderr(&out).contains("took too long to load"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn exceeding_the_lua_memory_limit_fails_with_a_clear_error() {
    let out = tide(&["run", "tests/fixtures/memory_hog.lua"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(
        log.contains("step `work` failed: Lua ran out of memory (limit 64 MB)"),
        "{log}"
    );
}

#[test]
fn a_user_error_that_mentions_memory_keeps_its_own_message() {
    let out = tide(&["run", "tests/fixtures/memory_phrase.lua"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    let log = stdout(&out);
    assert!(log.contains("not enough memory for the batch"), "{log}");
    assert!(!log.contains("Lua ran out of memory"), "{log}");
}

#[test]
fn a_job_that_catches_its_stop_is_killed_and_times_out() {
    let start = std::time::Instant::now();
    let out = tide(&["run", "--timeout", "1", "tests/fixtures/pcall_escape.lua"]);
    assert_eq!(code(&out), 3, "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    let log = stdout(&out);
    assert!(log.contains("the run did not stop in time"), "{log}");
    assert!(log.ends_with(" status: timed_out\n"), "{log}");
}

#[test]
fn ctrl_c_ends_a_job_that_catches_its_stop() {
    let start = std::time::Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["run", "tests/fixtures/pcall_escape.lua"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn tide");
    std::thread::sleep(std::time::Duration::from_secs(1));
    Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill runs");
    let out = child.wait_with_output().expect("tide exits");
    assert_eq!(code(&out), 4, "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    assert!(
        stdout(&out).ends_with(" status: cancelled\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_second_ctrl_c_on_a_stuck_job_exits_cancelled_at_once() {
    let start = std::time::Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["run", "tests/fixtures/pcall_escape.lua"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn tide");
    std::thread::sleep(std::time::Duration::from_secs(1));
    for _ in 0..2 {
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .expect("kill runs");
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    let out = child.wait_with_output().expect("tide exits");
    assert_eq!(code(&out), 4);
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}

fn running(pattern: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", pattern])
        .output()
        .expect("pgrep runs")
        .status
        .success()
}

/// Starts `tide run` on `fixture` and waits until its log shows `line`, so a signal is never sent
/// before the command it targets is running.
fn spawn_until(fixture: &str, line: &str) -> (std::process::Child, String, impl std::io::BufRead) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["run", fixture])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn tide");
    let mut reader = std::io::BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut log = String::new();
    while !log.contains(line) {
        let before = log.len();
        std::io::BufRead::read_line(&mut reader, &mut log).expect("read log");
        assert!(log.len() > before, "tide exited before `{line}`:\n{log}");
    }
    (child, log, reader)
}

fn interrupt(child: &std::process::Child) {
    Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill runs");
}

#[test]
fn two_ctrl_c_kill_every_command_and_exit_cancelled() {
    let (mut child, mut log, mut reader) =
        spawn_until("tests/fixtures/always_sleep.lua", "$ sleep 40421");
    for _ in 0..2 {
        interrupt(&child);
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    std::io::Read::read_to_string(&mut reader, &mut log).expect("read log");
    let status = child.wait().expect("tide exits");
    assert_eq!(status.code(), Some(4), "{log}");
    assert!(log.ends_with(" status: cancelled\n"), "{log}");
    assert!(!running("sleep 40421"), "a command was left running");
}

#[test]
fn exit_codes_tell_the_final_statuses_apart() {
    assert_eq!(code(&tide(&["run", "tests/fixtures/always_pass.lua"])), 0);
    assert_eq!(code(&tide(&["run", "tests/fixtures/failing_build.lua"])), 1);
    assert_eq!(code(&tide(&["run", "tests/fixtures/bad_run.lua"])), 2);
    let out = tide(&["run", "--timeout", "1", "tests/fixtures/spin.lua"]);
    assert_eq!(code(&out), 3, "{}", stdout(&out));
}

#[test]
fn each_run_gets_a_fresh_home_that_is_removed_afterwards() {
    let out = tide(&["run", "tests/fixtures/home_probe.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let log = stdout(&out);
    let home = home_of(&log);
    assert_ne!(
        Some(home.as_str()),
        std::env::current_dir().unwrap().to_str()
    );
    assert!(!std::path::Path::new(&home).exists(), "{home} was kept");
    let vars: Vec<&str> = log
        .lines()
        .filter_map(|l| l.splitn(3, ' ').nth(2))
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .filter(|k| k.chars().all(|c| c.is_ascii_uppercase()))
        .collect();
    assert!(vars.contains(&"HOME") && vars.contains(&"PATH"), "{log}");
}

fn home_of(log: &str) -> String {
    let line = log
        .lines()
        .find(|l| l.contains(" home="))
        .expect("home line");
    line.split(" home=").nth(1).unwrap().to_string()
}

#[test]
fn the_home_is_removed_when_the_run_times_out() {
    let out = tide(&["run", "--timeout", "1", "tests/fixtures/home_timeout.lua"]);
    assert_eq!(code(&out), 3, "{}", stdout(&out));
    let home = home_of(&stdout(&out));
    assert!(!std::path::Path::new(&home).exists(), "{home} was kept");
}

#[test]
fn ctx_job_path_is_the_path_given_on_the_command_line() {
    let out = tide(&["run", "tests/fixtures/job_path.lua"]);
    assert!(
        stdout(&out).contains(" path is tests/fixtures/job_path.lua name is job_path\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn the_command_echo_quotes_only_arguments_that_need_it() {
    let out = tide(&["run", "tests/fixtures/echo_quoting.lua"]);
    assert!(
        stdout(&out)
            .contains(" $ echo plain-arg_1.2/x=y:z,+@% 'two words' '' 'it'\\''s' 'a;b' '$HOME'\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_param_with_spaces_and_a_semicolon_stays_one_argument() {
    let out = tide(&[
        "run",
        "tests/fixtures/param_injection.lua",
        "--param",
        "msg=a b; touch pwned",
    ]);
    let log = stdout(&out);
    assert!(log.contains(" argc=1\n"), "{log}");
    assert!(log.contains(" arg=a b; touch pwned\n"), "{log}");
    assert!(!std::path::Path::new("pwned").exists());
}

#[test]
fn placeholders_fill_inside_arguments_and_values_are_not_expanded_again() {
    let out = tide(&["run", "tests/fixtures/placeholder_edges.lua"]);
    assert!(
        stdout(&out).contains(" -m=a b; rm {{msg}}! stray}}end 11 pre 1 post\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn placeholder_mistakes_are_named_by_check() {
    assert!(check_errors("empty_placeholder").contains("unknown param ``"));
    assert!(check_errors("open_placeholder").contains("`{{` is never closed"));
}

#[test]
fn output_without_newlines_is_split_into_bounded_lines() {
    let out = tide(&["run", "tests/fixtures/long_line.lua"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let x_lines: Vec<String> = stdout(&out)
        .lines()
        .filter_map(|l| l.splitn(3, ' ').nth(2))
        .filter(|t| t.starts_with('x'))
        .map(str::to_string)
        .collect();
    assert!(x_lines.len() > 1);
    assert!(x_lines.iter().all(|t| t.len() <= 64 * 1024));
    assert_eq!(x_lines.iter().map(String::len).sum::<usize>(), 200_000);
}

#[test]
fn an_empty_secret_masks_nothing() {
    let out = tide(&[
        "run",
        "tests/fixtures/secret.lua",
        "--secret-param",
        "token=",
    ]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains(" token is \n"), "{}", stdout(&out));
}

#[test]
fn timestamps_are_utc_iso_8601() {
    let out = tide(&["run", "tests/fixtures/always_pass.lua"]);
    let log = stdout(&out);
    let stamp = log.split(' ').nth(1).expect("a timestamp");
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let (date, time) = stamp.trim_end_matches('Z').split_once('T').expect("T");
    let d: Vec<&str> = date.split('-').collect();
    let t: Vec<&str> = time.split(':').collect();
    assert!(stamp.ends_with('Z') && digits(d[0], 4) && digits(d[1], 2) && digits(d[2], 2));
    assert!(
        digits(t[0], 2) && digits(t[1], 2) && digits(t[2], 2),
        "{stamp}"
    );
}
