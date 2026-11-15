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
