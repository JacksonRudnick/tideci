//! The job process: runs a job's Lua and commands. It never prints the log itself. Every line
//! goes to the supervisor as an event (see `protocol`), which masks, numbers and caps it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use mlua::{Function, HookTriggers, Lua, MultiValue, Table, Value, VmState};

use crate::loader::{self, Job, Run, fill};
use crate::protocol::{FromJob, Outcome, Stop, ToJob};

/// How often a running command is checked for a stop.
const POLL: Duration = Duration::from_millis(50);

/// Time `always` gets after a run is stopped early, or on any run, for its own commands.
pub const ALWAYS_GRACE: Duration = Duration::from_secs(60);

/// How long output may still arrive after a kill. A child that left the group can hold the pipes
/// open, so the run cannot wait for them past this.
const DRAIN: Duration = Duration::from_secs(1);

/// The stop the supervisor asked for, if any.
static REQUESTED: Mutex<Option<Stop>> = Mutex::new(None);

/// The process group of the command running now, or 0 when none is.
static COMMAND_GROUP: AtomicI32 = AtomicI32::new(0);

/// Most captured output kept in memory for one command. Lua's memory limit does not count it.
const CAPTURE_CAP: usize = 50 * 1024 * 1024;

fn request_stop(stop: Stop) {
    *REQUESTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
}

fn requested_stop() -> Option<Stop> {
    *REQUESTED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Kills the running command's group, so no command outlives the job process that started it.
fn kill_command_group() {
    let group = COMMAND_GROUP.load(Ordering::SeqCst);
    if group > 0 {
        // SAFETY: killpg only signals a group this process started, whose id is its pid.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
}

/// When a command must stop. `cancellable` is off for `always`, so a stop cannot skip cleanup.
#[derive(Clone, Copy)]
struct Control {
    deadline: Option<Instant>,
    cancellable: bool,
}

impl Control {
    fn stop(&self) -> Option<Stop> {
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            Some(Stop::TimedOut)
        } else if self.cancellable {
            requested_stop()
        } else {
            None
        }
    }
}

/// What the job's commands share: when they must stop, and why one did.
struct Session {
    control: Control,
    stopped: Option<Stop>,
}

type SharedSession = Rc<RefCell<Session>>;

/// Writes one event for the supervisor, as a line of JSON on stdout.
fn emit(event: &FromJob) {
    let mut out = io::stdout().lock();
    if let Ok(text) = serde_json::to_string(event) {
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
    }
}

fn line(text: String) {
    emit(&FromJob::Line { text });
}

fn force(text: String) {
    emit(&FromJob::Force { text });
}

/// File defaults, then `--param` overrides (last one wins). Lists every required param left unset.
pub fn merge_params(
    job: &Job,
    overrides: &[(String, String)],
) -> Result<BTreeMap<String, String>, Vec<String>> {
    let mut errors: Vec<String> = overrides
        .iter()
        .filter(|(name, _)| !job.params.contains_key(name))
        .map(|(name, _)| format!("unknown param `{name}`"))
        .collect();
    let mut params = BTreeMap::new();
    for (name, default) in &job.params {
        let set = overrides.iter().rev().find(|(n, _)| n == name);
        match set.map(|(_, v)| v.clone()).or_else(|| default.clone()) {
            Some(value) => {
                params.insert(name.clone(), value);
            }
            None => errors.push(format!("missing required param `{name}`")),
        }
    }
    if errors.is_empty() {
        Ok(params)
    } else {
        Err(errors)
    }
}

/// The only environment a child gets.
// shortcut: HOME is the working folder, not a per-job folder; job env vars and GIT_SSH_COMMAND
// do not exist until the job model and git land (M3, M5).
fn scrubbed_env() -> io::Result<Vec<(&'static str, OsString)>> {
    let mut env = Vec::new();
    for key in ["PATH", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            env.push((key, value));
        }
    }
    env.push(("HOME", std::env::current_dir()?.into_os_string()));
    Ok(env)
}

