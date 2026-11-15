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
