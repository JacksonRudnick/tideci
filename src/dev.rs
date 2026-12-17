//! `tide dev`: operator commands that read and write the database directly, so they work whether
//! or not `tide serve` is running.

use std::error::Error;
use std::fs;

use chrono::{DateTime, Utc};
use clap::Subcommand;
use tokio::runtime::Runtime;

use crate::config;
use crate::db::jobs::{self, FolderRow, JobRow, NewJob};
use crate::db::runs::{self, RunRow};
use crate::db::settings;
use crate::db::{self};
use crate::log::utc_timestamp;
use crate::scheduler;

#[derive(Subcommand)]
pub enum DevCommand {
    /// Create a job at a UI path like `sites/blog/game`, making any missing folders
    CreateJob {
        /// Where the job goes, ending with its name
        path: String,
        /// Git repo the job file lives in
        #[arg(long)]
        repo: String,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Path of the job file inside the repo
        #[arg(long, default_value = "tide.lua")]
        file: String,
        /// Job timeout in seconds
        #[arg(long, default_value_t = 1800)]
        timeout: i64,
        /// Run this commit only, instead of the newest on the branch
        #[arg(long, value_name = "COMMIT")]
        pin: Option<String>,
        /// Most scheduled runs that may queue for this job
        #[arg(long, value_name = "N")]
        queue_cap: Option<i64>,
        /// An env var for every command of the job, as KEY=VALUE (repeatable)
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// Like --env, but masked in the log. It is visible to other users in `ps`, so prefer
        /// --env for anything you cannot expose
        #[arg(long = "secret-env", value_name = "KEY=VALUE")]
        secret_env: Vec<String>,
        /// A saved value for a param, as NAME=VALUE (repeatable)
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Like --param, but masked in the log and shown as *** on runs (same `ps` caveat as
        /// --secret-env)
        #[arg(long = "secret-param", value_name = "NAME=VALUE")]
        secret_params: Vec<String>,
    },
    /// List folders and jobs as a tree
    ListJobs,
    /// Cancel a queued or running run by its global ID
    Cancel { run_id: i64 },
    /// Set a database setting, such as max_concurrent
    Set { key: String, value: String },
    /// Queue a manual run of a job, by its UI path
    Run {
        path: String,
        /// Queue it as a scheduled trigger, which the queue cap applies to
        #[arg(long)]
        scheduled: bool,
        /// Run this commit once, instead of the job's pinned or newest version
        #[arg(long, value_name = "COMMIT")]
        version: Option<String>,
        /// A value for a param in this run only, as NAME=VALUE (repeatable)
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
    },
    /// List the saved versions of a job's file, the copies a failed fetch falls back on
    ListVersions { path: String },
    /// List a job's runs, oldest first
    ListRuns { path: String },
    /// Show one run of a job by its number, with its steps
    ShowRun { path: String, number: i64 },
    /// Set a job's cron schedule as if saved at --at, for tests and setup
    SetSchedule {
        path: String,
        /// A 5-field cron expression, or `-` to clear the schedule
        schedule: String,
        /// Also set whether missed runs catch up on startup
        #[arg(long)]
        catch_up: Option<bool>,
        /// Pretend the schedule is saved at this RFC 3339 time
        #[arg(long)]
        at: Option<String>,
    },
    /// Run one scheduler pass, optionally pretending it is startup or another time
    SchedulerTick {
        /// Pretend the current time is this RFC 3339 time
        #[arg(long)]
        at: Option<String>,
        /// Treat every past due time as missed, as on daemon startup
        #[arg(long)]
        startup: bool,
    },
}

pub fn run(command: DevCommand) -> Result<(), Box<dyn Error>> {
    Runtime::new()?.block_on(async {
        let data_dir = config::data_dir();
        config::create_layout(&data_dir)?;
        let pool = db::open(&data_dir).await?;
        match command {
            DevCommand::CreateJob {
                path,
                repo,
                branch,
                file,
                timeout,
                pin,
                queue_cap,
                env,
                secret_env,
                params,
                secret_params,
            } => {
                let job = NewJob {
                    repo_url: repo,
                    branch,
                    file_path: file,
                    timeout_secs: timeout,
                    pinned_commit: pin,
                    queue_cap,
                };
                let id = jobs::create_job(&pool, &path, &job).await?;
                for (key, value) in pairs(&env)? {
                    let env = jobs::EnvRow {
                        key,
                        value,
                        is_secret: false,
                    };
                    jobs::add_env(&pool, id, &env).await?;
                }
                for (key, value) in pairs(&secret_env)? {
                    let env = jobs::EnvRow {
                        key,
                        value,
                        is_secret: true,
                    };
                    jobs::add_env(&pool, id, &env).await?;
                }
                for (name, value) in pairs(&params)? {
                    let o = jobs::OverrideRow {
                        name,
                        value,
                        is_secret: false,
                    };
                    jobs::add_override(&pool, id, &o).await?;
                }
                for (name, value) in pairs(&secret_params)? {
                    let o = jobs::OverrideRow {
                        name,
                        value,
                        is_secret: true,
                    };
                    jobs::add_override(&pool, id, &o).await?;
                }
                fs::create_dir_all(data_dir.join("jobs").join(id.to_string()))?;
                println!("created job {path}");
            }
            DevCommand::ListJobs => {
                let folders = jobs::folders(&pool).await?;
                let jobs = jobs::jobs(&pool).await?;
                print!("{}", tree(&folders, &jobs));
            }
            DevCommand::Cancel { run_id } => match runs::status(&pool, run_id).await? {
                None => return Err(format!("no run with ID {run_id}").into()),
                Some(status) if status == "queued" || status == "running" => {
                    runs::request_cancel(&pool, run_id).await?;
                    println!("cancel requested for run {run_id}");
                }
                Some(status) => {
                    return Err(format!(
                        "run {run_id} already finished ({status}), nothing to cancel"
                    )
                    .into());
                }
            },
            DevCommand::Set { key, value } => match key.as_str() {
                "max_concurrent" => {
                    let limit: i64 = value
                        .parse()
                        .ok()
                        .filter(|limit| *limit >= 1)
                        .ok_or("max_concurrent must be a whole number of at least 1")?;
                    settings::set(&pool, &key, &limit.to_string()).await?;
                    println!("set {key} to {limit}");
                }
                _ => return Err(format!("unknown setting `{key}`").into()),
            },
            DevCommand::Run {
                path,
                scheduled,
                version,
                params,
            } => {
                let job = job_at(&pool, &path).await?;
                if scheduled {
                    let cap = config::queue_cap(&data_dir, job.queue_cap)?;
                    let (number, queued) =
                        runs::enqueue_scheduled(&pool, job.id, cap, None).await?;
                    match queued {
                        true => println!("queued scheduled run #{number} of {path}"),
                        false => println!("skipped scheduled run #{number} of {path}: queue full"),
                    }
                } else {
                    let request = runs::Request {
                        version,
                        params: pairs(&params)?.into_iter().collect(),
                    };
                    let (run_id, number) = runs::enqueue(&pool, job.id, &request).await?;
                    println!("queued run #{number} of {path} (run {run_id})");
                }
            }
            DevCommand::ListVersions { path } => {
                let job_id = job_at(&pool, &path).await?.id;
                for version in jobs::versions(&pool, job_id).await? {
                    println!(
                        "v{} {} {} fetched {}",
                        version.id,
                        version.commit_sha,
                        version
                            .content_hash
                            .get(..8)
                            .unwrap_or(&version.content_hash),
                        utc_timestamp(version.fetched_at as u64)
                    );
                }
            }
            DevCommand::ListRuns { path } => {
                let job_id = job_at(&pool, &path).await?.id;
                for run in runs::list(&pool, job_id).await? {
                    println!("{}", describe(&run));
                }
            }
            DevCommand::SetSchedule {
                path,
                schedule,
                catch_up,
                at,
            } => {
                let job = job_at(&pool, &path).await?;
                let schedule = (schedule != "-").then_some(schedule.as_str());
                jobs::update_schedule(&pool, job.id, schedule, catch_up, parse_at(at.as_deref())?)
                    .await?;
                match schedule {
                    Some(s) => println!("set schedule for {path}: {s}"),
                    None => println!("cleared schedule for {path}"),
                }
            }
            DevCommand::SchedulerTick { at, startup } => {
                let now = parse_at(at.as_deref())?;
                for action in scheduler::tick(&pool, &data_dir, now, startup).await? {
                    match action {
                        scheduler::TickAction::Queued { path, number } => {
                            println!("queued scheduled run #{number} of {path}");
                        }
                        scheduler::TickAction::Skipped { path, number } => {
                            println!("skipped scheduled run #{number} of {path}: queue full");
                        }
                        scheduler::TickAction::Missed { path } => {
                            println!("missed scheduled run of {path} (catch-up off)");
                        }
                    }
                }
            }
            DevCommand::ShowRun { path, number } => {
                let job_id = job_at(&pool, &path).await?.id;
                let run = runs::list(&pool, job_id)
                    .await?
                    .into_iter()
                    .find(|run| run.number == number)
                    .ok_or_else(|| format!("`{path}` has no run #{number}"))?;
                println!("{}", describe(&run));
                for param in runs::params(&pool, run.id).await? {
                    println!("  param {}={}", param.name, param.value);
                }
                for step in runs::steps(&pool, run.id).await? {
                    println!(
                        "  {}. {} {} started {} finished {}",
                        step.idx + 1,
                        step.name,
                        step.status,
                        time(step.started_at),
                        time(step.finished_at)
                    );
                }
            }
        }
        Ok(())
    })
}

fn parse_at(at: Option<&str>) -> Result<DateTime<Utc>, Box<dyn Error>> {
    Ok(match at {
        Some(value) => DateTime::parse_from_rfc3339(value)?.with_timezone(&Utc),
        None => Utc::now(),
    })
}

/// The folders and jobs as an indented tree, each level sorted by name.
fn tree(folders: &[FolderRow], jobs: &[JobRow]) -> String {
    let mut out = String::new();
    write_level(&mut out, folders, jobs, None, 0);
    out
}

enum Entry<'a> {
    Folder(&'a FolderRow),
    Job(&'a JobRow),
}

fn write_level(
    out: &mut String,
    folders: &[FolderRow],
    jobs: &[JobRow],
    parent: Option<i64>,
    depth: usize,
) {
    let mut entries: Vec<(&str, Entry)> = Vec::new();
    for folder in folders.iter().filter(|f| f.parent_id == parent) {
        entries.push((&folder.name, Entry::Folder(folder)));
    }
    for job in jobs.iter().filter(|j| j.folder_id == parent) {
        entries.push((&job.name, Entry::Job(job)));
    }
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let indent = "  ".repeat(depth);
    for (name, entry) in entries {
        match entry {
            Entry::Folder(folder) => {
                out.push_str(&format!("{indent}{name}/\n"));
                write_level(out, folders, jobs, Some(folder.id), depth + 1);
            }
            Entry::Job(job) => out.push_str(&format!(
                "{indent}{name}  ({} {} {})\n",
                job.branch, job.file_path, job.repo_url
            )),
        }
    }
}

async fn job_at(pool: &sqlx::SqlitePool, path: &str) -> db::Result<JobRow> {
    let paths = jobs::ui_paths(pool).await?;
    paths
        .into_iter()
        .find(|(job_path, _)| job_path == path)
        .map(|(_, job)| job)
        .ok_or_else(|| format!("no job at `{path}`").into())
}

/// One line per run: number, status, trigger, commit, when it was queued, and what went wrong.
fn describe(run: &RunRow) -> String {
    let commit = run
        .commit_sha
        .as_deref()
        .map_or("-", |c| c.get(..8).unwrap_or(c));
    let mut line = format!(
        "#{:<4} {:<12} {:<8} {:<8} queued {}",
        run.number,
        run.status,
        run.trigger_type,
        commit,
        utc_timestamp(run.queued_at as u64)
    );
    if let Some(started) = run.started_at {
        line.push_str(&format!(" started {}", utc_timestamp(started as u64)));
    }
    if let Some(finished) = run.finished_at {
        line.push_str(&format!(" finished {}", utc_timestamp(finished as u64)));
    }
    if let Some(step) = &run.failed_step {
        line.push_str(&format!(" failed step `{step}`"));
    }
    if let Some(warning) = &run.fetch_warning {
        line.push_str(&format!(" warning: {warning}"));
    }
    if let Some(error) = &run.error {
        line.push_str(&format!(" error: {error}"));
    }
    line
}

/// A Unix time as a UTC timestamp, or `-` when it has not happened yet.
fn time(secs: Option<i64>) -> String {
    secs.map_or("-".into(), |secs| utc_timestamp(secs as u64))
}

/// Splits each `KEY=VALUE` argument. The error names only the flag, so a secret typed without `=`
/// is never printed.
fn pairs(args: &[String]) -> db::Result<Vec<(String, String)>> {
    args.iter()
        .map(|arg| {
            arg.split_once('=')
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .ok_or_else(|| "expected KEY=VALUE".into())
        })
        .collect()
}
