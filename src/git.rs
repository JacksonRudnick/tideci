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

/// Clones the branch's tip into the job's `.gitcache` and reads the job file from it.
// shortcut: a shallow clone of the whole branch on every run, which downloads the whole repo;
// upgrade to a sparse partial clone that only fetches the job file (§5.2, next ticket).
pub fn fetch(job_dir: &Path, repo: &str, branch: &str, file_path: &str) -> Result<Fetched, String> {
    let cache = job_dir.join(".gitcache");
    let _ = fs::remove_dir_all(&cache);
    let cache = cache.display().to_string();
    git(&[
        "clone", "--quiet", "--depth", "1", "--branch", branch, repo, &cache,
    ])?;
    let commit = git(&["-C", &cache, "rev-parse", "HEAD"])?
        .trim()
        .to_string();
    let content = fs::read_to_string(Path::new(&cache).join(file_path))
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

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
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
