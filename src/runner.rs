//! The job process: runs a job's Lua and commands. It never prints the log itself. Every line
//! goes to the supervisor as an event (see `protocol`), which masks, numbers and caps it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use mlua::{Function, Lua, Table, Value};

use crate::globals::install_globals;
use crate::loader::{self, Job, JobFile, Run, fill};
use crate::process::{exec, kill_command_group};
use crate::protocol::{FromJob, Outcome, ToJob, emit, print_past_cap};
use crate::stop::{self, Control, SharedStop, StopState, raise, request_stop};

/// Time `always` gets after a run is stopped early, or on any run, for its own commands.
pub const ALWAYS_GRACE: Duration = Duration::from_secs(60);

/// The Lua state of a run, with the function of each step (`None` for command steps) in step
/// order, and the `always` function if there is one.
struct Loaded {
    lua: Lua,
    functions: Vec<Option<Function>>,
    always: Option<Function>,
}

/// A fresh Lua state with the globals installed, the job file loaded again (§4.7, §7.4).
fn load_steps(file: &JobFile, shared: &SharedStop, home: &str) -> mlua::Result<Loaded> {
    let lua = loader::new_sandbox()?;
    // The run's own stop covers loading too, so a timeout here ends as timed_out.
    install_run_hook(&lua, shared)?;
    let root: Table = lua
        .load(file.source.as_str())
        .set_name(format!("@{}", file.path))
        .eval()?;
    // Installed after the file runs, so top-level code never reaches the real commands.
    install_globals(&lua, shared, home)?;
    let mut functions = Vec::new();
    for step in root.get::<Table>("steps")?.sequence_values::<Table>() {
        functions.push(match step?.get::<Value>("run")? {
            Value::Function(f) => Some(f),
            _ => None,
        });
    }
    let always = match root.get::<Value>("always")? {
        Value::Function(f) => Some(f),
        _ => None,
    };
    Ok(Loaded {
        lua,
        functions,
        always,
    })
}

/// Stops Lua code once a stop is due, by raising an error the step returns. Each step still
/// returns through the run loop, which records the stop.
// shortcut: a job that catches the error with pcall inside a loop keeps running until the
// supervisor kills the job process (see `supervisor`).
fn install_run_hook(lua: &Lua, shared: &SharedStop) -> mlua::Result<()> {
    let shared = Rc::clone(shared);
    loader::install_hook(lua, move || match stop::check(&shared) {
        None => Ok(()),
        Some(stop) => Err(raise(stop, "run")),
    })
}

/// The `ctx` passed to a function step. Phase 1 has no git, runs or UI, so those are placeholders.
// shortcut: job.name is the file stem, schedule is nil, run_id and run_number are fixed, git is
// empty; upgrade with the database and git milestones (M4, M5).
fn make_ctx(lua: &Lua, file: &JobFile, params: &BTreeMap<String, String>) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;
    let values = lua.create_table()?;
    for (name, value) in params {
        values.set(name.as_str(), value.as_str())?;
    }
    ctx.set("params", values)?;
    let info = lua.create_table()?;
    let name = Path::new(&file.path)
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    info.set("name", name)?;
    info.set("path", file.path.as_str())?;
    ctx.set("job", info)?;
    ctx.set("git", lua.create_table()?)?;
    ctx.set("run_id", "local")?;
    ctx.set("run_number", 1)?;
    Ok(ctx)
}

