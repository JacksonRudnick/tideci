//! Getting a job file from its git repo (design §5.2).

use std::fs;
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

/// The job file as it is at a commit.
pub struct Fetched {
    pub commit: String,
    pub content: String,
    pub hash: String,
}

/// Fetches the job file at `commit`, or at the branch tip when there is none. The clone is partial
/// and sparse, so only the job file's blob is downloaded (§5.2). It is made fresh on every fetch,
/// which is simpler than keeping it up to date.
// shortcut: re-clones the repo's history on every fetch, which can be slow on a big repo; upgrade
// to keeping `.gitcache` and fetching into it when a repo's history gets large.
pub fn fetch(
    job_dir: &Path,
    repo: &str,
    branch: &str,
    file_path: &str,
    commit: Option<&str>,
    ssh: &str,
) -> Result<Fetched, String> {
    let cache = job_dir.join(".gitcache");
    let _ = fs::remove_dir_all(&cache);
    let cache = cache.display().to_string();
    git(
        ssh,
        &[
            "clone",
            "--quiet",
            "--filter=blob:none",
            "--sparse",
            "--no-checkout",
            "--branch",
            branch,
            repo,
            &cache,
        ],
    )?;
    git(
        ssh,
        &[
            "-C",
            &cache,
            "sparse-checkout",
            "set",
            "--no-cone",
            file_path,
        ],
    )?;
    let rev = format!("{}^{{commit}}", commit.unwrap_or("HEAD"));
    let commit = git(ssh, &["-C", &cache, "rev-parse", "--verify", &rev])?
        .trim()
        .to_string();
    let content = git(
        ssh,
        &["-C", &cache, "show", &format!("{commit}:{file_path}")],
    )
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

fn git(ssh: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", ssh)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}
