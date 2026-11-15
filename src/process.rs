//! Running one command for the job process: spawn it in its own group, stream its output, and
//! kill it on a stop.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use crate::poll::{DRAIN, Polled, poll};
use crate::protocol::{CommandEnv, FromJob, Stop, emit, line};
use crate::stop::{self, SharedStop};

/// The process group of the command running now, or 0 when none is.
static COMMAND_GROUP: AtomicI32 = AtomicI32::new(0);

/// Most captured output kept in memory for one command. Lua's memory limit does not count it.
const CAPTURE_CAP: usize = 50 * 1024 * 1024;

/// Longest piece of a child's output read at once. A longer line is split, so a stream with no
/// newlines cannot grow the memory of the run.
const MAX_LINE: u64 = 64 * 1024;

/// Kills every process in `group`. Does nothing for a group id of 0 or less.
pub fn kill_group(group: i32) {
    if group > 0 {
        // SAFETY: killpg only signals a group, and every id passed here is a process group this
        // program started, whose id is the pid of its leader.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
}

/// Kills the running command's group, so no command outlives the job process that started it.
pub fn kill_command_group() {
    kill_group(COMMAND_GROUP.load(Ordering::SeqCst));
}

/// The environment a child gets: the scrubbed base, then the caller's variables.
// shortcut: no GIT_SSH_COMMAND yet, it comes with git (M5).
fn scrubbed_env(env: &CommandEnv) -> Vec<(String, OsString)> {
    let mut vars = Vec::new();
    for key in ["PATH", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            vars.push((key.to_string(), value));
        }
    }
    vars.push(("HOME".to_string(), env.home.clone().into()));
    vars.extend(env.vars.iter().map(|(k, v)| (k.clone(), v.clone().into())));
    vars
}

/// An argument as the log shows it: bare if it is made of safe characters, else in POSIX single
/// quotes. For display only: the command runs from its argument list, with no shell.
fn quote(arg: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c);
    if !arg.is_empty() && arg.chars().all(safe) {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[derive(Clone, Copy)]
enum Stream {
    Stdout,
    Stderr,
}

/// Copies one child stream to the channel a line at a time, so the stream is always drained.
/// The channel is bounded, so a slow reader slows the child down instead of queuing its output.
fn pump<R: Read>(source: R, stream: Stream, tx: mpsc::SyncSender<(Stream, String)>) {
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
        if tx.send((stream, text)).is_err() {
            break;
        }
    }
}

/// What a finished command left behind: its exit status and, with `capture`, its stdout.
pub struct Ran {
    pub status: ExitStatus,
    pub out: Option<String>,
    pub stop: Option<Stop>,
}

/// Echoes and runs `argv` with the scrubbed environment, sending its output as it arrives.
/// stdout and stderr are read on their own threads, so neither pipe can fill up and stall the
/// child. Output is kept only when `capture` is set. Past the run's deadline, or on a stop
/// request, the child's whole process group is killed and the stop is recorded.
// shortcut: a command that reads /dev/tty (sudo, ssh passphrase) is stopped as a background
// group, and the daemon has no terminal, so this only affects `tide run` in a terminal.
pub fn exec(
    shared: &SharedStop,
    env: &CommandEnv,
    argv: &[String],
    capture: bool,
) -> io::Result<Ran> {
    let echo: Vec<String> = argv.iter().map(|arg| quote(arg)).collect();
    line(format!("$ {}", echo.join(" ")));
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(scrubbed_env(env))
        .current_dir(&env.workdir)
        // The child leads its own group, so killing the group also takes its background children.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let group = child.id() as i32;
    COMMAND_GROUP.store(group, Ordering::SeqCst);
    // Lets the supervisor kill this group if it must end the run without the job's help.
    emit(&FromJob::GroupStarted { group });
    let (tx, rx) = mpsc::sync_channel(256);
    let tx_err = tx.clone();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || pump(stdout, Stream::Stdout, tx));
    }
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || pump(stderr, Stream::Stderr, tx_err));
    }

    let mut out = capture.then(String::new);
    let mut stop = None;
    let mut stopped_at: Option<Instant> = None;
    loop {
        if stop.is_none() {
            stop = stop::check(shared);
            if stop.is_some() {
                kill_group(group);
                stopped_at = Some(Instant::now());
            }
        }
        if stopped_at.is_some_and(|at| at.elapsed() > DRAIN) {
            break;
        }
        match poll(&rx) {
            Polled::Item((stream, text)) => {
                if let (Stream::Stdout, Some(out)) = (stream, out.as_mut())
                    && out.len() + text.len() < CAPTURE_CAP
                {
                    out.push_str(&text);
                    out.push('\n');
                }
                line(text);
            }
            Polled::Idle => {}
            Polled::Closed => break,
        }
    }
    let status = child.wait()?;
    COMMAND_GROUP.store(0, Ordering::SeqCst);
    emit(&FromJob::GroupEnded { group });
    Ok(Ran { status, out, stop })
}
