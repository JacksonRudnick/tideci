//! Messages between `tide run` (the supervisor) and the job process it starts with `exec-job`.
//! Each message is one line of JSON. The job process runs the Lua; the supervisor owns the log.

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

/// Supervisor to job process, on the job's stdin.
#[derive(Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum ToJob {
    /// The first message: the job to run, with its final params and the `HOME` its commands get.
    Run {
        file: JobFile,
        params: BTreeMap<String, String>,
        home: String,
    },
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
    /// A command started in its own process group, which the supervisor must kill if it has to
    /// end the run without the job's help.
    GroupStarted { group: i32 },
    /// That command has been reaped, so its group id may be reused.
    GroupEnded { group: i32 },
    /// The steps have finished and `always` is about to run.
    StepsDone,
    /// The last message: the final outcome.
    Status { outcome: Outcome },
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
