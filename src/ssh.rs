//! SSH for git and job commands (design §5.1): tideci's own key, and GitHub's published host keys.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use sqlx::SqlitePool;

use crate::db;

/// GitHub's published host keys (`gh api meta`, `ssh_keys`). They are built in, so the first
/// connection can be checked without trusting the network.
const GITHUB_HOST_KEYS: [&str; 3] = [
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
    "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEmKSENjQEezOmxkZMy7opKgwFB9nkt5YRrYMjNuG5N87uRgg6CLrbo5wAdT/y6v0mKV0U2w0WZ2YB/++Tpockg=",
    "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQCj7ndNxQowgcQnjshcLrqPEiiphnt+VTTvDP6mHBL9j1aNUkY4Ue1gvwnGLVlOhGeYrnZaMgRK6+PKCUXaDbC7qtbW8gIkhL7aGCsOr/C56SJMy/BCZfxd1nWzAOxSDPgVsmerOBYfNqltV9/hWCqBywINIR+5dIg6JTJ72pcEpEjcYgXkE2YEFXV1JHnsKgbLWNlhScqb2UmyRkQyytRLtL+38TGxkxCflmO+5Z8CSSNY7GidjMIZ7Q4zMjA2n1nGrlTDkzwDCsw+wqFPGQA179cnfGWOWRVruj16z6XyvxvjJwbz0wQZ75XK5tKSb7FNyeIEs4TT4jk+S4dhPeAUC5y+bDYirYgM4GC7uEnztnZyaVWQ7B381AK4Qdrwt51ZqExKbQpTUNn+EjqoTwvqNj4kqx5QUCI0ThS/YkOxJCXmPUWZbhjpCg56i+2aB6CmK2JGhn57K5mj0MNdBXA4/WnwH6XoPWJzK5Nyu2zB3nAZp+S5hpQs+p1vN1/wsjk=",
];

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ssh").join("id_ed25519")
}

fn known_hosts_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ssh").join("known_hosts")
}

/// Generates tideci's key the first time, and writes the built-in `known_hosts` file.
pub fn prepare(data_dir: &Path) -> io::Result<()> {
    let key = key_path(data_dir);
    if !key.exists() {
        // ssh-keygen writes the private key with mode 0600.
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "tideci", "-f"])
            .arg(&key)
            .status()?;
        if !status.success() {
            return Err(io::Error::other("ssh-keygen failed"));
        }
    }
    let known: String = GITHUB_HOST_KEYS
        .iter()
        .map(|line| format!("github.com {line}\n"))
        .collect();
    fs::write(known_hosts_path(data_dir), known)
}

/// Replaces the built-in host keys in the database, so they match `known_hosts`.
pub async fn store_builtin_hosts(pool: &SqlitePool) -> db::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!("DELETE FROM known_hosts WHERE builtin = 1")
        .execute(&mut *tx)
        .await?;
    for key in GITHUB_HOST_KEYS {
        sqlx::query!(
            "INSERT INTO known_hosts (host, key_line, builtin) VALUES ('github.com', ?, 1)",
            key
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The `GIT_SSH_COMMAND` for git and job commands: tideci's key and `known_hosts`, strict host
/// checking, and no SSH agent or `~/.ssh/config`.
pub fn git_ssh_command(data_dir: &Path) -> String {
    format!(
        "ssh -i {} -F /dev/null -o IdentityAgent=none -o IdentitiesOnly=yes \
         -o StrictHostKeyChecking=yes -o UserKnownHostsFile={}",
        quote(&key_path(data_dir).display().to_string()),
        quote(&known_hosts_path(data_dir).display().to_string()),
    )
}

/// Makes a path safe to put in a shell command, since git runs `GIT_SSH_COMMAND` through one.
fn quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', r"'\''"))
}

/// The public key to add to GitHub, generating the key pair first if needed.
pub fn public_key(data_dir: &Path) -> io::Result<String> {
    prepare(data_dir)?;
    let public = fs::read_to_string(key_path(data_dir).with_extension("pub"))?;
    Ok(public.trim().to_string())
}
