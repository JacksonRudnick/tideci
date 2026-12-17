//! One run from start to finish (design §7.4). The steps run in a job process (see `supervisor`);
//! this module does everything before and after them, on the run's own blocking thread.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use tokio::runtime::Handle;

use crate::db::jobs::{self, JobRow};
use crate::db::runs;
use crate::db::settings;
use crate::git::{self, Fetched};
use crate::loader::{self, JobFile};
use crate::log::RunLog;
use crate::logs;
use crate::notify::{self, Notifier};
use crate::params::merge_params;
use crate::protocol::{CommandEnv, GitInfo, JobStart, Outcome, RunContext, StepEvent};
use crate::ssh;
use crate::stop::Cancel;
use crate::supervisor::{self, RunConfig};

/// A run the dispatcher has claimed: its ID, its job, and its number within the job.
pub struct Claimed {
    pub run_id: i64,
    pub job_id: i64,
    pub number: i64,
    /// What the run asked for: a one-off commit and params.
    pub request: runs::Request,
}

/// What a run needs from the daemon: the database, the runtime to block on, and the data folder.
#[derive(Clone)]
pub struct Context {
    pub pool: SqlitePool,
    pub handle: Handle,
    pub data_dir: PathBuf,
    pub logs: logs::Registry,
}

/// Runs a claimed run to its final status and records it. Anything that stops the run before its
/// steps is written to the log and to the run row.
pub fn execute(ctx: &Context, run: &Claimed, cancel: Arc<Cancel>) {
    let job_dir = ctx.data_dir.join("jobs").join(run.job_id.to_string());
    let broadcast = ctx.logs.start(run.run_id);
    let log_limit = match ctx
        .handle
        .block_on(settings::get_i64(&ctx.pool, "max_log_mb", 50))
    {
        Ok(mb) if (1..=1024).contains(&mb) => Ok(mb as usize * 1024 * 1024),
        Ok(_) => Err("max_log_mb must be between 1 and 1024".into()),
        Err(e) => Err(format!("cannot read max_log_mb: {e}")),
    };
    let mut log: Option<RunLog> = None;
    let (outcome, error) = match log_limit {
        Ok(limit) => match open_log(&job_dir, run.number) {
            Ok(file) => {
                let mut run_log =
                    RunLog::with_limit(Box::new(file), &[], limit).with_broadcast(broadcast);
                let result = run_job(ctx, &job_dir, run, cancel, &mut run_log);
                log = Some(run_log);
                result
            }
            Err(e) => (
                Outcome::Failed,
                Some(format!("cannot create the run log: {e}")),
            ),
        },
        Err(e) => (Outcome::Failed, Some(e)),
    };
    let finished = ctx.handle.block_on(runs::finish(
        &ctx.pool,
        run.run_id,
        &outcome.to_string(),
        error.as_deref(),
    ));
    if let Err(e) = finished {
        eprintln!("cannot record run {}: {e}", run.run_id);
    }
    notify_failure(ctx, run, outcome, error.as_deref(), &job_dir, log.as_mut());
    if let Some(run_log) = log.as_mut() {
        run_log.status(&outcome);
    }
    drop(log);
    ctx.logs.end(run.run_id);
}