/// Longest piece of a child's output read at once. A longer line is split, so a stream with no
/// newlines cannot grow the memory of the run.
const MAX_LINE: u64 = 64 * 1024;

/// Copies one child stream to the channel a line at a time, so the stream is always drained.
/// The channel is bounded, so a slow reader slows the child down instead of queuing its output.
fn pump<R: Read>(source: R, is_stdout: bool, tx: mpsc::SyncSender<(bool, String)>) {
    let mut reader = BufReader::new(source);
    loop {
        let mut line = Vec::new();
        match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        let text = String::from_utf8_lossy(&line).into_owned();
        if tx.send((is_stdout, text)).is_err() {
            break;
        }
    }
}

/// What a finished command left behind: its exit status and, with `capture`, its stdout.
struct Ran {
    status: ExitStatus,
    out: Option<String>,
    stop: Option<Stop>,
}

/// Echoes and runs `argv` with the scrubbed environment, sending its output as it arrives.
/// stdout and stderr are read on their own threads, so neither pipe can fill up and stall the
/// child. Output is kept only when `capture` is set. Past `control`'s deadline, or on a stop
/// request, the child's whole process group is killed and the stop is recorded.
// shortcut: a command that reads /dev/tty (sudo, ssh passphrase) is stopped as a background
// group, and the daemon has no terminal, so this only affects `tide run` in a terminal.
fn exec(
    session: &SharedSession,
    argv: &[String],
    capture: bool,
    control: Control,
) -> io::Result<Ran> {
    line(format!("$ {}", argv.join(" ")));
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(scrubbed_env()?)
        // The child leads its own group, so killing the group also takes its background children.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (tx, rx) = mpsc::sync_channel(256);
    COMMAND_GROUP.store(child.id() as i32, Ordering::SeqCst);
    let tx_err = tx.clone();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || pump(stdout, true, tx));
    }
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || pump(stderr, false, tx_err));
    }

    let mut out = capture.then(String::new);
    let mut stop = None;
    let mut stopped_at = None;
    loop {
        if stop.is_none() {
            stop = control.stop();
            if let Some(reason) = stop {
                // SAFETY: killpg only signals the group this command started, whose id is its pid.
                unsafe {
                    libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
                }
                session.borrow_mut().stopped = Some(reason);
                stopped_at = Some(Instant::now());
            }
        }
        if stopped_at.is_some_and(|at: Instant| at.elapsed() > DRAIN) {
            break;
        }
        match rx.recv_timeout(POLL) {
            Ok((is_stdout, text)) => {
                if let (true, Some(out)) = (is_stdout, out.as_mut())
                    && out.len() + text.len() < CAPTURE_CAP
                {
                    out.push_str(&text);
                    out.push('\n');
                }
                line(text);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait()?;
    COMMAND_GROUP.store(0, Ordering::SeqCst);
    Ok(Ran { status, out, stop })
}

/// `cmd`, `log` and `notify` for a step. The runner's versions replace the load-time stubs.
fn install_globals(lua: &Lua, session: &SharedSession) -> mlua::Result<()> {
    let globals = lua.globals();

    globals.set(
        "log",
        lua.create_function(move |_, args: MultiValue| {
            let text: Vec<String> = args
                .iter()
                .map(Value::to_string)
                .collect::<mlua::Result<_>>()?;
            line(text.join(" "));
            Ok(())
        })?,
    )?;

    globals.set(
        "notify",
        lua.create_function(move |_, message: String| {
            line(format!("notify: {message}"));
            Ok(())
        })?,
    )?;

    let shared = Rc::clone(session);
    globals.set(
        "cmd",
        lua.create_function(move |lua, (argv, opts): (Table, Option<Table>)| {
            // A hole (nil) would make sequence_values stop early and run a shorter command.
            let len = argv.raw_len();
            if argv.pairs::<Value, Value>().count() != len {
                return Err(mlua::Error::RuntimeError(
                    "cmd argv must be a list of strings".into(),
                ));
            }
            let argv: Vec<String> = (1..=len)
                .map(|i| argv.get(i))
                .collect::<mlua::Result<_>>()?;
            if argv.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "cmd needs a program to run".into(),
                ));
            }
            let flag = |name: &str| -> mlua::Result<bool> {
                Ok(match &opts {
                    Some(opts) => opts.get::<Option<bool>>(name)?.unwrap_or(false),
                    None => false,
                })
            };
            let (ignore_failure, capture) = (flag("ignore_failure")?, flag("capture")?);

            let control = shared.borrow().control;
            if let Some(stop) = control.stop() {
                shared.borrow_mut().stopped = Some(stop);
                return Err(mlua::Error::RuntimeError(format!(
                    "cmd {}",
                    stop.describe()
                )));
            }
            let ran = exec(&shared, &argv, capture, control)
                .map_err(|e| mlua::Error::RuntimeError(format!("cannot run `{}`: {e}", argv[0])))?;
            if let Some(stop) = ran.stop {
                return Err(mlua::Error::RuntimeError(format!(
                    "cmd {}",
                    stop.describe()
                )));
            }
            let ok = ran.status.success();
            if !ok && !ignore_failure {
                return Err(mlua::Error::RuntimeError(format!("cmd: {}", ran.status)));
            }
            let result = lua.create_table()?;
            result.set("ok", ok)?;
            result.set("code", ran.status.code())?;
            if let Some(out) = ran.out {
                result.set("out", out)?;
            }
            Ok(result)
        })?,
    )?;
    Ok(())
}