/// Runs the steps in order, stopping at the first failure, then `always` whatever happened.
fn run(file: &JobFile, job: &Job, params: &BTreeMap<String, String>, home: &str) -> Outcome {
    let shared: SharedStop = Rc::new(RefCell::new(StopState {
        control: Control {
            deadline: None,
            cancellable: true,
        },
        stopped: None,
    }));
    let loaded = match load_steps(file, &shared, home) {
        Ok(loaded) => loaded,
        Err(e) => {
            let stopped = shared.borrow().stopped;
            return match stopped {
                Some(stop) => {
                    print_past_cap(format!("loading the job file {}", stop.describe()));
                    stop.outcome()
                }
                None => {
                    print_past_cap(format!("cannot start run: {}", loader::lua_error_text(e)));
                    Outcome::ConfigError
                }
            };
        }
    };
    if loaded.functions.len() != job.steps.len() {
        print_past_cap("cannot start run: the job file no longer matches its check".into());
        return Outcome::ConfigError;
    }

    let mut outcome = Outcome::Passed;
    let mut failed_step = None;
    for (step, function) in job.steps.iter().zip(&loaded.functions) {
        stop::check(&shared);
        let stopped = shared.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            print_past_cap(format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        let result = match (&step.run, function) {
            (Run::Command(args), _) => {
                match args
                    .iter()
                    .map(|arg| fill(arg, params))
                    .collect::<Option<Vec<_>>>()
                {
                    Some(argv) => exec(&shared, home, &argv, false)
                        .map_err(|e| e.to_string())
                        .and_then(|ran| match ran.status.success() {
                            true => Ok(()),
                            false => Err(ran.status.to_string()),
                        }),
                    None => Err("a placeholder has no value".into()),
                }
            }
            (Run::Function, Some(f)) => make_ctx(&loaded.lua, file, params)
                .and_then(|ctx| f.call::<()>(ctx))
                .map_err(loader::lua_error_text),
            (Run::Function, None) => Err("the step has no function".into()),
        };
        // Checked even when the step returned normally, since Lua can swallow the stop with pcall.
        let stopped = shared.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            print_past_cap(format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        if let Err(message) = result {
            outcome = Outcome::Failed;
            failed_step = Some(step.name.clone());
            print_past_cap(format!("step `{}` failed: {message}", step.name));
            break;
        }
    }

    emit(&FromJob::StepsDone);
    if let Some(always) = &loaded.always {
        shared.borrow_mut().control = Control {
            deadline: Some(Instant::now() + ALWAYS_GRACE),
            cancellable: false,
        };
        let status = outcome.to_string();
        let result = make_ctx(&loaded.lua, file, params)
            .and_then(|ctx| {
                ctx.set("status", status)?;
                ctx.set("failed_step", failed_step.clone())?;
                always.call::<()>(ctx)
            })
            .map_err(loader::lua_error_text);
        if let Err(message) = result {
            print_past_cap(format!("always failed: {message}"));
            // A broken `always` never hides a step failure, but it fails a run that passed.
            if outcome == Outcome::Passed {
                outcome = Outcome::Failed;
            }
        }
    }
    outcome
}

/// The `exec-job` entry point: reads the run from stdin, runs it, and reports the outcome on
/// stdout. Stop requests may arrive on stdin at any time, so they are read on a thread.
pub fn exec_job() {
    // Stdin is read on its own thread: the run request comes first, then any stop requests.
    let (first_tx, first_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut lines = io::stdin().lines().map_while(Result::ok);
        if let Some(first) = lines.next() {
            let _ = first_tx.send(first);
        }
        for text in lines {
            if let Ok(ToJob::Stop { stop }) = serde_json::from_str(&text) {
                request_stop(stop);
            }
        }
        // stdin closed: the supervisor is gone, so nothing will ever stop this job. Stop its
        // command and exit, since a Lua loop that catches its errors would otherwise run on.
        kill_command_group();
        std::process::exit(130);
    });
    let first = first_rx.recv().unwrap_or_default();
    let Ok(ToJob::Run { file, params, home }) = serde_json::from_str(&first) else {
        print_past_cap("the job process got no run to start".into());
        emit(&FromJob::Status {
            outcome: Outcome::Failed,
        });
        return;
    };

    let outcome = match loader::load(&file) {
        Ok(job) => run(&file, &job, &params, &home),
        Err(errors) => {
            for error in errors {
                print_past_cap(format!("cannot start run: {error}"));
            }
            Outcome::ConfigError
        }
    };
    emit(&FromJob::Status { outcome });
}