/// Sends the first-failure-of-a-streak alert, when ntfy is configured and the job allows it.
fn notify_failure(
    ctx: &Context,
    run: &Claimed,
    outcome: Outcome,
    error: Option<&str>,
    job_dir: &Path,
    mut log: Option<&mut RunLog>,
) {
    let status = outcome.to_string();
    if !notify::is_failure_status(&status) {
        return;
    }
    let ntfy = match ctx.handle.block_on(notify::ntfy_from_settings(&ctx.pool)) {
        Ok(Some(ntfy)) => ntfy,
        Ok(None) => return,
        Err(e) => {
            warn_notify(&mut log, &format!("cannot read notification settings: {e}"));
            return;
        }
    };
    let job = match ctx.handle.block_on(jobs::job(&ctx.pool, run.job_id)) {
        Ok(Some(job)) => job,
        Ok(None) => return,
        Err(e) => {
            warn_notify(
                &mut log,
                &format!("cannot read the job for notification: {e}"),
            );
            return;
        }
    };
    if !job.notify_on_failure {
        return;
    }
    let folders = match ctx.handle.block_on(jobs::folders(&ctx.pool)) {
        Ok(folders) => folders,
        Err(e) => {
            warn_notify(
                &mut log,
                &format!("cannot read folders for notification: {e}"),
            );
            return;
        }
    };
    let path = match job.folder_id {
        Some(folder) => format!("{} / {}", jobs::folder_path(&folders, folder), job.name),
        None => job.name.clone(),
    };
    let previous = match ctx
        .handle
        .block_on(runs::previous_outcome(&ctx.pool, job.id, run.run_id))
    {
        Ok(previous) => previous,
        Err(e) => {
            warn_notify(&mut log, &format!("cannot check the failure streak: {e}"));
            return;
        }
    };
    if previous.as_deref().is_some_and(notify::is_failure_status) {
        return;
    }
    let base_url = match ctx.handle.block_on(notify::base_url(&ctx.pool)) {
        Ok(url) => url,
        Err(e) => {
            warn_notify(&mut log, &format!("cannot read the base URL: {e}"));
            return;
        }
    };
    let detail = ctx
        .handle
        .block_on(runs::detail(&ctx.pool, run.run_id))
        .ok()
        .flatten();
    let failed_step = detail
        .as_ref()
        .and_then(|detail| detail.failed_step.clone());
    let error = error
        .map(str::to_owned)
        .or_else(|| detail.and_then(|detail| detail.error));
    let log_path = job_dir.join("runs").join(format!("{}.log", run.number));
    let tail = log_tail(&log_path);
    let message = notify::failure_message(notify::Failure {
        path: &path,
        run_number: run.number,
        run_id: run.run_id,
        status: &status,
        failed_step: failed_step.as_deref(),
        error: error.as_deref(),
        log_tail: &tail,
        base_url: &base_url,
    });
    let message = match log.as_deref() {
        Some(run_log) => notify::mask_message(message, |text| run_log.mask(text)),
        None => message,
    };
    if let Err(e) = ntfy.send(&message) {
        warn_notify(&mut log, &format!("notification failed: {e}"));
    }
}

fn warn_notify(log: &mut Option<&mut RunLog>, text: &str) {
    match log.as_deref_mut() {
        Some(log) => {
            let masked = log.mask(text);
            log.print_past_cap(&masked);
        }
        None => eprintln!("{text}"),
    }
}

const LOG_TAIL_BYTES: u64 = 128 * 1024;

fn log_tail(path: &Path) -> Vec<String> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return Vec::new();
    };
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0 {
        let Some(first_newline) = text.find('\n') else {
            return Vec::new();
        };
        text.drain(..=first_newline);
    }
    let mut lines: Vec<String> = logs::parse_lines(&text)
        .into_iter()
        .map(|line| strip_log_prefix(&line.text))
        .collect();
    let start = lines.len().saturating_sub(10);
    lines.split_off(start)
}

fn strip_log_prefix(text: &str) -> String {
    text.split_once(' ')
        .map_or_else(|| text.to_string(), |(_, rest)| rest.to_string())
}

fn open_log(job_dir: &Path, number: i64) -> std::io::Result<File> {
    let runs = job_dir.join("runs");
    fs::create_dir_all(&runs)?;
    File::create(runs.join(format!("{number}.log")))
}