/// The Lua state of a run, with the function of each step (`None` for command steps) in step
/// order, and the `always` function if there is one.
struct Loaded {
    lua: Lua,
    functions: Vec<Option<Function>>,
    always: Option<Function>,
}

/// A fresh Lua state with the globals installed, the job file loaded again (§4.7, §7.4).
fn load_steps(path: &str, source: &str, session: &SharedSession) -> mlua::Result<Loaded> {
    let lua = loader::sandbox()?;
    // The run's own stop covers loading too, so a timeout here ends as timed_out.
    install_run_hook(&lua, session)?;
    let root: Table = lua.load(source).set_name(format!("@{path}")).eval()?;
    // Installed after the file runs, so top-level code never reaches the real commands.
    install_globals(&lua, session)?;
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
fn install_run_hook(lua: &Lua, session: &SharedSession) -> mlua::Result<()> {
    let shared = Rc::clone(session);
    lua.set_hook(
        HookTriggers {
            every_nth_instruction: Some(loader::HOOK_EVERY),
            ..HookTriggers::new()
        },
        move |_, _| {
            let control = shared.borrow().control;
            match control.stop() {
                None => Ok(VmState::Continue),
                Some(stop) => {
                    shared.borrow_mut().stopped = Some(stop);
                    Err(mlua::Error::RuntimeError(format!(
                        "run {}",
                        stop.describe()
                    )))
                }
            }
        },
    )
}

/// The `ctx` passed to a function step. Phase 1 has no git, runs or UI, so those are placeholders.
// shortcut: job.name is the file stem, job.path is empty, schedule is nil, run_id and
// run_number are fixed, git is empty; upgrade with the database and git milestones (M4, M5).
fn make_ctx(lua: &Lua, job_name: &str, params: &BTreeMap<String, String>) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;
    let values = lua.create_table()?;
    for (name, value) in params {
        values.set(name.as_str(), value.as_str())?;
    }
    ctx.set("params", values)?;
    let info = lua.create_table()?;
    info.set("name", job_name)?;
    info.set("path", "")?;
    ctx.set("job", info)?;
    ctx.set("git", lua.create_table()?)?;
    ctx.set("run_id", "local")?;
    ctx.set("run_number", 1)?;
    Ok(ctx)
}

