use std::path::PathBuf;
use std::process::exit;

use clap::{Parser, Subcommand};

use crate::loader::{self, JobFile};
use crate::params::merge_params;
use crate::protocol::Outcome;
use crate::runner;
use crate::supervisor;

/// Exit code for a job file that cannot be loaded or started. It matches `Outcome::ConfigError`.
const CONFIG_ERROR: i32 = 2;

/// Exit codes for `tide run`, one per final status.
fn exit_code(outcome: Outcome) -> i32 {
    match outcome {
        Outcome::Passed => 0,
        Outcome::Failed => 1,
        Outcome::ConfigError => CONFIG_ERROR,
        Outcome::TimedOut => 3,
        Outcome::Cancelled => 4,
    }
}

#[derive(Parser)]
#[command(name = "tide", version, about = "A simple CLI for TideCI")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a job file
    Run {
        /// Path to the job file
        file: PathBuf,
        /// Validate the file and print the parsed job without running it
        #[arg(long)]
        check: bool,
        /// Override a param for this run, as name=value (repeatable)
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Stop the run after this many seconds, ending it as timed_out
        #[arg(long, value_name = "SECS", default_value_t = 1800)]
        timeout: u32,
        /// Like --param, but the value is masked in the log. It is still visible to other users
        /// in `ps` and kept in shell history, so prefer --param for anything you cannot expose
        #[arg(long = "secret-param", value_name = "NAME=VALUE")]
        secret_params: Vec<String>,
    },
    /// Start the server
    Serve,
    /// Runs a job from stdin for `tide run`. Not for direct use.
    #[command(hide = true)]
    ExecJob,
}

pub fn run() {
    let args = Args::parse();

    match args.command {
        Command::Run {
            file,
            check,
            params,
            secret_params,
            timeout,
        } => {
            supervisor::install_cancel_handler();
            let path = file.display().to_string();
            let source = std::fs::read_to_string(&file)
                .unwrap_or_else(|e| fail(CONFIG_ERROR, format!("{path}: {e}")));
            let file = JobFile { path, source };
            let path = &file.path;
            let job =
                loader::load(&file).unwrap_or_else(|errors| fail(CONFIG_ERROR, errors.join("\n")));
            if check {
                print!("{job}");
                return;
            }
            let secrets = parse_overrides("--secret-param", &secret_params);
            let overrides = [parse_overrides("--param", &params), secrets.clone()].concat();
            let values = merge_params(&job, &overrides).unwrap_or_else(|errors| {
                fail(
                    CONFIG_ERROR,
                    errors
                        .iter()
                        .map(|e| format!("{path}: {e}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            });
            let secret_values: Vec<String> = secrets.into_iter().map(|(_, value)| value).collect();
            let timeout = std::time::Duration::from_secs(u64::from(timeout));
            match exit_code(supervisor::run(&file, &values, &secret_values, timeout)) {
                0 => {}
                code => exit(code),
            }
        }
        Command::Serve => println!("Serve"),
        Command::ExecJob => runner::exec_job(),
    }
}

/// Splits each `name=value` argument, exiting as a config error on one without `=`. The message
/// names only the flag, so a secret typed without `=` is never printed.
fn parse_overrides(flag: &str, args: &[String]) -> Vec<(String, String)> {
    args.iter()
        .map(|arg| {
            arg.split_once('=')
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .unwrap_or_else(|| fail(CONFIG_ERROR, format!("{flag} must look like name=value")))
        })
        .collect()
}

fn fail(code: i32, err: impl std::fmt::Display) -> ! {
    eprintln!("{err}");
    exit(code)
}
