//! Export and import (design §11).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::jobs;
use crate::scheduler;

pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ExportFile {
    format_version: u32,
    #[serde(default)]
    settings: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    folders: Vec<ExportFolder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    jobs: Vec<ExportJob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secrets: Option<ExportSecrets>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ExportFolder {
    path: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ExportJob {
    path: String,
    repo_url: String,
    branch: String,
    file_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schedule: Option<String>,
    timeout_secs: i64,
    catch_up: bool,
    notify_on_failure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_cap: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pinned_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    env: Vec<ExportEnv>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    overrides: Vec<ExportOverride>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ExportEnv {
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(default)]
    secret: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ExportOverride {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(default)]
    secret: bool,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
struct ExportSecrets {
    age: String,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
struct SecretValues {
    #[serde(default)]
    settings: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    overrides: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone)]
struct ImportData {
    settings: BTreeMap<String, String>,
    secret_settings: BTreeSet<String>,
    folders: Vec<String>,
    jobs: Vec<ImportJob>,
}

#[derive(Debug, Clone)]
struct ImportJob {
    path: String,
    repo_url: String,
    branch: String,
    file_path: String,
    schedule: Option<String>,
    timeout_secs: i64,
    catch_up: bool,
    notify_on_failure: bool,
    queue_cap: Option<i64>,
    pinned_commit: Option<String>,
    env: Vec<ImportEnv>,
    overrides: Vec<ImportOverride>,
}

#[derive(Debug, Clone)]
struct ImportEnv {
    key: String,
    value: String,
    secret: bool,
}

#[derive(Debug, Clone)]
struct ImportOverride {
    name: String,
    value: String,
    secret: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Preview {
    pub folders_added: Vec<String>,
    pub jobs_added: Vec<String>,
    pub jobs_updated: Vec<String>,
    pub settings_changed: Vec<String>,
    pub secret_count: usize,
}

/// A validated and decrypted import, ready to preview and apply.
pub struct PreparedImport {
    data: ImportData,
    pub preview: Preview,
}

fn encode(file: &ExportFile, secrets: &SecretValues, passphrase: &str) -> Result<String, String> {
    if passphrase.is_empty() {
        return Err("Enter a passphrase.".into());
    }
    let plaintext = toml::to_string(secrets).map_err(|e| format!("Cannot encode secrets: {e}"))?;
    let recipient =
        age::scrypt::Recipient::new(age::secrecy::SecretString::from(passphrase.to_owned()));
    let encrypted = age::encrypt_and_armor(&recipient, plaintext.as_bytes())
        .map_err(|e| format!("Cannot encrypt secrets: {e}"))?;
    let out = ExportFile {
        format_version: file.format_version,
        settings: file.settings.clone(),
        folders: file.folders.clone(),
        jobs: file.jobs.clone(),
        secrets: Some(ExportSecrets { age: encrypted }),
    };
    toml::to_string_pretty(&out).map_err(|e| format!("Cannot encode export file: {e}"))
}

fn decode(content: &str, passphrase: &str) -> Result<(ExportFile, SecretValues), String> {
    if passphrase.is_empty() {
        return Err("Enter a passphrase.".into());
    }
    let file: ExportFile =
        toml::from_str(content).map_err(|e| format!("Invalid export file: {e}"))?;
    if file.format_version != FORMAT_VERSION {
        return Err(format!(
            "Unsupported export format version {}; expected {FORMAT_VERSION}.",
            file.format_version
        ));
    }
    let Some(encrypted) = &file.secrets else {
        return Err("Missing encrypted secrets in export file.".into());
    };
    let identity =
        age::scrypt::Identity::new(age::secrecy::SecretString::from(passphrase.to_owned()));
    let plaintext = age::decrypt(&identity, encrypted.age.as_bytes())
        .map_err(|_| "Wrong passphrase or corrupt export file.".to_string())?;
    let plaintext =
        String::from_utf8(plaintext).map_err(|_| "Corrupt secrets in export file.".to_string())?;
    let secrets: SecretValues = if plaintext.trim().is_empty() {
        SecretValues::default()
    } else {
        toml::from_str(&plaintext).map_err(|_| "Corrupt secrets in export file.".to_string())?
    };
    Ok((file, secrets))
}

fn validate_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || path
            .split('/')
            .any(|part| part.is_empty() || part.trim() != part || part == "." || part == "..")
    {
        return Err(format!("Invalid path `{path}` in export file."));
    }
    Ok(())
}

fn validate_import_settings(settings: &BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in settings {
        match key.as_str() {
            "base_url" => {
                crate::web::validate_base_url(value)
                    .map_err(|e| format!("Invalid base_url in export file: {e}"))?;
            }
            "timezone" => {
                value
                    .parse::<chrono_tz::Tz>()
                    .map_err(|_| format!("Invalid timezone in export file: `{value}`."))?;
            }
            "max_concurrent" => {
                check_setting_range(value, 1, 256, "max_concurrent")?;
            }
            "max_log_mb" => {
                check_setting_range(value, 1, 1024, "max_log_mb")?;
            }
            "retention_days" => {
                check_setting_range(value, 1, 36500, "retention_days")?;
            }
            "ntfy_token" => {
                crate::notify::validate_token(value)
                    .map_err(|e| format!("Invalid ntfy_token in export file: {e}"))?;
            }
            "ntfy_url" | "ntfy_topic" => {}
            _ => {}
        }
    }
    let ntfy_url = settings.get("ntfy_url").map_or("", String::as_str);
    let ntfy_topic = settings.get("ntfy_topic").map_or("", String::as_str);
    crate::notify::validate_settings(ntfy_url, ntfy_topic)
        .map_err(|e| format!("Invalid ntfy settings in export file: {e}"))?;
    Ok(())
}

fn check_setting_range(value: &str, min: i64, max: i64, name: &str) -> Result<(), String> {
    match value.parse::<i64>() {
        Ok(n) if (min..=max).contains(&n) => Ok(()),
        _ => Err(format!(
            "Invalid {name} in export file: it must be between {min} and {max}."
        )),
    }
}

fn hydrate(file: ExportFile, mut secrets: SecretValues) -> Result<ImportData, String> {
    if file.settings.contains_key("ntfy_token") {
        return Err("ntfy_token must be in the encrypted secrets.".into());
    }
    let mut settings = file.settings;
    let mut secret_settings = BTreeSet::new();
    for (key, value) in secrets.settings {
        if settings.contains_key(&key) {
            return Err(format!(
                "Setting `{key}` appears in both readable settings and secrets."
            ));
        }
        secret_settings.insert(key.clone());
        settings.insert(key, value);
    }
    validate_import_settings(&settings)?;

    let mut folders = Vec::new();
    let mut folder_set = BTreeSet::new();
    for folder in file.folders {
        validate_path(&folder.path)?;
        if !folder_set.insert(folder.path.clone()) {
            return Err(format!("Folder `{}` appears more than once.", folder.path));
        }
        folders.push(folder.path);
    }

    let mut jobs_out = Vec::new();
    let mut job_paths = BTreeSet::new();
    for job in file.jobs {
        validate_path(&job.path)?;
        if !job_paths.insert(job.path.clone()) {
            return Err(format!("Job `{}` appears more than once.", job.path));
        }
        let repo_url = job.repo_url.trim().to_string();
        let branch = job.branch.trim().to_string();
        let file_path = job.file_path.trim().to_string();
        if repo_url.is_empty() || branch.is_empty() || file_path.is_empty() {
            return Err(format!(
                "Job `{}` needs a repository URL, branch, and file path.",
                job.path
            ));
        }
        if !(1..=5_256_000).contains(&job.timeout_secs) {
            return Err(format!(
                "Timeout for `{}` must be between 1 and 5256000 seconds.",
                job.path
            ));
        }
        if let Some(cap) = job.queue_cap
            && cap < 1
        {
            return Err(format!("Queue cap for `{}` must be at least 1.", job.path));
        }
        let schedule = job
            .schedule
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(schedule) = &schedule {
            scheduler::validate(schedule)
                .map_err(|e| format!("Invalid schedule for `{}`: {e}", job.path))?;
        }
        let pinned_commit = job
            .pinned_commit
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut env = Vec::new();
        let mut env_keys = BTreeSet::new();
        for entry in job.env {
            let key = entry.key.trim().to_string();
            if key.is_empty() || key.contains('=') {
                return Err(format!(
                    "Invalid env var `{}` for `{}`.",
                    entry.key, job.path
                ));
            }
            if !env_keys.insert(key.clone()) {
                return Err(format!("Duplicate env var `{key}` for `{}`.", job.path));
            }
            let value = if entry.secret {
                if entry.value.is_some() {
                    return Err(format!(
                        "Secret env var `{key}` for `{}` must not have a readable value.",
                        job.path
                    ));
                }
                secrets
                    .env
                    .get_mut(&job.path)
                    .and_then(|m| m.remove(&key))
                    .ok_or_else(|| {
                        format!(
                            "Missing encrypted value for env var `{key}` of `{}`.",
                            job.path
                        )
                    })?
            } else {
                entry.value.ok_or_else(|| {
                    format!("Missing value for env var `{key}` of `{}`.", job.path)
                })?
            };
            env.push(ImportEnv {
                key,
                value,
                secret: entry.secret,
            });
        }

        let mut overrides = Vec::new();
        let mut override_names = BTreeSet::new();
        for entry in job.overrides {
            let name = entry.name.trim().to_string();
            if name.is_empty() {
                return Err(format!(
                    "Invalid param override `{}` for `{}`.",
                    entry.name, job.path
                ));
            }
            if !override_names.insert(name.clone()) {
                return Err(format!(
                    "Duplicate param override `{name}` for `{}`.",
                    job.path
                ));
            }
            let value = if entry.secret {
                if entry.value.is_some() {
                    return Err(format!(
                        "Secret param override `{name}` for `{}` must not have a readable value.",
                        job.path
                    ));
                }
                secrets
                    .overrides
                    .get_mut(&job.path)
                    .and_then(|m| m.remove(&name))
                    .ok_or_else(|| {
                        format!(
                            "Missing encrypted value for param override `{name}` of `{}`.",
                            job.path
                        )
                    })?
            } else {
                entry.value.ok_or_else(|| {
                    format!(
                        "Missing value for param override `{name}` of `{}`.",
                        job.path
                    )
                })?
            };
            overrides.push(ImportOverride {
                name,
                value,
                secret: entry.secret,
            });
        }

        env.sort_by(|a, b| a.key.cmp(&b.key));
        overrides.sort_by(|a, b| a.name.cmp(&b.name));
        jobs_out.push(ImportJob {
            path: job.path,
            repo_url,
            branch,
            file_path,
            schedule,
            timeout_secs: job.timeout_secs,
            catch_up: job.catch_up,
            notify_on_failure: job.notify_on_failure,
            queue_cap: job.queue_cap,
            pinned_commit,
            env,
            overrides,
        });
    }
    if secrets.env.values().any(|m| !m.is_empty())
        || secrets.overrides.values().any(|m| !m.is_empty())
    {
        return Err("Export file has secrets for unknown jobs or keys.".into());
    }
    jobs_out.sort_by(|a, b| a.path.cmp(&b.path));
    folders.sort();
    Ok(ImportData {
        settings,
        secret_settings,
        folders,
        jobs: jobs_out,
    })
}

fn add_folder_prefixes(path: &str, out: &mut BTreeSet<String>) {
    let mut current = String::new();
    for part in path.split('/') {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(part);
        out.insert(current.clone());
    }
}

fn required_folders(data: &ImportData) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for folder in &data.folders {
        add_folder_prefixes(folder, &mut out);
    }
    for job in &data.jobs {
        if let Some((parent, _)) = job.path.rsplit_once('/') {
            add_folder_prefixes(parent, &mut out);
        }
    }
    out
}

fn plan_import(
    data: &ImportData,
    existing_folders: &BTreeSet<String>,
    existing_jobs: &BTreeSet<String>,
    existing_settings: &BTreeMap<String, String>,
) -> Result<Preview, String> {
    let required = required_folders(data);
    for folder in &required {
        if existing_jobs.contains(folder) || data.jobs.iter().any(|job| &job.path == folder) {
            return Err(format!(
                "Cannot create folder `{folder}` because a job has that path."
            ));
        }
    }
    for job in &data.jobs {
        if existing_folders.contains(&job.path) || required.contains(&job.path) {
            return Err(format!(
                "Cannot add job `{}` because a folder has that path.",
                job.path
            ));
        }
    }
    let folders_added = required
        .difference(existing_folders)
        .cloned()
        .collect::<Vec<_>>();
    let mut jobs_added = Vec::new();
    let mut jobs_updated = Vec::new();
    for job in &data.jobs {
        if existing_jobs.contains(&job.path) {
            jobs_updated.push(job.path.clone());
        } else {
            jobs_added.push(job.path.clone());
        }
    }
    jobs_added.sort();
    jobs_updated.sort();
    let settings_changed = data
        .settings
        .iter()
        .filter(|(key, value)| existing_settings.get(*key) != Some(*value))
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    let secret_count = data.secret_settings.len()
        + data
            .jobs
            .iter()
            .map(|job| {
                job.env.iter().filter(|e| e.secret).count()
                    + job.overrides.iter().filter(|o| o.secret).count()
            })
            .sum::<usize>();
    Ok(Preview {
        folders_added,
        jobs_added,
        jobs_updated,
        settings_changed,
        secret_count,
    })
}

struct Existing {
    folders: BTreeMap<String, i64>,
    jobs: BTreeMap<String, i64>,
    settings: BTreeMap<String, String>,
}

fn folder_paths_with_ids(rows: &[(i64, Option<i64>, String)]) -> BTreeMap<String, i64> {
    let mut paths = BTreeMap::new();
    for (id, _, _) in rows {
        let mut parts = Vec::new();
        let mut current = Some(*id);
        while let Some(id) = current {
            let Some((_, parent, name)) = rows.iter().find(|(row_id, _, _)| *row_id == id) else {
                break;
            };
            parts.push(name.clone());
            current = *parent;
        }
        parts.reverse();
        paths.insert(parts.join("/"), *id);
    }
    paths
}

async fn load_existing(conn: &mut sqlx::SqliteConnection) -> Result<Existing, String> {
    let folder_rows = sqlx::query("SELECT id, parent_id, name FROM folders ORDER BY id")
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    let mut folders_raw = Vec::new();
    for row in folder_rows {
        let id: i64 = row.get("id");
        let parent: Option<i64> = row.get("parent_id");
        let name: String = row.get("name");
        folders_raw.push((id, parent, name));
    }
    let folder_paths = folder_paths_with_ids(&folders_raw);
    let mut folder_id_to_path = BTreeMap::new();
    for (path, id) in &folder_paths {
        folder_id_to_path.insert(*id, path.clone());
    }

    let job_rows = sqlx::query("SELECT id, folder_id, name FROM jobs ORDER BY id")
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    let mut jobs = BTreeMap::new();
    for row in job_rows {
        let id: i64 = row.get("id");
        let folder: Option<i64> = row.get("folder_id");
        let name: String = row.get("name");
        let path = match folder.and_then(|id| folder_id_to_path.get(&id)) {
            Some(folder) => format!("{folder}/{name}"),
            None => name,
        };
        jobs.insert(path, id);
    }

    let setting_rows = sqlx::query("SELECT key, value FROM settings ORDER BY key")
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    let mut settings = BTreeMap::new();
    for row in setting_rows {
        let key: String = row.get("key");
        let value: String = row.get("value");
        settings.insert(key, value);
    }
    Ok(Existing {
        folders: folder_paths,
        jobs,
        settings,
    })
}

pub async fn export_toml(pool: &SqlitePool, passphrase: &str) -> Result<String, String> {
    if passphrase.is_empty() {
        return Err("Enter a passphrase.".into());
    }
    let mut secrets = SecretValues::default();
    let mut settings = BTreeMap::new();
    let rows = sqlx::query("SELECT key, value, is_secret FROM settings ORDER BY key")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    for row in rows {
        let key: String = row.get("key");
        let value: String = row.get("value");
        let is_secret: i64 = row.get("is_secret");
        if is_secret != 0 || key == "ntfy_token" {
            secrets.settings.insert(key, value);
        } else {
            settings.insert(key, value);
        }
    }

    let folder_rows = sqlx::query("SELECT id, parent_id, name FROM folders ORDER BY id")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut folders_raw = Vec::new();
    for row in folder_rows {
        folders_raw.push((
            row.get::<i64, _>("id"),
            row.get::<Option<i64>, _>("parent_id"),
            row.get::<String, _>("name"),
        ));
    }
    let folders = folder_paths_with_ids(&folders_raw)
        .into_keys()
        .map(|path| ExportFolder { path })
        .collect();

    let mut job_pairs = jobs::ui_paths(pool).await.map_err(|e| e.to_string())?;
    job_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut export_jobs = Vec::new();
    for (path, job) in job_pairs {
        let mut env = Vec::new();
        for row in jobs::env(pool, job.id).await.map_err(|e| e.to_string())? {
            if row.is_secret {
                secrets
                    .env
                    .entry(path.clone())
                    .or_default()
                    .insert(row.key.clone(), row.value);
                env.push(ExportEnv {
                    key: row.key,
                    value: None,
                    secret: true,
                });
            } else {
                env.push(ExportEnv {
                    key: row.key,
                    value: Some(row.value),
                    secret: false,
                });
            }
        }
        let mut overrides = Vec::new();
        for row in jobs::overrides(pool, job.id)
            .await
            .map_err(|e| e.to_string())?
        {
            if row.is_secret {
                secrets
                    .overrides
                    .entry(path.clone())
                    .or_default()
                    .insert(row.name.clone(), row.value);
                overrides.push(ExportOverride {
                    name: row.name,
                    value: None,
                    secret: true,
                });
            } else {
                overrides.push(ExportOverride {
                    name: row.name,
                    value: Some(row.value),
                    secret: false,
                });
            }
        }
        export_jobs.push(ExportJob {
            path,
            repo_url: job.repo_url,
            branch: job.branch,
            file_path: job.file_path,
            schedule: job
                .schedule
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            timeout_secs: job.timeout_secs,
            catch_up: job.catch_up,
            notify_on_failure: job.notify_on_failure,
            queue_cap: job.queue_cap,
            pinned_commit: job.pinned_commit,
            env,
            overrides,
        });
    }

    let file = ExportFile {
        format_version: FORMAT_VERSION,
        settings,
        folders,
        jobs: export_jobs,
        secrets: None,
    };
    encode(&file, &secrets, passphrase)
}

pub async fn prepare(
    pool: &SqlitePool,
    content: &str,
    passphrase: &str,
) -> Result<PreparedImport, String> {
    let (file, secrets) = decode(content, passphrase)?;
    let data = hydrate(file, secrets)?;
    let mut conn = pool.acquire().await.map_err(|e| e.to_string())?;
    let existing = load_existing(&mut conn).await?;
    let existing_folders = existing.folders.keys().cloned().collect::<BTreeSet<_>>();
    let existing_jobs = existing.jobs.keys().cloned().collect::<BTreeSet<_>>();
    let preview = plan_import(&data, &existing_folders, &existing_jobs, &existing.settings)?;
    Ok(PreparedImport { data, preview })
}

pub async fn apply(
    pool: &SqlitePool,
    data_dir: &Path,
    prepared: &PreparedImport,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let data = &prepared.data;
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let existing = load_existing(&mut tx).await?;
    let existing_folders = existing.folders.keys().cloned().collect::<BTreeSet<_>>();
    let existing_jobs = existing.jobs.keys().cloned().collect::<BTreeSet<_>>();
    plan_import(data, &existing_folders, &existing_jobs, &existing.settings)?;

    let old_tz = existing
        .settings
        .get("timezone")
        .cloned()
        .unwrap_or_else(|| "UTC".into());
    let new_tz_name = data
        .settings
        .get("timezone")
        .cloned()
        .unwrap_or(old_tz.clone());
    let new_tz: chrono_tz::Tz = new_tz_name
        .parse()
        .map_err(|_| format!("Invalid timezone in export file: `{new_tz_name}`."))?;
    let timezone_changed = new_tz_name != old_tz;

    for (key, value) in &data.settings {
        let is_secret = i64::from(data.secret_settings.contains(key));
        sqlx::query(
            "INSERT INTO settings (key, value, is_secret) VALUES (?, ?, ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, is_secret = excluded.is_secret",
        )
        .bind(key)
        .bind(value)
        .bind(is_secret)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }

    let mut folder_ids = existing.folders.clone();
    let required = required_folders(data);
    let mut ordered = required.iter().cloned().collect::<Vec<_>>();
    ordered.sort_by(|a, b| {
        a.matches('/')
            .count()
            .cmp(&b.matches('/').count())
            .then_with(|| a.cmp(b))
    });
    for path in ordered {
        if folder_ids.contains_key(&path) {
            continue;
        }
        let (parent_path, name) = match path.rsplit_once('/') {
            Some((parent, name)) => (Some(parent), name),
            None => (None, path.as_str()),
        };
        let parent_id = match parent_path {
            Some(parent) => Some(
                *folder_ids
                    .get(parent)
                    .ok_or_else(|| format!("Parent folder `{parent}` for `{path}` is missing."))?,
            ),
            None => None,
        };
        let id: i64 =
            sqlx::query_scalar("INSERT INTO folders (parent_id, name) VALUES (?, ?) RETURNING id")
                .bind(parent_id)
                .bind(name)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        folder_ids.insert(path, id);
    }

    let mut new_job_ids = Vec::new();
    for job in &data.jobs {
        let (parent_path, name) = match job.path.rsplit_once('/') {
            Some((parent, name)) => (Some(parent), name),
            None => (None, job.path.as_str()),
        };
        let folder_id =
            match parent_path {
                Some(parent) => Some(*folder_ids.get(parent).ok_or_else(|| {
                    format!("Folder `{parent}` for job `{}` is missing.", job.path)
                })?),
                None => None,
            };
        let next_due = job
            .schedule
            .as_deref()
            .and_then(|schedule| scheduler::next_after(schedule, new_tz, now).ok())
            .map(|at| at.timestamp());
        let job_id = if let Some(&id) = existing.jobs.get(&job.path) {
            sqlx::query(
                "UPDATE jobs SET folder_id = ?, name = ?, repo_url = ?, branch = ?,
                    file_path = ?, schedule = ?, timeout_secs = ?, catch_up = ?,
                    notify_on_failure = ?, pinned_commit = ?, queue_cap = ?, next_due_at = ?
                 WHERE id = ?",
            )
            .bind(folder_id)
            .bind(name)
            .bind(&job.repo_url)
            .bind(&job.branch)
            .bind(&job.file_path)
            .bind(&job.schedule)
            .bind(job.timeout_secs)
            .bind(job.catch_up)
            .bind(job.notify_on_failure)
            .bind(&job.pinned_commit)
            .bind(job.queue_cap)
            .bind(next_due)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            sqlx::query("DELETE FROM job_env WHERE job_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            sqlx::query("DELETE FROM job_param_overrides WHERE job_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            id
        } else {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO jobs (folder_id, name, repo_url, branch, file_path, schedule,
                    timeout_secs, catch_up, notify_on_failure, pinned_commit, queue_cap,
                    next_due_at, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
            )
            .bind(folder_id)
            .bind(name)
            .bind(&job.repo_url)
            .bind(&job.branch)
            .bind(&job.file_path)
            .bind(&job.schedule)
            .bind(job.timeout_secs)
            .bind(job.catch_up)
            .bind(job.notify_on_failure)
            .bind(&job.pinned_commit)
            .bind(job.queue_cap)
            .bind(next_due)
            .bind(now.timestamp())
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            new_job_ids.push(id);
            id
        };
        for entry in &job.env {
            sqlx::query("INSERT INTO job_env (job_id, key, value, is_secret) VALUES (?, ?, ?, ?)")
                .bind(job_id)
                .bind(&entry.key)
                .bind(&entry.value)
                .bind(entry.secret)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
        for entry in &job.overrides {
            sqlx::query(
                "INSERT INTO job_param_overrides (job_id, name, value, is_secret)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(job_id)
            .bind(&entry.name)
            .bind(&entry.value)
            .bind(entry.secret)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
    }

    if timezone_changed {
        let rows = sqlx::query("SELECT id, schedule FROM jobs")
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        for row in rows {
            let id: i64 = row.get("id");
            let schedule: Option<String> = row.get("schedule");
            let due = schedule
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|schedule| scheduler::next_after(schedule, new_tz, now).ok())
                .map(|at| at.timestamp());
            sqlx::query("UPDATE jobs SET next_due_at = ? WHERE id = ?")
                .bind(due)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
    }

    let mut created_dirs = Vec::new();
    for id in &new_job_ids {
        let dir = data_dir.join("jobs").join(id.to_string());
        if !dir.exists() {
            if let Err(e) = std::fs::create_dir_all(&dir) {
                for path in &created_dirs {
                    let _ = std::fs::remove_dir_all(path);
                }
                return Err(format!("Cannot create job folder {}: {e}", dir.display()));
            }
            created_dirs.push(dir);
        }
    }
    if let Err(e) = tx.commit().await {
        for path in &created_dirs {
            let _ = std::fs::remove_dir_all(path);
        }
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_file() -> ExportFile {
        ExportFile {
            format_version: FORMAT_VERSION,
            settings: BTreeMap::from([
                ("base_url".into(), "http://localhost:8080".into()),
                ("timezone".into(), "UTC".into()),
                ("max_concurrent".into(), "2".into()),
                ("max_log_mb".into(), "50".into()),
                ("retention_days".into(), "30".into()),
            ]),
            folders: vec![
                ExportFolder {
                    path: "sites".into(),
                },
                ExportFolder {
                    path: "sites/blog".into(),
                },
            ],
            jobs: vec![ExportJob {
                path: "sites/blog/game".into(),
                repo_url: "file:///repo.git".into(),
                branch: "main".into(),
                file_path: "tide.lua".into(),
                schedule: Some("0 3 * * *".into()),
                timeout_secs: 1800,
                catch_up: true,
                notify_on_failure: true,
                queue_cap: Some(5),
                pinned_commit: None,
                env: vec![
                    ExportEnv {
                        key: "PLAIN".into(),
                        value: Some("yes".into()),
                        secret: false,
                    },
                    ExportEnv {
                        key: "TOKEN".into(),
                        value: None,
                        secret: true,
                    },
                ],
                overrides: vec![
                    ExportOverride {
                        name: "api_key".into(),
                        value: None,
                        secret: true,
                    },
                    ExportOverride {
                        name: "who".into(),
                        value: Some("world".into()),
                        secret: false,
                    },
                ],
            }],
            secrets: None,
        }
    }

    fn sample_secrets() -> SecretValues {
        SecretValues {
            settings: BTreeMap::from([("ntfy_token".into(), "top-secret".into())]),
            env: BTreeMap::from([(
                "sites/blog/game".into(),
                BTreeMap::from([("TOKEN".into(), "env-secret".into())]),
            )]),
            overrides: BTreeMap::from([(
                "sites/blog/game".into(),
                BTreeMap::from([("api_key".into(), "param-secret".into())]),
            )]),
        }
    }

    #[test]
    fn export_round_trips_through_toml_and_age_without_readable_secrets() {
        let file = sample_file();
        let secrets = sample_secrets();
        let encoded = encode(&file, &secrets, "correct horse battery staple").unwrap();
        assert!(encoded.contains("format_version = 1"), "{encoded}");
        assert!(encoded.contains("BEGIN AGE ENCRYPTED FILE"), "{encoded}");
        for secret in ["top-secret", "env-secret", "param-secret"] {
            assert!(!encoded.contains(secret), "secret leaked: {secret}");
        }
        let (decoded_file, decoded_secrets) =
            decode(&encoded, "correct horse battery staple").unwrap();
        let data = hydrate(decoded_file, decoded_secrets).unwrap();
        assert_eq!(data.settings["ntfy_token"], "top-secret");
        assert!(data.secret_settings.contains("ntfy_token"));
        let job = &data.jobs[0];
        assert_eq!(job.path, "sites/blog/game");
        assert_eq!(
            job.env.iter().find(|e| e.key == "TOKEN").unwrap().value,
            "env-secret"
        );
        assert_eq!(
            job.overrides
                .iter()
                .find(|o| o.name == "api_key")
                .unwrap()
                .value,
            "param-secret"
        );

        assert!(
            decode(&encoded, "wrong passphrase")
                .unwrap_err()
                .contains("Wrong passphrase")
        );
        let marker = "-----BEGIN AGE ENCRYPTED FILE-----";
        let start = encoded.find(marker).unwrap();
        let body = encoded[start..].find('\n').unwrap() + start + 1;
        let mut tampered = encoded.into_bytes();
        tampered[body] = if tampered[body] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).unwrap();
        assert!(
            decode(&tampered, "correct horse battery staple")
                .unwrap_err()
                .contains("Wrong passphrase or corrupt")
        );
    }

    #[test]
    fn decode_rejects_bad_versions_toml_and_empty_passphrases() {
        let mut file = sample_file();
        file.format_version = 2;
        let encoded = encode(&file, &SecretValues::default(), "pass").unwrap();
        assert!(decode(&encoded, "pass").unwrap_err().contains("version"));
        assert!(
            decode("not toml", "pass")
                .unwrap_err()
                .contains("Invalid export file")
        );
        assert!(decode("not toml", "").unwrap_err().contains("passphrase"));
        assert!(
            encode(&sample_file(), &SecretValues::default(), "")
                .unwrap_err()
                .contains("passphrase")
        );
    }

    #[test]
    fn hydrate_rejects_bad_values_and_missing_secrets() {
        let file = sample_file();
        let missing = hydrate(file, SecretValues::default()).unwrap_err();
        assert!(
            missing.contains("TOKEN") || missing.contains("secret"),
            "{missing}"
        );

        let file = sample_file();
        let mut secrets = sample_secrets();
        secrets.env.clear();
        let err = hydrate(file, secrets).unwrap_err();
        assert!(err.contains("TOKEN") || err.contains("secret"), "{err}");

        let mut file = sample_file();
        file.jobs[0].schedule = Some("0 0 L * *".into());
        let err = hydrate(file, sample_secrets()).unwrap_err();
        assert!(err.contains("cron"), "{err}");

        let mut file = sample_file();
        file.jobs[0].timeout_secs = 0;
        let err = hydrate(file, sample_secrets()).unwrap_err();
        assert!(err.to_lowercase().contains("timeout"), "{err}");

        let mut file = sample_file();
        file.settings
            .insert("ntfy_url".into(), "ftp://ntfy.sh".into());
        file.settings
            .insert("ntfy_topic".into(), "tideci-alerts".into());
        let err = hydrate(file, sample_secrets()).unwrap_err();
        assert!(err.contains("ntfy"), "{err}");
    }

    #[test]
    fn plan_import_classifies_adds_updates_settings_and_collisions() {
        let data = hydrate(sample_file(), sample_secrets()).unwrap();
        let existing_folders = BTreeSet::from(["sites".to_string()]);
        let existing_jobs = BTreeSet::from(["sites/blog/other".to_string()]);
        let existing_settings = BTreeMap::from([
            ("base_url".to_string(), "http://localhost:8080".to_string()),
            ("timezone".to_string(), "UTC".to_string()),
            ("max_concurrent".to_string(), "2".to_string()),
            ("max_log_mb".to_string(), "1".to_string()),
            ("retention_days".to_string(), "30".to_string()),
        ]);
        let preview =
            plan_import(&data, &existing_folders, &existing_jobs, &existing_settings).unwrap();
        assert_eq!(preview.folders_added, vec!["sites/blog".to_string()]);
        assert_eq!(preview.jobs_added, vec!["sites/blog/game".to_string()]);
        assert!(preview.jobs_updated.is_empty());
        assert_eq!(
            preview.settings_changed,
            vec!["max_log_mb".to_string(), "ntfy_token".to_string()]
        );
        assert_eq!(preview.secret_count, 3);

        let existing_jobs = BTreeSet::from(["sites/blog/game".to_string()]);
        let preview =
            plan_import(&data, &existing_folders, &existing_jobs, &existing_settings).unwrap();
        assert!(preview.jobs_added.is_empty());
        assert_eq!(preview.jobs_updated, vec!["sites/blog/game".to_string()]);

        let collision = BTreeSet::from(["sites/blog".to_string()]);
        assert!(plan_import(&data, &existing_folders, &collision, &existing_settings).is_err());
        let folder_collision = BTreeSet::from(["sites/blog/game".to_string()]);
        assert!(
            plan_import(
                &data,
                &folder_collision,
                &BTreeSet::new(),
                &existing_settings
            )
            .is_err()
        );
    }
}