fn run_job(
    ctx: &Context,
    job_dir: &Path,
    run: &Claimed,
    cancel: Arc<Cancel>,
    log: &mut RunLog,
) -> (Outcome, Option<String>) {
    let Context {
        pool,
        handle,
        data_dir,
        ..
    } = ctx;
    let ssh = ssh::git_ssh_command(data_dir);
    let (path, job) = match handle.block_on(jobs::ui_paths(pool)) {
        Ok(paths) => match paths.into_iter().find(|(_, job)| job.id == run.job_id) {
            Some(found) => found,
            None => return (Outcome::Failed, Some("the job no longer exists".into())),
        },
        Err(e) => return (Outcome::Failed, Some(e.to_string())),
    };

    // Secret values are masked from the first line on, so a fetch error that echoes one is hidden.
    let overrides = match handle.block_on(jobs::overrides(pool, job.id)) {
        Ok(overrides) => overrides,
        Err(e) => return abort(log, Outcome::Failed, e.to_string()),
    };
    let job_env = match handle.block_on(jobs::env(pool, job.id)) {
        Ok(env) => env,
        Err(e) => return abort(log, Outcome::Failed, e.to_string()),
    };
    for secret in overrides
        .iter()
        .filter(|o| o.is_secret)
        .map(|o| &o.value)
        .chain(job_env.iter().filter(|e| e.is_secret).map(|e| &e.value))
    {
        log.hide(secret);
    }

    // A one-off run's commit wins over the pin, and either wins over the branch tip.
    let wanted = run
        .request
        .version
        .clone()
        .or_else(|| job.pinned_commit.clone());
    let source = git::Source {
        repo: &job.repo_url,
        branch: &job.branch,
        file_path: &job.file_path,
        commit: wanted.as_deref(),
    };
    let (fetched, version) = match git::fetch(
        job_dir,
        source,
        &ssh,
        Instant::now() + timeout(&job),
        &cancel,
    ) {
        Ok(fetched) => match handle.block_on(jobs::record_version(
            pool,
            job.id,
            &fetched.commit,
            &fetched.hash,
            &fetched.content,
            // Only a fetch of the newest commit moves the fallback copy. A pinned or one-off
            // run's commit is not the newest.
            run.request.version.is_none() && job.pinned_commit.is_none(),
        )) {
            Ok(version) => (fetched, version),
            Err(e) => return abort(log, Outcome::Failed, e.to_string()),
        },
        Err(_) if cancel.forced() || cancel.shutdown_expired() => return daemon_stopped(),
        Err(e) => {
            // Fall back to the saved copy. The warning goes at the top of the log and on the run.
            let saved = match handle.block_on(jobs::saved_version(pool, job.id, wanted.as_deref()))
            {
                Ok(saved) => saved,
                Err(db) => return abort(log, Outcome::Failed, db.to_string()),
            };
            let Some(saved) = saved else {
                let target = wanted.map_or_else(
                    || "saved copy of the job file".to_string(),
                    |commit| format!("saved copy of commit {commit}"),
                );
                return abort(
                    log,
                    Outcome::Failed,
                    format!("the fetch failed and there is no {target}: {e}"),
                );
            };
            let warning = log.mask(&format!(
                "fetch failed, using the saved copy at {}: {e}",
                saved.commit_sha
            ));
            log.print_past_cap(&warning);
            let _ = handle.block_on(runs::set_fetch_warning(pool, run.run_id, &warning));
            let fetched = Fetched {
                commit: saved.commit_sha,
                content: saved.content,
                hash: saved.content_hash,
            };
            (fetched, saved.id)
        }
    };
    let _ = handle.block_on(runs::set_version(pool, run.run_id, version));
    // The cache the UI and the workspace browser read; the version above is the source of truth.
    if let Err(e) = fs::write(job_dir.join("job.lua"), &fetched.content) {
        return abort(log, Outcome::Failed, format!("cannot write job.lua: {e}"));
    }

    let file = JobFile {
        path: job.file_path.clone(),
        source: fetched.content.clone(),
    };
    let loaded = match loader::load(&file) {
        Ok(loaded) => loaded,
        Err(errors) => {
            let text = log.mask(&errors.join("\n"));
            let _ = handle.block_on(jobs::set_config_error(pool, job.id, Some(&text)));
            return abort(log, Outcome::ConfigError, text);
        }
    };
    let _ = handle.block_on(jobs::set_config_error(pool, job.id, None));
    let defaults: Vec<(String, Option<String>)> = loaded
        .params
        .iter()
        .map(|(name, default)| (name.clone(), default.clone()))
        .collect();
    let _ = handle.block_on(jobs::save_params(pool, job.id, &defaults));

    // Param layers, lowest first (§4.2): file default, saved override, this run's value. An
    // override for a param the file no longer defines is orphaned and ignored.
    let mut layers: Vec<(String, String)> = overrides
        .iter()
        .filter(|o| loaded.params.contains_key(&o.name))
        .map(|o| (o.name.clone(), o.value.clone()))
        .collect();
    layers.extend(run.request.params.clone());
    let params = match merge_params(&loaded, &layers) {
        Ok(params) => params,
        Err(errors) => return abort(log, Outcome::Failed, errors.join("; ")),
    };

    // A param whose secret override is in effect is stored as `***`, and so is never shown.
    let saved: Vec<(String, String)> = params
        .iter()
        .map(|(name, value)| {
            let secret = overrides.iter().any(|o| o.is_secret && &o.name == name)
                && !run.request.params.contains_key(name);
            (
                name.clone(),
                if secret { "***".into() } else { value.clone() },
            )
        })
        .collect();
    let _ = handle.block_on(runs::save_params(pool, run.run_id, &saved));

    let workspace = job_dir.join("workspace");
    if let Err(e) = fs::create_dir_all(&workspace) {
        return abort(
            log,
            Outcome::Failed,
            format!("cannot create the workspace: {e}"),
        );
    }
    let start = JobStart {
        file,
        params,
        env: CommandEnv {
            home: job_dir.display().to_string(),
            workdir: workspace.display().to_string(),
            vars: std::iter::once(("GIT_SSH_COMMAND".to_string(), ssh.clone()))
                .chain(job_env.into_iter().map(|e| (e.key, e.value)))
                .collect(),
        },
        ctx: context(&job, path, run, fetched.commit),
    };
    let notifier = match handle.block_on(notify::ntfy_from_settings(pool)) {
        Ok(notifier) => notifier,
        Err(e) => {
            log.line(&format!("cannot read notification settings: {e}"));
            None
        }
    };
    let config = RunConfig {
        start,
        timeout: timeout(&job),
        cancel: Arc::clone(&cancel),
        on_step: record_steps(pool.clone(), handle.clone(), run.run_id),
        on_notify: Box::new(move |message| {
            let Some(ntfy) = &notifier else {
                return Ok(());
            };
            ntfy.send(&notify::Message {
                title: "tideci".into(),
                message: message.to_owned(),
                priority: notify::DEFAULT_PRIORITY,
                link: None,
            })
        }),
    };
    let (outcome, run_error) = supervisor::run(config, log);
    let (outcome, shutdown_error) = outcome_after_shutdown(outcome, &cancel);
    let error = shutdown_error.or_else(|| run_error.map(|e| log.mask(&e)));
    (outcome, error)
}

