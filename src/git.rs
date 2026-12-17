//! Getting a job file from its git repo (design §5.2).

use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::process::kill_group;
use crate::stop::Cancel;

/// Where a job file comes from: its repo, the branch to clone, its path in the repo, and the commit
/// to read, or the branch tip when there is none.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub repo: &'a str,
    pub branch: &'a str,
    pub file_path: &'a str,
    pub commit: Option<&'a str>,
}

/// The job file as it is at a commit.
pub struct Fetched {
    pub commit: String,
    pub content: String,
    pub hash: String,
}

/// Fetches the job file from `source`. The clone is partial and sparse, so only the job file's blob
/// is downloaded (§5.2). It is made fresh on every fetch, which is simpler than keeping it up to
/// date. The git commands are killed at `deadline`, the run's own deadline, or when `cancel` is
/// forced.
// shortcut: re-clones the repo's history on every fetch, which can be slow on a big repo; upgrade
// to keeping `.gitcache` and fetching into it when a repo's history gets large.
pub fn fetch(
    job_dir: &Path,
    source: Source,
    ssh: &str,
    deadline: Instant,
    cancel: &Cancel,
) -> Result<Fetched, String> {
    let Source {
        repo,
        branch,
        file_path,
        commit,
    } = source;
    let git = |args: &[&str]| run_git(job_dir, ssh, deadline, cancel, args);
    let cache = job_dir.join(".gitcache");
    let _ = fs::remove_dir_all(&cache);
    let cache = cache.display().to_string();
    git(&[
        "clone",
        "--quiet",
        "--filter=blob:none",
        "--sparse",
        "--no-checkout",
        "--branch",
        branch,
        repo,
        &cache,
    ])
    .map_err(auth_hint)?;
    git(&[
        "-C",
        &cache,
        "sparse-checkout",
        "set",
        "--no-cone",
        file_path,
    ])?;
    let rev = format!("{}^{{commit}}", commit.unwrap_or("HEAD"));
    let commit = git(&["-C", &cache, "rev-parse", "--verify", &rev])?
        .trim()
        .to_string();
    let content = git(&["-C", &cache, "show", &format!("{commit}:{file_path}")])
        .map_err(|e| format!("cannot read `{file_path}` at {commit}: {e}"))?;
    let hash: String = Sha256::digest(content.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(Fetched {
        commit,
        content,
        hash,
    })
}

/// Points an SSH authentication failure at the likely fix, since GitHub's raw error is unclear.
fn auth_hint(error: String) -> String {
    if error.contains("Permission denied (publickey)") {
        format!(
            "{error}\nAdd tideci's SSH public key to GitHub (run `tide public-key`), \
             or use the repository's HTTPS URL if it is public."
        )
    } else {
        error
    }
}

/// Runs git with a scrubbed environment: none of the daemon's env, and no user or system git
/// config. Its own process group lets a stop kill the whole command, ssh included, on every path.
fn run_git(
    job_dir: &Path,
    ssh: &str,
    deadline: Instant,
    cancel: &Cancel,
    args: &[&str],
) -> Result<String, String> {
    let mut child = Command::new("git")
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", job_dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", ssh)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let group = i32::try_from(child.id()).unwrap_or(0);
    let stdout = read_in_background(child.stdout.take());
    let stderr = read_in_background(child.stderr.take());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancel.forced() || Instant::now() >= deadline => {
                kill_group(group);
                let _ = child.wait();
                let why = if cancel.forced() {
                    "the daemon stopped"
                } else {
                    "the run's timeout passed"
                };
                return finish_killed(
                    stdout,
                    stderr,
                    format!("git {} was stopped: {why}", args[0]),
                );
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                kill_group(group);
                let _ = child.wait();
                return finish_killed(stdout, stderr, format!("cannot wait for git: {e}"));
            }
        }
    };
    // Anything git left behind in its group, such as an ssh child, holds the pipes open. Kill it
    // so the readers finish.
    kill_group(group);
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if status.success() {
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    } else {
        Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&stderr).trim()
        ))
    }
}

/// Waits for the readers of a killed command, then returns the error.
fn finish_killed(
    stdout: thread::JoinHandle<Vec<u8>>,
    stderr: thread::JoinHandle<Vec<u8>>,
    error: String,
) -> Result<String, String> {
    let _ = stdout.join();
    let _ = stderr.join();
    Err(error)
}

/// Reads a pipe on its own thread, so git can write more than a pipe holds while it runs.
fn read_in_background<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_stalled_fetch_is_killed_when_the_cancel_is_forced() {
        let job_dir = std::env::temp_dir().join(format!("tideci-stalled-{}", std::process::id()));
        fs::create_dir_all(&job_dir).unwrap();
        // The ssh command never returns, so the clone stalls until it is killed. The `#` makes
        // the arguments git adds a comment.
        let cancel = Arc::new(Cancel::default());
        let (done, result) = mpsc::channel();
        let cleanup = job_dir.clone();
        let worker = Arc::clone(&cancel);
        thread::spawn(move || {
            let source = Source {
                repo: "example.test:repo.git",
                branch: "main",
                file_path: "tide.lua",
                commit: None,
            };
            let fetched = fetch(
                &job_dir,
                source,
                "sleep 600 #",
                Instant::now() + Duration::from_secs(600),
                &worker,
            );
            let _ = done.send(fetched.err());
        });

        thread::sleep(Duration::from_millis(500));
        cancel.request();
        cancel.request();
        let error = result.recv_timeout(Duration::from_secs(20));
        let error = error
            .expect("the fetch was not stopped")
            .expect("the fetch succeeded");
        assert!(error.contains("the daemon stopped"), "{error:?}");
        let _ = fs::remove_dir_all(cleanup);
    }
}

#[cfg(test)]
mod hint_tests {
    use super::auth_hint;

    #[test]
    fn ssh_permission_errors_mention_the_public_key_and_https() {
        let message = auth_hint(
            "git clone failed: git@github.com: Permission denied (publickey).".to_string(),
        );
        assert!(message.contains("tide public-key"));
        assert!(message.contains("HTTPS"));
        assert_eq!(auth_hint("other".into()), "other");
    }
}
