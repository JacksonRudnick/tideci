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
fn serve_takes_no_file() {
    let out = tide(&["serve"]);
    assert!(out.status.success());
}

#[test]
fn run_accepts_a_fixture_file() {
    let out = tide(&["run", "tests/fixtures/hello.lua"]);
    assert!(out.status.success());
}
