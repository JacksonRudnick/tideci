use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mlua::{Function, HookTriggers, Lua, MultiValue, Table, Value, VmState};

use crate::loader::{self, Job, Run, fill};

/// Largest run log written to the terminal before it is cut off.
const LOG_CAP: usize = 50 * 1024 * 1024;

/// How often a running command is checked for a deadline or cancel.
const POLL: Duration = Duration::from_millis(50);

/// Time `always` gets after a run is stopped early, or on any run, for its own commands.
const ALWAYS_GRACE: Duration = Duration::from_secs(60);

/// How long output may still arrive after a kill. A child that left the group can hold the pipes
/// open, so the run cannot wait for them past this.
const DRAIN: Duration = Duration::from_secs(1);

/// Set by Ctrl+C. Only the signal handler and the command wait loop touch it.
static CANCEL: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_signal: libc::c_int) {
    // A second interrupt exits at once, for a Lua loop that never reaches a command to see the flag.
    if CANCEL.swap(true, Ordering::SeqCst) {
        // SAFETY: _exit is async-signal-safe and skips cleanup, which is the point here.
        unsafe { libc::_exit(130) }
    }
}

/// Makes Ctrl+C and SIGTERM cancel the run instead of killing `tide` at once.
pub fn install_cancel_handler() {
    // SAFETY: the handler only touches an atomic, and _exit, both safe inside a signal handler.
    unsafe {
        let handler = on_interrupt as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    ConfigError,
}

impl Outcome {
    fn name(&self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::TimedOut => "timed_out",
            Outcome::Cancelled => "cancelled",
            Outcome::ConfigError => "config_error",
        }
    }
}

/// Why a run stopped before its steps finished.
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    TimedOut,
    Cancelled,
}

impl Stop {
    fn outcome(self) -> Outcome {
        match self {
            Stop::TimedOut => Outcome::TimedOut,
            Stop::Cancelled => Outcome::Cancelled,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Stop::TimedOut => "timed out",
            Stop::Cancelled => "cancelled",
        }
    }
}

/// When a command must stop. `cancellable` is off for `always`, so Ctrl+C cannot skip cleanup.
#[derive(Clone, Copy)]
struct Control {
    deadline: Instant,
    cancellable: bool,
}

impl Control {
    fn stop(&self) -> Option<Stop> {
        if Instant::now() >= self.deadline {
            Some(Stop::TimedOut)
        } else if self.cancellable && CANCEL.load(Ordering::SeqCst) {
            Some(Stop::Cancelled)
        } else {
            None
        }
    }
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

/// Replaces each secret value in `text` with `***`. Empty values are skipped.
fn mask(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_string(), |text, secret| {
            text.replace(secret.as_str(), "***")
        })
}

/// Numbers, timestamps and masks each line of the run log, printing it to the terminal. Every
/// line leaves the run through here, so masking and the size cap apply everywhere.
/// It also holds the state the run's commands share: when they must stop, and why one did.
struct Log {
    lines: usize,
    bytes: usize,
    truncated: bool,
    secrets: Vec<String>,
    control: Control,
    stopped: Option<Stop>,
}

impl Log {
    fn new(secrets: &[String], control: Control) -> Self {
        Log {
            lines: 0,
            bytes: 0,
            truncated: false,
            secrets: secrets.to_vec(),
            control,
            stopped: None,
        }
    }

    /// Writes a line, or once only the truncation marker, after the size cap is reached.
    fn line(&mut self, text: &str) {
        if self.truncated {
            return;
        }
        let line = self.format(text);
        if self.bytes + line.len() + 1 > LOG_CAP {
            self.truncated = true;
            println!(
                "{}",
                self.format("log truncated: the run log reached its size cap")
            );
            return;
        }
        self.bytes += line.len() + 1;
        println!("{line}");
    }

    /// Writes a line even past the cap, so failures keep their cause after the cap is reached.
    fn force(&mut self, text: &str) {
        let line = self.format(text);
        println!("{line}");
    }

