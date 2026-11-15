//! Messages between `tide run` (the supervisor) and the job process it starts with `exec-job`.
//! Each message is one line of JSON. The job process runs the Lua; the supervisor owns the log.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    ConfigError,
}

impl Outcome {
    pub fn name(&self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::TimedOut => "timed_out",
            Outcome::Cancelled => "cancelled",
            Outcome::ConfigError => "config_error",
        }
    }

    /// Unknown names are a failure, since the job process only sends names it knows.
    pub fn from_name(name: &str) -> Outcome {
        match name {
            "passed" => Outcome::Passed,
            "timed_out" => Outcome::TimedOut,
            "cancelled" => Outcome::Cancelled,
            "config_error" => Outcome::ConfigError,
            _ => Outcome::Failed,
        }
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
    /// The first message: the job to run, with its final params.
    Run {
        path: String,
        source: String,
        params: BTreeMap<String, String>,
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
    /// The steps have finished and `always` is about to run.
    StepsDone,
    /// The last message: the final outcome, by name.
    Status { outcome: String },
}
