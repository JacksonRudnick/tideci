//! `tide run` side of a run. The Lua runs in a job process (`tide exec-job`) in its own process
//! group, so a stop can always end it, even a loop that catches its own errors. This side owns
//! the log: numbering, timestamps, secret masking and the size cap.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::protocol::{FromJob, Outcome, Stop, ToJob};
use crate::runner::ALWAYS_GRACE;

/// Largest run log written to the terminal before it is cut off.
const LOG_CAP: usize = 50 * 1024 * 1024;

/// How often the job's events and the deadline and cancel flag are checked.
const POLL: Duration = Duration::from_millis(50);

/// After a kill, how long events already sent by the job are still printed.
const DRAIN: Duration = Duration::from_secs(1);

/// After a stop, how long the steps have to wind down before the job process is killed.
const STEP_GRACE: Duration = Duration::from_secs(5);

/// Extra time past `always`'s own grace, before the job process is killed as a last resort.
const KILL_SLACK: Duration = Duration::from_secs(5);

/// Set by Ctrl+C or SIGTERM.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// The process group of the running job process, or 0 when none is running.
static JOB_GROUP: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_interrupt(_signal: libc::c_int) {
    // A second interrupt kills the job process and exits at once, for a job that ignores stops.
    if CANCEL.swap(true, Ordering::SeqCst) {
        let group = JOB_GROUP.load(Ordering::SeqCst);
        // SAFETY: killpg and _exit are async-signal-safe, and the group is one this process made.
        unsafe {
            if group > 0 {
                libc::killpg(group, libc::SIGKILL);
            }
            libc::_exit(130)
        }
    }
}

/// Makes Ctrl+C and SIGTERM cancel the run instead of killing `tide` at once.
pub fn install_cancel_handler() {
    // SAFETY: the handler only touches atomics and calls async-signal-safe functions.
    unsafe {
        let handler = on_interrupt as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
}

/// Runs a job with the given final params, stopping it at `timeout` or on Ctrl+C.
pub fn run(
    path: &str,
    source: &str,
    params: &BTreeMap<String, String>,
    secrets: &[String],
    timeout: Duration,
) -> Outcome {
    let mut printer = Printer::new(secrets);
    let mut child = match spawn_job() {
        Ok(child) => child,
        Err(e) => {
            printer.force(&format!("cannot start the job process: {e}"));
            printer.status(&Outcome::Failed);
            return Outcome::Failed;
        }
    };
    let mut stdin = child.stdin.take().expect("job stdin is piped");
    let stdout = child.stdout.take().expect("job stdout is piped");
    JOB_GROUP.store(child.id() as i32, Ordering::SeqCst);
    send(
        &mut stdin,
        &ToJob::Run {
            path: path.into(),
            source: source.into(),
            params: params.clone(),
        },
    );

    let (tx, rx) = mpsc::sync_channel(1024);
    if let Some(stderr) = child.stderr.take() {
        // A job's stderr (a panic, say) is logged like its stdout, so it is masked too.
        let tx_err = tx.clone();
        thread::spawn(move || {
            for text in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx_err.send(FromJob::Line { text }).is_err() {
                    break;
                }
            }
        });
    }
    thread::spawn(move || {
        for text in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(event) = serde_json::from_str::<FromJob>(&text)
                && tx.send(event).is_err()
            {
                break;
            }
        }
    });

    let deadline = Instant::now() + timeout;
    let mut stop: Option<(Stop, Instant)> = None;
    let mut steps_done: Option<Instant> = None;
    let mut status: Option<Outcome> = None;
    let mut killed = false;
    loop {
        if stop.is_none() {
            let reason = if Instant::now() >= deadline {
                Some(Stop::TimedOut)
            } else if CANCEL.load(Ordering::SeqCst) {
                Some(Stop::Cancelled)
            } else {
                None
            };
            if let Some(reason) = reason {
                send(&mut stdin, &ToJob::Stop { stop: reason });
                stop = Some((reason, Instant::now()));
            }
        }
        // Once the steps are done, `always` gets its grace; before that, the steps get
        // STEP_GRACE after a stop. A job that ignores both is killed.
        let kill_at = match (steps_done, stop) {
            (Some(done), _) => Some(done + ALWAYS_GRACE + KILL_SLACK),
            (None, Some((_, at))) => Some(at + STEP_GRACE),
            (None, None) => None,
        };
        if kill_at.is_some_and(|at| Instant::now() >= at) {
            // SAFETY: killpg only signals the group this process started, whose id is its pid.
            unsafe {
                libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
            }
            killed = true;
            printer.force("the run did not stop in time, so its job process was killed");
            // Events the job sent before it died still belong in the log.
            let until = Instant::now() + DRAIN;
            while Instant::now() < until {
                match rx.recv_timeout(POLL) {
                    Ok(event) => handle(event, &mut printer, &mut steps_done, &mut status),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            break;
        }
        match rx.recv_timeout(POLL) {
            Ok(event) => handle(event, &mut printer, &mut steps_done, &mut status),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    JOB_GROUP.store(0, Ordering::SeqCst);
    let exit = child.wait();

    let outcome = match (status, stop, killed) {
        (Some(outcome), _, _) => outcome,
        (None, Some((reason, _)), _) => reason.outcome(),
        (None, None, true) => Outcome::Failed,
        (None, None, false) => {
            let how = exit.map_or_else(|e| e.to_string(), |s| s.to_string());
            printer.force(&format!("the job process ended unexpectedly ({how})"));
            Outcome::Failed
        }
    };
    printer.status(&outcome);
    outcome
}

fn handle(
    event: FromJob,
    printer: &mut Printer,
    steps_done: &mut Option<Instant>,
    status: &mut Option<Outcome>,
) {
    match event {
        FromJob::Line { text } => printer.line(&text),
        FromJob::Force { text } => printer.force(&text),
        FromJob::StepsDone => *steps_done = Some(Instant::now()),
        FromJob::Status { outcome } => *status = Some(Outcome::from_name(&outcome)),
    }
}

/// `tide exec-job`, in its own process group, with its stdin and stdout piped to the run.
fn spawn_job() -> io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg("exec-job")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
}

/// Sends one message to the job process. A job that has already exited just ignores it.
fn send(stdin: &mut ChildStdin, message: &ToJob) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = writeln!(stdin, "{text}");
        let _ = stdin.flush();
    }
}

/// Numbers, timestamps and masks each line of the run log, printing it to the terminal. Every
/// line leaves the run through here, so masking and the size cap apply everywhere.
struct Printer {
    lines: usize,
    bytes: usize,
    truncated: bool,
    secrets: Vec<String>,
}

impl Printer {
    fn new(secrets: &[String]) -> Self {
        Printer {
            lines: 0,
            bytes: 0,
            truncated: false,
            secrets: secrets.to_vec(),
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
            let marker = self.format("log truncated: the run log reached its size cap");
            println!("{marker}");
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

/// Replaces each secret value in `text` with `***`. Empty values are skipped.
fn mask(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_string(), |text, secret| {
            text.replace(secret.as_str(), "***")
        })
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

#[cfg(test)]
mod tests {
    use super::{mask, utc_timestamp};

    #[test]
    fn timestamps_are_utc_iso_8601() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_763_000_000), "2025-11-13T02:13:20Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn secrets_are_masked_and_empty_ones_are_ignored() {
        let secrets = ["hunter2".to_string(), String::new()];
        assert_eq!(mask("a hunter2 b", &secrets), "a *** b");
        assert_eq!(mask("abc", &secrets), "abc");
    }
}