/// Runs the steps in order, stopping at the first failure, then `always` whatever happened.
pub fn run(path: &str, source: &str, job: &Job, params: &BTreeMap<String, String>) -> Outcome {
    let control = Control {
        deadline: None,
        cancellable: true,
    };
    let session: SharedSession = Rc::new(RefCell::new(Session {
        control,
        stopped: None,
    }));
    let job_name = Path::new(path)
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let loaded = match load_steps(path, source, &session) {
        Ok(loaded) => loaded,
        Err(e) => {
            return match session.borrow().stopped {
                Some(stop) => {
                    force(format!("loading the job file {}", stop.describe()));
                    stop.outcome()
                }
                None => {
                    force(format!("cannot start run: {}", loader::lua_err(e)));
                    Outcome::ConfigError
                }
            };
        }
    };
    if loaded.functions.len() != job.steps.len() {
        force("cannot start run: the job file no longer matches its check".into());
        return Outcome::ConfigError;
    }

    let mut outcome = Outcome::Passed;
    let mut failed_step = None;
    for (step, function) in job.steps.iter().zip(&loaded.functions) {
        if let Some(stop) = control.stop() {
            session.borrow_mut().stopped = Some(stop);
        }
        let stopped = session.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            force(format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        let result = match (&step.run, function) {
            (Run::Command(args), _) => {
                match args
                    .iter()
                    .map(|arg| fill(arg, params))
                    .collect::<Option<Vec<_>>>()
                {
                    Some(argv) => exec(&session, &argv, false, control)
                        .map_err(|e| e.to_string())
                        .and_then(|ran| match ran.status.success() {
                            true => Ok(()),
                            false => Err(ran.status.to_string()),
                        }),
                    None => Err("a placeholder has no value".into()),
                }
            }
            (Run::Function, Some(f)) => make_ctx(&loaded.lua, &job_name, params)
                .and_then(|ctx| f.call::<()>(ctx))
                .map_err(loader::lua_err),
            (Run::Function, None) => Err("the step has no function".into()),
        };
        // Checked even when the step returned normally, since Lua can swallow the stop with pcall.
        let stopped = session.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            force(format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        if let Err(message) = result {
            outcome = Outcome::Failed;
            failed_step = Some(step.name.clone());
            force(format!("step `{}` failed: {message}", step.name));
            break;
        }
    }

    emit(&FromJob::StepsDone);
    if let Some(always) = &loaded.always {
        session.borrow_mut().control = Control {
            deadline: Some(Instant::now() + ALWAYS_GRACE),
            cancellable: false,
        };
        let status = outcome.name();
        let result = make_ctx(&loaded.lua, &job_name, params)
            .and_then(|ctx| {
                ctx.set("status", status)?;
                ctx.set("failed_step", failed_step.clone())?;
                always.call::<()>(ctx)
            })
            .map_err(loader::lua_err);
        if let Err(message) = result {
            force(format!("always failed: {message}"));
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
    let Ok(ToJob::Run {
        path,
        source,
        params,
    }) = serde_json::from_str(&first)
    else {
        force("the job process got no run to start".into());
        emit(&FromJob::Status {
            outcome: Outcome::Failed.name().into(),
        });
        return;
    };

    let outcome = match loader::load(&path, &source) {
        Ok(job) => run(&path, &source, &job, &params),
        Err(errors) => {
            for error in errors {
                force(format!("cannot start run: {error}"));
            }
            Outcome::ConfigError
        }
    };
    emit(&FromJob::Status {
        outcome: outcome.name().into(),
    });
}

#[cfg(test)]
mod tests {
    use super::{MAX_LINE, pump};
    use std::io::{self, Read};
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn a_stream_without_newlines_is_split_into_bounded_pieces() {
        let (tx, rx) = mpsc::sync_channel(4);
        let source = io::repeat(b'x').take(3 * MAX_LINE + 7);
        let reader = thread::spawn(move || pump(source, true, tx));
        let pieces: Vec<String> = rx.iter().map(|(_, piece)| piece).collect();
        reader.join().unwrap();
        assert!(
            pieces.iter().all(|p| p.len() as u64 <= MAX_LINE),
            "pieces too long"
        );
        assert_eq!(
            pieces.iter().map(String::len).sum::<usize>() as u64,
            3 * MAX_LINE + 7
        );
    }
}
