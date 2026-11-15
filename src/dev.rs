//! `tide dev`: operator commands that read and write the database directly, so they work whether
//! or not `tide serve` is running.

use std::error::Error;
use std::fs;

use clap::Subcommand;
use tokio::runtime::Runtime;

use crate::config;
use crate::db::{
    self,
    jobs::{self, FolderRow, JobRow, NewJob},
};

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
    },
    /// List folders and jobs as a tree
    ListJobs,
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
                fs::create_dir_all(data_dir.join("jobs").join(id.to_string()))?;
                println!("created job {path}");
            }
            DevCommand::ListJobs => {
                let folders = jobs::folders(&pool).await?;
                let jobs = jobs::jobs(&pool).await?;
                print!("{}", tree(&folders, &jobs));
            }
        }
        Ok(())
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
