use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::exit;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};

use crate::config;
use crate::dev;
use crate::loader::{self, JobFile};
use crate::log::RunLog;
use crate::params::merge_params;
use crate::protocol::{CommandEnv, JobStart, Outcome, RunContext};
use crate::recovery;
use crate::runner;
use crate::server;
use crate::ssh;
use crate::stop::Cancel;
use crate::supervisor::{self, RunConfig};

/// The run `tide run` is executing, so Ctrl+C and SIGTERM can reach it.
static ACTIVE: OnceLock<Arc<Cancel>> = OnceLock::new();

extern "C" fn on_interrupt(_signal: libc::c_int) {
    if let Some(cancel) = ACTIVE.get() {
        cancel.request();
    }
}

/// Makes Ctrl+C and SIGTERM cancel the run instead of killing `tide` at once.
fn install_cancel_handler(cancel: Arc<Cancel>) {
    let _ = ACTIVE.set(cancel);
    // SAFETY: the handler only reads a OnceLock and sets atomics, which is async-signal-safe.
    unsafe {
        let handler = on_interrupt as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
}

/// A fresh, empty `HOME` for the run's commands, readable only by this user.
fn make_home() -> io::Result<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let home = std::env::temp_dir().join(format!("tide-home-{}-{nanos}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    Ok(home)
}

/// The `ctx` of a run started from a file on the command line.
// shortcut: run_id and run_number are fixed and git is empty for `tide run`; the daemon fills
// them in from the database.
fn local_context(path: &str) -> RunContext {
    let name = std::path::Path::new(path)
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    RunContext {
        job_name: name,
        job_path: path.to_string(),
        schedule: None,
        git: None,
        run_id: "local".into(),
        run_number: 1,
    }
}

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
        Outcome::Interrupted => 5,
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
    /// Reset the password and revoke every session
    ResetPassword,
    /// Correct the base URL without signing in
    SetBaseUrl { url: String },
    /// Print tideci's SSH public key, to add to GitHub
    PublicKey,
    /// Operator commands that work on the database directly
    Dev {
        #[command(subcommand)]
        command: dev::DevCommand,
    },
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
            let cancel = Arc::new(Cancel::default());
            install_cancel_handler(Arc::clone(&cancel));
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
            let timeout = Duration::from_secs(u64::from(timeout));
            let home = make_home()
                .unwrap_or_else(|e| fail(1, format!("cannot create the run's home folder: {e}")));
            let workdir = std::env::current_dir()
                .unwrap_or_else(|e| fail(1, format!("cannot find the current folder: {e}")));
            let start = JobStart {
                file: file.clone(),
                params: values,
                env: CommandEnv {
                    home: home.display().to_string(),
                    workdir: workdir.display().to_string(),
                    vars: Vec::new(),
                },
                ctx: local_context(path),
            };
            let mut log = RunLog::new(Box::new(io::stdout()), &secret_values);
            let (outcome, _error) = supervisor::run(
                RunConfig {
                    start,
                    timeout,
                    cancel,
                    on_step: Box::new(|_| {}),
                    on_notify: Box::new(|_| Ok(())),
                },
                &mut log,
            );
            log.status(&outcome);
            let _ = fs::remove_dir_all(&home);
            match exit_code(outcome) {
                0 => {}
                code => exit(code),
            }
        }
        Command::Serve => {
            server::run().unwrap_or_else(|e| fail(1, format!("tide serve: {e}")));
        }
        Command::ResetPassword => {
            recovery::reset_password()
                .unwrap_or_else(|e| fail(1, format!("cannot reset password: {e}")));
        }
        Command::SetBaseUrl { url } => {
            recovery::set_base_url(&url)
                .unwrap_or_else(|e| fail(1, format!("cannot set base URL: {e}")));
        }
        Command::PublicKey => {
            let key = config::create_layout(&config::data_dir())
                .map_err(|e| e.to_string())
                .and_then(|()| ssh::public_key(&config::data_dir()).map_err(|e| e.to_string()))
                .unwrap_or_else(|e| fail(1, format!("cannot read the SSH key: {e}")));
            println!("{key}");
        }
        Command::Dev { command } => {
            dev::run(command).unwrap_or_else(|e| fail(1, e));
        }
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