    /// Writes the final status, unmasked: fixed text that never carries a secret.
    fn status(&mut self, outcome: &Outcome) {
        self.lines += 1;
        println!("{:04} {} status: {}", self.lines, now(), outcome.name());
    }

    fn format(&mut self, text: &str) -> String {
        self.lines += 1;
        format!("{:04} {} {}", self.lines, now(), mask(text, &self.secrets))
    }
}

fn now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc_timestamp(secs)
}

/// `secs` since the Unix epoch, as `YYYY-MM-DDTHH:MM:SSZ` (UTC). Civil-date algorithm from
/// Howard Hinnant's `days_from_civil` / `civil_from_days`, so no date crate is needed.
fn utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The run log, shared with the Lua globals that write to it.
type SharedLog = Rc<RefCell<Log>>;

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
/// The channel is bounded, so a slow terminal slows the child down instead of queuing its output.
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

/// Echoes and runs `argv` with the scrubbed environment, logging its output as it arrives.
/// stdout and stderr are read on their own threads, so neither pipe can fill up and stall the
/// child. Output is kept only when `capture` is set. Past `control`'s deadline, or on Ctrl+C,
/// the child's whole process group is killed and the stop is recorded in the log.
fn exec(log: &SharedLog, argv: &[String], capture: bool, control: Control) -> io::Result<Ran> {
    log.borrow_mut().line(&format!("$ {}", argv.join(" ")));
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(scrubbed_env()?)
        // The child leads its own group, so killing the group also takes its background children.
        // shortcut: a command that reads /dev/tty (sudo, ssh passphrase) is stopped as a background
        // group. The daemon has no terminal, so this only affects `tide run` in a terminal.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (tx, rx) = mpsc::sync_channel(256);
    let tx_err = tx.clone();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || pump(stdout, true, tx));
    }
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || pump(stderr, false, tx_err));
    }

    // Captured output is kept up to the log cap, so a huge capture cannot exhaust memory.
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
                log.borrow_mut().stopped = Some(reason);
                stopped_at = Some(Instant::now());
            }
        }
        if stopped_at.is_some_and(|at: Instant| at.elapsed() > DRAIN) {
            break;
        }
        match rx.recv_timeout(POLL) {
            Ok((is_stdout, line)) => {
                if let (true, Some(out)) = (is_stdout, out.as_mut())
                    && out.len() + line.len() < LOG_CAP
                {
                    out.push_str(&line);
                    out.push('\n');
                }
                log.borrow_mut().line(&line);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait()?;
    Ok(Ran { status, out, stop })
}

/// `cmd`, `log` and `notify` for a step. The runner's versions replace the load-time stubs.
fn install_globals(lua: &Lua, log: &SharedLog) -> mlua::Result<()> {
    let globals = lua.globals();

    let shared = Rc::clone(log);
    globals.set(
        "log",
        lua.create_function(move |_, args: MultiValue| {
            let text: Vec<String> = args
                .iter()
                .map(Value::to_string)
                .collect::<mlua::Result<_>>()?;
            shared.borrow_mut().line(&text.join(" "));
            Ok(())
        })?,
    )?;

    let shared = Rc::clone(log);
    globals.set(
        "notify",
        lua.create_function(move |_, message: String| {
            shared.borrow_mut().line(&format!("notify: {message}"));
            Ok(())
        })?,
    )?;

    let shared = Rc::clone(log);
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
fn load_steps(path: &str, source: &str, log: &SharedLog) -> mlua::Result<Loaded> {
    let lua = loader::sandbox()?;
    // The run's own deadline covers loading too, so a timeout here ends as timed_out.
    install_run_hook(&lua, log)?;
    let root: Table = lua.load(source).set_name(format!("@{path}")).eval()?;
    // Installed after the file runs, so top-level code never reaches the real commands.
    install_globals(&lua, log)?;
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

/// Stops Lua code once the run's deadline passes or Ctrl+C is pressed, by raising an error the
/// step returns. Each step still returns through the run loop, which records the stop.
// shortcut: a job that catches the error with pcall inside a loop keeps running until it stops
// itself; nothing here can end a Lua state by force.
fn install_run_hook(lua: &Lua, log: &SharedLog) -> mlua::Result<()> {
    let shared = Rc::clone(log);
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
/// Every value in `secrets` is masked wherever it would appear in the log.
pub fn run(
    path: &str,
    source: &str,
    job: &Job,
    params: &BTreeMap<String, String>,
    secrets: &[String],
    timeout: Duration,
) -> Outcome {
    let control = Control {
        deadline: Instant::now() + timeout,
        cancellable: true,
    };
    let log: SharedLog = Rc::new(RefCell::new(Log::new(secrets, control)));
    let job_name = Path::new(path)
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let loaded = match load_steps(path, source, &log) {
        Ok(loaded) => loaded,
        Err(e) => {
            let stopped = log.borrow().stopped;
            return match stopped {
                Some(stop) => {
                    log.borrow_mut()
                        .force(&format!("loading the job file {}", stop.describe()));
                    finish(&log, stop.outcome())
                }
                None => {
                    log.borrow_mut()
                        .line(&format!("cannot start run: {}", loader::lua_err(e)));
                    finish(&log, Outcome::ConfigError)
                }
            };
        }
    };
    if loaded.functions.len() != job.steps.len() {
        log.borrow_mut()
            .line("cannot start run: the job file no longer matches its check");
        return finish(&log, Outcome::ConfigError);
    }

    let mut outcome = Outcome::Passed;
    let mut failed_step = None;
    for (step, function) in job.steps.iter().zip(&loaded.functions) {
        if let Some(stop) = control.stop() {
            log.borrow_mut().stopped = Some(stop);
        }
        let stopped = log.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            log.borrow_mut()
                .force(&format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        let result = match (&step.run, function) {
            (Run::Command(args), _) => {
                match args
                    .iter()
                    .map(|arg| fill(arg, params))
                    .collect::<Option<Vec<_>>>()
                {
                    Some(argv) => exec(&log, &argv, false, control)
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
        let stopped = log.borrow().stopped;
        if let Some(stop) = stopped {
            outcome = stop.outcome();
            failed_step = Some(step.name.clone());
            log.borrow_mut()
                .force(&format!("step `{}` {}", step.name, stop.describe()));
            break;
        }
        if let Err(message) = result {
            outcome = Outcome::Failed;
            failed_step = Some(step.name.clone());
            log.borrow_mut()
                .force(&format!("step `{}` failed: {message}", step.name));
            break;
        }
    }

    if let Some(always) = &loaded.always {
        log.borrow_mut().control = Control {
            deadline: Instant::now() + ALWAYS_GRACE,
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
            log.borrow_mut().force(&format!("always failed: {message}"));
            // A broken `always` never hides a step failure, but it fails a run that passed.
            if outcome == Outcome::Passed {
                outcome = Outcome::Failed;
            }
        }
    }
    finish(&log, outcome)
}

/// Logs the final status, which the CLI turns into the exit code.
fn finish(log: &SharedLog, outcome: Outcome) -> Outcome {
    log.borrow_mut().status(&outcome);
    outcome
}

#[cfg(test)]
mod tests {
    use super::{MAX_LINE, mask, pump, utc_timestamp};
    use std::io::{self, Read};
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn timestamps_are_utc_iso_8601() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_763_000_000), "2025-11-13T02:13:20Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
    }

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

    #[test]
    fn secrets_are_masked_and_empty_ones_are_ignored() {
        let secrets = ["hunter2".to_string(), String::new()];
        assert_eq!(mask("a hunter2 b", &secrets), "a *** b");
        assert_eq!(mask("abc", &secrets), "abc");
    }
}
