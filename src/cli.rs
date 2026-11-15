use std::path::PathBuf;
use std::process::exit;

use clap::{Parser, Subcommand};

use crate::loader;
use crate::runner::{self, Outcome};

/// Exit codes for `tide run`: 0 passed, 1 a step failed, 2 the job could not start.
const FAILED: i32 = 1;
const CONFIG_ERROR: i32 = 2;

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
    },
    /// Start the server
    Serve,
}

pub fn run() {
    let args = Args::parse();

    match args.command {
        Command::Run {
            file,
            check,
            params,
        } => {
            let path = file.display().to_string();
            let source = std::fs::read_to_string(&file)
                .unwrap_or_else(|e| fail(CONFIG_ERROR, format!("{path}: {e}")));
            let job = loader::load(&path, &source)
                .unwrap_or_else(|errors| fail(CONFIG_ERROR, errors.join("\n")));
            if check {
                print!("{job}");
                return;
            }
            let overrides: Vec<(String, String)> = params
                .iter()
                .map(|p| {
                    p.split_once('=')
                        .map(|(name, value)| (name.to_string(), value.to_string()))
                        .unwrap_or_else(|| {
                            fail(
                                CONFIG_ERROR,
                                format!("--param `{p}` must look like name=value"),
                            )
                        })
                })
                .collect();
            let values = runner::merge_params(&job, &overrides).unwrap_or_else(|errors| {
                fail(
                    CONFIG_ERROR,
                    errors
                        .iter()
                        .map(|e| format!("{path}: {e}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            });
            match runner::run(&path, &source, &job, &values) {
                Outcome::Passed => {}
                Outcome::Failed => exit(FAILED),
                Outcome::ConfigError => exit(CONFIG_ERROR),
            }
        }
        Command::Serve => println!("Serve"),
    }
}

fn fail(code: i32, err: impl std::fmt::Display) -> ! {
    eprintln!("{err}");
    exit(code)
}
