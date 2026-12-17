//! Messages between the supervisor (`tide run`, later the daemon) and the job process it starts
//! with `exec-job`. Each message is one line of JSON. The job process runs the Lua; the supervisor
//! owns the log.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;

use serde::{Deserialize, Serialize};

use crate::loader::JobFile;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    ConfigError,
    /// The daemon stopped before the run finished.
    Interrupted,
}

/// The snake_case name the log and the wire both use.
impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let name = serde_json::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(name.trim_matches('"'))
    }
}

/// Why a run stopped before its steps finished.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    TimedOut,
    Cancelled,
}

impl Stop {
    pub fn outcome(self) -> Outcome {
        match self {
            Stop::TimedOut => Outcome::TimedOut,
            Stop::Cancelled => Outcome::Cancelled,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Stop::TimedOut => "timed out",
            Stop::Cancelled => "cancelled",
        }
    }
}

/// Where a run's commands start: their `HOME`, working folder and extra variables. The caller
/// chooses all three, so the job process never invents them.
#[derive(Clone, Serialize, Deserialize)]
pub struct CommandEnv {
    pub home: String,
    pub workdir: String,
    /// Set after the scrubbed variables, so they can override them.
    pub vars: Vec<(String, String)>,
}

/// The git source of the job file a run uses.
#[derive(Clone, Serialize, Deserialize)]
pub struct GitInfo {
    pub repo: String,
    pub branch: String,
    pub commit: String,
}

/// The `ctx` values the caller gives a run. Lua reads them; the job process does not look them up.
#[derive(Clone, Serialize, Deserialize)]
pub struct RunContext {
    pub job_name: String,
    pub job_path: String,
    pub schedule: Option<String>,
    pub git: Option<GitInfo>,
    pub run_id: String,
    pub run_number: i64,
}

/// Everything a job process needs to run one job.
#[derive(Serialize, Deserialize)]
pub struct JobStart {
    pub file: JobFile,
    pub params: BTreeMap<String, String>,
    pub env: CommandEnv,
    pub ctx: RunContext,
}

/// Supervisor to job process, on the job's stdin.
#[derive(Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum ToJob {
    /// The first message: the job to run.
    Run(Box<JobStart>),
    /// Sent at most once, when the run must stop.
    Stop { stop: Stop },
}

/// Job process to supervisor, on the job's stdout.
#[derive(Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum FromJob {
    /// A line of the run log. Secrets are not masked here: the supervisor masks every line.
    Line { text: String },
    /// A line that must print even past the log cap, such as a failure.
    Force { text: String },
    /// A custom notification from Lua's `notify(message)`.
    Notify { text: String },
    /// A command started in its own process group, which the supervisor must kill if it has to
    /// end the run without the job's help.
    GroupStarted { group: i32 },
    /// That command has been reaped, so its group id may be reused.
    GroupEnded { group: i32 },
    /// A step is about to run.
    StepStarted { name: String },
    /// A step has finished with this outcome.
    StepEnded { name: String, outcome: Outcome },
    /// The steps have finished and `always` is about to run.
    StepsDone,
    /// The last message: the final outcome and, if any, the step or always error.
    Status {
        outcome: Outcome,
        error: Option<String>,
    },
}

/// A step starting or finishing, as the caller of a run sees it.
#[derive(Debug, PartialEq)]
pub enum StepEvent {
    Started(String),
    Ended { name: String, outcome: Outcome },
}

/// Writes one event for the supervisor, as a line of JSON on stdout.
pub fn emit(event: &FromJob) {
    let mut out = std::io::stdout().lock();
    if let Ok(text) = serde_json::to_string(event) {
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
    }
}

pub fn line(text: String) {
    emit(&FromJob::Line { text });
}

/// Like `line`, but printed even past the log cap, such as a failure.
pub fn print_past_cap(text: String) {
    emit(&FromJob::Force { text });
}
