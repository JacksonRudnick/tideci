//! The supervisor side of a run. The Lua runs in a job process (`tide exec-job`) in its own process
//! group, so a stop can always end it, even a loop that catches its own errors. This side follows
//! the job's events into the run log (see `log`). The caller picks the log's destination, the
//! commands' folders and env, and how the run is cancelled.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::log::RunLog;
use crate::poll::{DRAIN, Polled, poll};
use crate::process::kill_group;
use crate::protocol::{FromJob, JobStart, Outcome, StepEvent, Stop, ToJob};
use crate::runner::ALWAYS_GRACE;
use crate::stop::Cancel;

/// After a stop, how long the steps have to wind down before the job process is killed.
const STEP_GRACE: Duration = Duration::from_secs(5);

/// Extra time past `always`'s own grace, before the job process is killed as a last resort.
const KILL_SLACK: Duration = Duration::from_secs(5);

pub type NotifyHandler = Box<dyn FnMut(&str) -> Result<(), String> + Send>;

/// Everything a run needs from its caller, besides the log.
pub struct RunConfig {
    pub start: JobStart,
    pub timeout: Duration,
    pub cancel: Arc<Cancel>,
    pub on_step: Box<dyn FnMut(StepEvent) + Send>,
    pub on_notify: NotifyHandler,
}

/// Runs a job, stopping it at `timeout` or when `cancel` is requested. The caller prints the
/// final status line.
pub fn run(config: RunConfig, log: &mut RunLog) -> (Outcome, Option<String>) {
    let RunConfig {
        start,
        timeout,
        cancel,
        mut on_step,
        on_notify,
    } = config;
    let (notify_tx, notify_rx) = mpsc::channel::<String>();
    let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
    let worker = thread::spawn(move || {
        let mut on_notify = on_notify;
        for text in notify_rx {
            let result = on_notify(&text);
            if done_tx.send(result).is_err() {
                break;
            }
        }
    });
    let (outcome, error) = supervise(
        start,
        log,
        timeout,
        &cancel,
        &mut *on_step,
        &notify_tx,
        &done_rx,
    );
    drop(notify_tx);
    let _ = worker.join();
    log_notify_results(&done_rx, log);
    (outcome, error)
}

fn log_notify_results(rx: &mpsc::Receiver<Result<(), String>>, log: &mut RunLog) {
    while let Ok(result) = rx.try_recv() {
        if let Err(e) = result {
            let warning = log.mask(&format!("notify failed: {e}"));
            log.print_past_cap(&warning);
        }
    }
}

/// Starts the job process and follows it to the end, killing it if it will not stop.
fn supervise(
    start: JobStart,
    log: &mut RunLog,
    timeout: Duration,
    cancel: &Cancel,
    on_step: &mut dyn FnMut(StepEvent),
    notify_tx: &mpsc::Sender<String>,
    notify_done: &mpsc::Receiver<Result<(), String>>,
) -> (Outcome, Option<String>) {
    let mut child = match spawn_job() {
        Ok(child) => child,
        Err(e) => {
            log.print_past_cap(&format!("cannot start the job process: {e}"));
            return (Outcome::Failed, None);
        }
    };
    let mut stdin = child.stdin.take().expect("job stdin is piped");
    let stdout = child.stdout.take().expect("job stdout is piped");
    send(&mut stdin, &ToJob::Run(Box::new(start)));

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

    let mut state = JobState::default();
    let deadline = Instant::now() + timeout;
    let mut stop: Option<(Stop, Instant)> = None;
    let mut killed = false;
    loop {
        log_notify_results(notify_done, log);
        if stop.is_none() {
            let reason = if Instant::now() >= deadline {
                Some(Stop::TimedOut)
            } else if cancel.requested() {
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
        let kill_at = match (state.steps_done, stop) {
            (Some(done), _) => Some(done + ALWAYS_GRACE + KILL_SLACK),
            (None, Some((_, at))) => Some(at + STEP_GRACE),
            (None, None) => None,
        };
        let forced = cancel.forced();
        if forced || kill_at.is_some_and(|at| Instant::now() >= at) {
            state.forced = forced;
            kill_run(&child, &state.groups);
            killed = true;
            let why = match forced {
                true => "the run was interrupted twice",
                false => "the run did not stop in time",
            };
            log.print_past_cap(&format!("{why}, so its job process was killed"));
            // Events the job sent before it died still belong in the log. A command it started just
            // before it died can report its group only now, so kill the groups again after draining.
            let until = Instant::now() + DRAIN;
            while Instant::now() < until {
                match poll(&rx) {
                    Polled::Item(event) => state.handle(event, log, on_step, notify_tx),
                    Polled::Idle => {}
                    Polled::Closed => break,
                }
            }
            kill_run(&child, &state.groups);
            break;
        }
        match poll(&rx) {
            Polled::Item(event) => state.handle(event, log, on_step, notify_tx),
            Polled::Idle => {}
            Polled::Closed => break,
        }
    }
    let exit = child.wait();
    log_notify_results(notify_done, log);

    let outcome = match (state.status, state.forced, stop, killed) {
        (Some(outcome), _, _, _) => outcome,
        (None, true, _, _) => Outcome::Cancelled,
        (None, false, Some((reason, _)), _) => reason.outcome(),
        (None, false, None, true) => Outcome::Failed,
        (None, false, None, false) => {
            let how = exit.map_or_else(|e| e.to_string(), |s| s.to_string());
            log.print_past_cap(&format!("the job process ended unexpectedly ({how})"));
            Outcome::Failed
        }
    };
    (outcome, state.error)
}

/// What the supervisor has learned from the job's events.
#[derive(Default)]
struct JobState {
    steps_done: Option<Instant>,
    status: Option<Outcome>,
    error: Option<String>,
    /// The process groups of the commands running now.
    groups: Vec<i32>,
    forced: bool,
}

impl JobState {
    fn handle(
        &mut self,
        event: FromJob,
        log: &mut RunLog,
        on_step: &mut dyn FnMut(StepEvent),
        notify_tx: &mpsc::Sender<String>,
    ) {
        match event {
            FromJob::Line { text } => log.line(&text),
            FromJob::Force { text } => log.print_past_cap(&text),
            FromJob::Notify { text } => {
                let masked = log.mask(&text);
                log.line(&format!("notify: {masked}"));
                if notify_tx.send(masked).is_err() {
                    log.print_past_cap("notify failed: the notification worker stopped");
                }
            }
            FromJob::GroupStarted { group } => self.groups.push(group),
            FromJob::GroupEnded { group } => self.groups.retain(|g| *g != group),
            FromJob::StepStarted { name } => on_step(StepEvent::Started(name)),
            FromJob::StepEnded { name, outcome } => on_step(StepEvent::Ended { name, outcome }),
            FromJob::StepsDone => self.steps_done = Some(Instant::now()),
            FromJob::Status { outcome, error } => {
                self.status = Some(outcome);
                self.error = error;
            }
        }
    }
}

/// Kills the job process's group and every command group it reported, so nothing the run started
/// outlives it. The job process is reaped by the caller's `wait`.
fn kill_run(job: &Child, command_groups: &[i32]) {
    for group in command_groups {
        kill_group(*group);
    }
    kill_group(job.id() as i32);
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