fn outcome_after_shutdown(outcome: Outcome, cancel: &Cancel) -> (Outcome, Option<String>) {
    if outcome == Outcome::Cancelled && (cancel.forced() || cancel.shutdown_expired()) {
        return daemon_stopped();
    }
    (outcome, None)
}

fn daemon_stopped() -> (Outcome, Option<String>) {
    (
        Outcome::Interrupted,
        Some("the daemon stopped before this run finished".into()),
    )
}

/// Fetches and validates a job file without running it, updating the saved version, params and
/// config error the job page shows.
///
/// # Errors
/// Returns a message when the fetch or the job file fails validation.
pub fn refresh(ctx: &Context, job_id: i64) -> Result<(), String> {
    let job = ctx
        .handle
        .block_on(jobs::job(&ctx.pool, job_id))
        .map_err(|e| e.to_string())?
        .ok_or("the job no longer exists")?;
    let job_dir = ctx.data_dir.join("jobs").join(job.id.to_string());
    fs::create_dir_all(&job_dir).map_err(|e| format!("cannot create the job folder: {e}"))?;
    let ssh = ssh::git_ssh_command(&ctx.data_dir);
    let source = git::Source {
        repo: &job.repo_url,
        branch: &job.branch,
        file_path: &job.file_path,
        commit: job.pinned_commit.as_deref(),
    };
    let cancel = Cancel::default();
    let fetched = match git::fetch(
        &job_dir,
        source,
        &ssh,
        Instant::now() + Duration::from_secs(60),
        &cancel,
    ) {
        Ok(fetched) => fetched,
        Err(e) => {
            let error = format!("fetch failed: {e}");
            let _ = ctx
                .handle
                .block_on(jobs::set_config_error(&ctx.pool, job.id, Some(&error)));
            return Err(error);
        }
    };
    ctx.handle
        .block_on(jobs::record_version(
            &ctx.pool,
            job.id,
            &fetched.commit,
            &fetched.hash,
            &fetched.content,
            job.pinned_commit.is_none(),
        ))
        .map_err(|e| e.to_string())?;
    fs::write(job_dir.join("job.lua"), &fetched.content)
        .map_err(|e| format!("cannot write job.lua: {e}"))?;
    let file = JobFile {
        path: job.file_path.clone(),
        source: fetched.content,
    };
    match loader::load(&file) {
        Ok(loaded) => {
            let defaults: Vec<(String, Option<String>)> = loaded
                .params
                .iter()
                .map(|(name, default)| (name.clone(), default.clone()))
                .collect();
            ctx.handle
                .block_on(jobs::save_params(&ctx.pool, job.id, &defaults))
                .map_err(|e| e.to_string())?;
            ctx.handle
                .block_on(jobs::set_config_error(&ctx.pool, job.id, None))
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        Err(errors) => {
            let text = errors.join("\n");
            let _ = ctx
                .handle
                .block_on(jobs::set_config_error(&ctx.pool, job.id, Some(&text)));
            Err(text)
        }
    }
}

/// Logs the error and returns it with the outcome.
fn abort(log: &mut RunLog, outcome: Outcome, error: String) -> (Outcome, Option<String>) {
    let error = log.mask(&error);
    log.print_past_cap(&error);
    (outcome, Some(error))
}

fn context(job: &JobRow, path: String, run: &Claimed, commit: String) -> RunContext {
    RunContext {
        job_name: job.name.clone(),
        job_path: path,
        schedule: job.schedule.clone(),
        git: Some(GitInfo {
            repo: job.repo_url.clone(),
            branch: job.branch.clone(),
            commit,
        }),
        run_id: run.run_id.to_string(),
        run_number: run.number,
    }
}

fn timeout(job: &JobRow) -> Duration {
    Duration::from_secs(u64::try_from(job.timeout_secs).unwrap_or(0))
}

/// Writes each step's start, end and status to the run as the job reports them.
fn record_steps(pool: SqlitePool, handle: Handle, run_id: i64) -> Box<dyn FnMut(StepEvent) + Send> {
    let mut idx: i64 = 0;
    Box::new(move |event| match event {
        StepEvent::Started(name) => {
            let _ = handle.block_on(runs::start_step(&pool, run_id, idx, &name));
            idx += 1;
        }
        StepEvent::Ended { name, outcome } => {
            let _ = handle.block_on(runs::end_step(&pool, run_id, idx - 1, &outcome.to_string()));
            if outcome != Outcome::Passed {
                let _ = handle.block_on(runs::set_failed_step(&pool, run_id, &name));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_runs_keep_their_real_status_after_the_shutdown_deadline() {
        for outcome in [Outcome::Passed, Outcome::Failed] {
            let cancel = Cancel::default();
            cancel.request();
            cancel.request();
            assert_eq!(outcome_after_shutdown(outcome, &cancel), (outcome, None));
        }
        let cancel = Cancel::default();
        cancel.set_shutdown_deadline(Instant::now() - Duration::from_secs(1));
        cancel.request();
        assert_eq!(
            outcome_after_shutdown(Outcome::Cancelled, &cancel),
            daemon_stopped()
        );
    }
}
