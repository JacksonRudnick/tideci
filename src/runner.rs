//! The job process: runs a job's Lua and commands. It never prints the log itself. Every line
//! goes to the supervisor as an event (see `protocol`), which masks, numbers and caps it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use mlua::{Function, Lua, Table, Value};

use crate::globals::install_globals;
use crate::loader::{self, Job, JobFile, Run, fill};
use crate::process::{exec, kill_command_group};
use crate::protocol::{
    CommandEnv, FromJob, JobStart, Outcome, RunContext, ToJob, emit, print_past_cap,
};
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
fn load_steps(file: &JobFile, shared: &SharedStop, env: &CommandEnv) -> mlua::Result<Loaded> {
    let lua = loader::new_sandbox()?;
    // The run's own stop covers loading too, so a timeout here ends as timed_out.
    install_run_hook(&lua, shared)?;
    let root: Table = lua
        .load(file.source.as_str())
        .set_name(format!("@{}", file.path))
        .eval()?;
    // Installed after the file runs, so top-level code never reaches the real commands.
    install_globals(&lua, shared, env)?;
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

/// The `ctx` passed to a function step, built from the values the caller gave the run.
fn make_ctx(lua: &Lua, run: &RunContext, params: &BTreeMap<String, String>) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;
    let values = lua.create_table()?;
    for (name, value) in params {
        values.set(name.as_str(), value.as_str())?;
    }
    ctx.set("params", values)?;
    let info = lua.create_table()?;
    info.set("name", run.job_name.as_str())?;
    info.set("path", run.job_path.as_str())?;
    info.set("schedule", run.schedule.as_deref())?;
    ctx.set("job", info)?;
    let git = lua.create_table()?;
    if let Some(source) = &run.git {
        git.set("repo", source.repo.as_str())?;
        git.set("branch", source.branch.as_str())?;
        git.set("commit", source.commit.as_str())?;
    }
    ctx.set("git", git)?;
    ctx.set("run_id", run.run_id.as_str())?;
    ctx.set("run_number", run.run_number)?;
    Ok(ctx)
}

/// Runs the steps in order, stopping at the first failure, then `always` whatever happened.
fn run(start: &JobStart, job: &Job) -> (Outcome, Option<String>) {
    let (file, params, env, context) = (&start.file, &start.params, &start.env, &start.ctx);
    let shared: SharedStop = Rc::new(RefCell::new(StopState {
        control: Control {
            deadline: None,
            cancellable: true,
        },
        stopped: None,
    }));
    let loaded = match load_steps(file, &shared, env) {
        Ok(loaded) => loaded,
        Err(e) => {
            let stopped = shared.borrow().stopped;
            return match stopped {
                Some(stop) => {
                    print_past_cap(format!("loading the job file {}", stop.describe()));
                    (stop.outcome(), None)
                }
                None => {
                    print_past_cap(format!("cannot start run: {}", loader::lua_error_text(e)));
                    (Outcome::ConfigError, None)
                }
            };
        }
    };
    if loaded.functions.len() != job.steps.len() {
        print_past_cap("cannot start run: the job file no longer matches its check".into());
        return (Outcome::ConfigError, None);
    }

    let mut outcome = Outcome::Passed;
    let mut failed_step = None;
    let mut error = None;
    for (step, function) in job.steps.iter().zip(&loaded.functions) {
        stop::check(&shared);
        let stopped = shared.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            print_past_cap(format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        emit(&FromJob::StepStarted {
            name: step.name.clone(),
        });
        let result = match (&step.run, function) {
            (Run::Command(args), _) => {
                match args
                    .iter()
                    .map(|arg| fill(arg, params))
                    .collect::<Option<Vec<_>>>()
                {
                    Some(argv) => exec(&shared, env, &argv, false)
                        .map_err(|e| e.to_string())
                        .and_then(|ran| match ran.status.success() {
                            true => Ok(()),
                            false => Err(ran.status.to_string()),
                        }),
                    None => Err("a placeholder has no value".into()),
                }
            }
            (Run::Function, Some(f)) => make_ctx(&loaded.lua, context, params)
                .and_then(|ctx| f.call::<()>(ctx))
                .map_err(loader::lua_error_text),
            (Run::Function, None) => Err("the step has no function".into()),
        };
        // Checked even when the step returned normally, since Lua can swallow the stop with pcall.
        let stopped = shared.borrow().stopped;
        let step_outcome = match (stopped, result) {
            (Some(stop), _) => {
                print_past_cap(format!("step `{}` {}", step.name, stop.describe()));
                stop.outcome()
            }
            (None, Err(message)) => {
                print_past_cap(format!("step `{}` failed: {message}", step.name));
                error = Some(message);
                Outcome::Failed
            }
            (None, Ok(())) => Outcome::Passed,
        };
        emit(&FromJob::StepEnded {
            name: step.name.clone(),
            outcome: step_outcome,
        });
        if step_outcome != Outcome::Passed {
            outcome = step_outcome;
            failed_step = Some(step.name.clone());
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
        let result = make_ctx(&loaded.lua, context, params)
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
                error = Some(format!("always failed: {message}"));
            }
        }
    }
    (outcome, error)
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
    let Ok(ToJob::Run(start)) = serde_json::from_str(&first) else {
        print_past_cap("the job process got no run to start".into());
        emit(&FromJob::Status {
            outcome: Outcome::Failed,
            error: None,
        });
        return;
    };

    let (outcome, error) = match loader::load(&start.file) {
        Ok(job) => run(&start, &job),
        Err(errors) => {
            for error in &errors {
                print_past_cap(format!("cannot start run: {error}"));
            }
            (Outcome::ConfigError, Some(errors.join("\n")))
        }
    };
    emit(&FromJob::Status { outcome, error });
}
