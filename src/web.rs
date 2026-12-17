use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use askama::Template;
use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, Form, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use url::Url;

use crate::db;
use crate::db::jobs::{self, FolderRow, JobRow, NewJob};
use crate::db::runs;
use crate::export;
use crate::lifecycle::{self, Context};
use crate::log::utc_timestamp;
use crate::logs::{self, LogLine};
use crate::notify::{self, Notifier};
use crate::scheduler;
use crate::ssh;

const SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;
const SESSION_COOKIE: &str = "tide_session";
const CSRF_COOKIE: &str = "tide_csrf";

type WebResult = Result<Response, StatusCode>;

#[derive(Clone)]
struct App {
    pool: SqlitePool,
    setup_code: String,
    csrf_key: [u8; 32],
    throttle: Arc<Mutex<HashMap<IpAddr, Attempt>>>,
    hash_slots: Arc<tokio::sync::Semaphore>,
    trust_proxy: bool,
    data_dir: PathBuf,
    logs: logs::Registry,
    pending_imports: Arc<Mutex<HashMap<String, PendingImport>>>,
}

struct PendingImport {
    session: String,
    expires: Instant,
    prepared: export::PreparedImport,
}

fn expire_pending_imports(pending: &mut HashMap<String, PendingImport>, now: Instant) {
    pending.retain(|_, item| item.expires > now);
}

struct Attempt {
    failures: u32,
    blocked_until: Instant,
    last_seen: Instant,
    in_flight: bool,
}

struct AttemptGuard {
    attempts: Arc<Mutex<HashMap<IpAddr, Attempt>>>,
    ip: IpAddr,
}

enum AttemptError {
    Blocked(u64),
    Busy,
}

impl Drop for AttemptGuard {
    fn drop(&mut self) {
        if let Ok(mut attempts) = self.attempts.lock()
            && let Some(attempt) = attempts.get_mut(&self.ip)
        {
            attempt.in_flight = false;
        }
    }
}

#[derive(Template)]
#[template(path = "setup.html")]
struct SetupPage<'a> {
    csrf: &'a str,
    error: &'a str,
    code: &'a str,
    username: &'a str,
    settings: &'a Settings,
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage<'a> {
    csrf: &'a str,
    error: &'a str,
}

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage<'a> {
    csrf: &'a str,
    section: &'a str,
    error: &'a str,
    saved: bool,
    imported: bool,
    settings: Settings,
    ssh_public_key: String,
    notice: &'a str,
}

#[derive(Clone, Deserialize)]
struct Settings {
    base_url: String,
    timezone: String,
    max_concurrent: String,
    max_log_mb: String,
    retention_days: String,
    #[serde(default)]
    ntfy_url: String,
    #[serde(default)]
    ntfy_topic: String,
    #[serde(default)]
    ntfy_token: String,
    #[serde(default)]
    clear_ntfy_token: Option<String>,
    #[serde(skip)]
    ntfy_token_saved: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            timezone: "UTC".into(),
            max_concurrent: "2".into(),
            max_log_mb: "50".into(),
            retention_days: "30".into(),
            ntfy_url: String::new(),
            ntfy_topic: String::new(),
            ntfy_token: String::new(),
            clear_ntfy_token: None,
            ntfy_token_saved: false,
        }
    }
}

#[derive(Deserialize)]
struct SetupForm {
    csrf: String,
    code: String,
    username: String,
    password: String,
    confirm: String,
    #[serde(flatten)]
    settings: Settings,
}

#[derive(Deserialize)]
struct LoginForm {
    csrf: String,
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct SettingsForm {
    csrf: String,
    #[serde(flatten)]
    settings: Settings,
}

#[derive(Deserialize)]
struct CsrfForm {
    csrf: String,
}

pub async fn router(
    pool: SqlitePool,
    trust_proxy: bool,
    data_dir: PathBuf,
    logs: logs::Registry,
) -> Result<Router, Box<dyn std::error::Error>> {
    let mut csrf_key = [0u8; 32];
    getrandom::fill(&mut csrf_key).map_err(|e| std::io::Error::other(e.to_string()))?;
    let setup_code = random_token().map_err(|e| std::io::Error::other(e.to_string()))?;
    if !has_user(&pool)
        .await
        .map_err(|e| format!("cannot check setup: {e}"))?
    {
        println!("Setup code: {setup_code}");
    }
    let app = App {
        pool,
        setup_code,
        csrf_key,
        throttle: Arc::new(Mutex::new(HashMap::new())),
        hash_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        trust_proxy,
        data_dir,
        logs,
        pending_imports: Arc::new(Mutex::new(HashMap::new())),
    };
    let pending_imports = Arc::clone(&app.pending_imports);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        loop {
            ticker.tick().await;
            if let Ok(mut pending) = pending_imports.lock() {
                expire_pending_imports(&mut pending, Instant::now());
            }
        }
    });
    Ok(Router::new()
        .route("/", get(overview))
        .route("/setup", get(setup_page).post(setup))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/settings", get(settings_page).post(save_settings))
        .route("/settings/test-notify", post(test_notify))
        .route("/settings/export", post(export_settings))
        .route("/import", post(import_submit))
        .route("/import/{token}", get(import_preview))
        .route("/import/{token}/merge", post(import_merge))
        .route("/import/{token}/cancel", post(import_cancel))
        .route("/schedule-preview", get(schedule_preview))
        .route("/running", get(running_page))
        .route("/jobs", get(jobs_page).post(create_job))
        .route("/jobs/new", get(new_job_page))
        .route("/jobs/{id}", get(job_page))
        .route("/jobs/{id}/config", get(job_config_page).post(save_job))
        .route("/jobs/{id}/file", get(job_file_page))
        .route("/jobs/{id}/refresh", post(refresh_job))
        .route("/jobs/{id}/delete", post(delete_job))
        .route("/jobs/{id}/wipe-workspace", post(wipe_workspace))
        .route("/jobs/{id}/env", post(save_env))
        .route("/jobs/{id}/env/delete", post(delete_env))
        .route("/jobs/{id}/overrides", post(save_override))
        .route("/jobs/{id}/overrides/delete", post(delete_override))
        .route("/jobs/{id}/run", get(run_job_page).post(enqueue_run))
        .route("/runs/{id}", get(run_page))
        .route("/runs/{id}/state", get(run_state))
        .route("/runs/{id}/stream", get(run_stream))
        .route("/runs/{id}/cancel", post(cancel_run))
        .route("/folders", post(create_folder))
        .route("/folders/new", get(new_folder_page))
        .route("/folders/{id}", get(folder_page).post(update_folder))
        .route("/folders/{id}/delete", post(delete_folder))
        .route("/style.css", get(style))
        .route("/app.js", get(app_script))
        .route("/setup.js", get(setup_script))
        .route("/favicon.svg", get(favicon))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .layer(middleware::from_fn(security_headers))
        .with_state(app))
}

fn internal<E: std::fmt::Display>(error: E) -> StatusCode {
    eprintln!("web: {error}");
    StatusCode::INTERNAL_SERVER_ERROR
}

fn render<T: Template>(page: T) -> WebResult {
    Ok(Html(page.render().map_err(internal)?).into_response())
}

fn throttled<T: Template>(page: T, seconds: u64) -> WebResult {
    let mut response = render(page)?;
    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&seconds.to_string()).map_err(internal)?,
    );
    Ok(response)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn random_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(hex(&bytes))
}

fn digest(value: &str) -> String {
    hex(&Sha256::digest(value.as_bytes()))
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn cookie_is_secure(base_url: Option<&str>, headers: &HeaderMap, trust_proxy: bool) -> bool {
    base_url.map_or_else(
        || secure_request(headers, trust_proxy),
        |url| url.starts_with("https://"),
    )
}

async fn stored_base_url(pool: &SqlitePool) -> Result<Option<String>, String> {
    let url = notify::base_url(pool).await?;
    Ok((!url.is_empty()).then_some(url))
}

fn secure_request(headers: &HeaderMap, trust_proxy: bool) -> bool {
    if trust_proxy
        && headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https")
    {
        return true;
    }
    let local = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|host| Url::parse(&format!("http://{host}")).ok())
        .is_some_and(|url| is_local_host(&url));
    !local
}

fn is_local_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn cookie_header(
    name: &str,
    value: &str,
    secure: bool,
    max_age: Option<i64>,
    same_site: &str,
) -> String {
    let mut result = format!("{name}={value}; Path=/; HttpOnly; SameSite={same_site}");
    if secure {
        result.push_str("; Secure");
    }
    if let Some(age) = max_age {
        result.push_str(&format!("; Max-Age={age}"));
    }
    result
}

fn add_cookie(mut response: Response, value: &str) -> WebResult {
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(value).map_err(internal)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn csrf_mac(app: &App, headers: &HeaderMap, nonce: &str) -> Result<Hmac<Sha256>, StatusCode> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&app.csrf_key).map_err(internal)?;
    mac.update(nonce.as_bytes());
    mac.update(b":");
    mac.update(cookie(headers, SESSION_COOKIE).unwrap_or("").as_bytes());
    Ok(mac)
}

fn valid_setup_code(app: &App, code: &str) -> Result<bool, StatusCode> {
    let mut expected = Hmac::<Sha256>::new_from_slice(&app.csrf_key).map_err(internal)?;
    expected.update(app.setup_code.as_bytes());
    let mut supplied = Hmac::<Sha256>::new_from_slice(&app.csrf_key).map_err(internal)?;
    supplied.update(code.as_bytes());
    Ok(supplied
        .verify_slice(&expected.finalize().into_bytes())
        .is_ok())
}

fn new_csrf(app: &App, headers: &HeaderMap) -> Result<String, StatusCode> {
    let nonce = random_token().map_err(internal)?;
    let mac = csrf_mac(app, headers, &nonce)?;
    Ok(format!("{nonce}.{}", hex(&mac.finalize().into_bytes())))
}

fn check_origin(headers: &HeaderMap) -> Result<(), StatusCode> {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Url::parse(value).ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|host| Url::parse(&format!("{}://{host}", origin.scheme())).ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    if origin.origin() != host.origin() {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

fn check_csrf(app: &App, headers: &HeaderMap, token: &str) -> Result<(), StatusCode> {
    check_origin(headers)?;
    verify_csrf(app, headers, token)
}

fn verify_csrf(app: &App, headers: &HeaderMap, token: &str) -> Result<(), StatusCode> {
    if cookie(headers, CSRF_COOKIE) != Some(token) {
        return Err(StatusCode::FORBIDDEN);
    }
    let (nonce, tag) = token.split_once('.').ok_or(StatusCode::FORBIDDEN)?;
    if nonce.len() != 64 || tag.len() != 64 {
        return Err(StatusCode::FORBIDDEN);
    }
    let tag = unhex(tag).ok_or(StatusCode::FORBIDDEN)?;
    let mac = csrf_mac(app, headers, nonce)?;
    mac.verify_slice(&tag).map_err(|_| StatusCode::FORBIDDEN)
}

async fn csrf_page(
    app: &App,
    headers: &HeaderMap,
    build: impl FnOnce(&str) -> WebResult,
) -> WebResult {
    let token = match cookie(headers, CSRF_COOKIE)
        .filter(|token| verify_csrf(app, headers, token).is_ok())
    {
        Some(token) => token.to_owned(),
        None => new_csrf(app, headers)?,
    };
    let base_url = stored_base_url(&app.pool).await.map_err(internal)?;
    let secure = cookie_is_secure(base_url.as_deref(), headers, app.trust_proxy);
    let response = build(&token)?;
    add_cookie(
        response,
        &cookie_header(CSRF_COOKIE, &token, secure, None, "Lax"),
    )
}

async fn has_user(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await
        .map(|n| n != 0)
}

async fn session_user(pool: &SqlitePool, headers: &HeaderMap) -> Result<Option<i64>, sqlx::Error> {
    let Some(token) = cookie(headers, SESSION_COOKIE)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, i64>(
        "SELECT user_id FROM sessions WHERE token_hash = ? AND expires_at > ?",
    )
    .bind(digest(token))
    .bind(db::now())
    .fetch_optional(pool)
    .await
}

fn peer_ip(headers: &HeaderMap, peer: SocketAddr, trust_proxy: bool) -> IpAddr {
    if trust_proxy
        && let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit(',').next())
            .and_then(|s| s.trim().parse().ok())
    {
        return ip;
    }
    peer.ip()
}

fn allowed(app: &App, ip: IpAddr) -> Result<AttemptGuard, AttemptError> {
    let mut attempts = app.throttle.lock().map_err(|_| AttemptError::Busy)?;
    let now = Instant::now();
    attempts.retain(|_, value| {
        value.in_flight || now.duration_since(value.last_seen) < Duration::from_secs(600)
    });
    if attempts.len() >= 10_000 && !attempts.contains_key(&ip) {
        return Err(AttemptError::Busy);
    }
    let attempt = attempts.entry(ip).or_insert(Attempt {
        failures: 0,
        blocked_until: now,
        last_seen: now,
        in_flight: false,
    });
    if attempt.in_flight {
        return Err(AttemptError::Busy);
    }
    if attempt.blocked_until > now {
        let wait = attempt.blocked_until.saturating_duration_since(now);
        let seconds = wait
            .as_secs()
            .saturating_add(u64::from(wait.subsec_nanos() > 0))
            .max(1);
        return Err(AttemptError::Blocked(seconds));
    }
    attempt.in_flight = true;
    attempt.last_seen = now;
    Ok(AttemptGuard {
        attempts: Arc::clone(&app.throttle),
        ip,
    })
}

fn failed(app: &App, ip: IpAddr) -> Result<(), StatusCode> {
    let mut attempts = app.throttle.lock().map_err(internal)?;
    let now = Instant::now();
    if attempts.len() >= 10_000 && !attempts.contains_key(&ip) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let entry = attempts.entry(ip).or_insert(Attempt {
        failures: 0,
        blocked_until: now,
        last_seen: now,
        in_flight: false,
    });
    entry.failures = entry.failures.saturating_add(1);
    entry.last_seen = now;
    entry.blocked_until =
        now + Duration::from_secs((1u64 << entry.failures.saturating_sub(1).min(6)).min(60));
    Ok(())
}

fn clear_failures(app: &App, ip: IpAddr) -> Result<(), StatusCode> {
    app.throttle.lock().map_err(internal)?.remove(&ip);
    Ok(())
}

pub fn validate_base_url(value: &str) -> Result<String, String> {
    let url = Url::parse(value.trim()).map_err(|_| "Enter a valid base URL.".to_string())?;
    if url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || url.host_str().is_none()
    {
        return Err("Use a host URL without credentials, a path, query, or fragment.".into());
    }
    let local = is_local_host(&url);
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return Err("Use HTTPS, except for localhost development.".into());
    }
    Ok(url.to_string().trim_end_matches('/').to_owned())
}

fn validate_settings(settings: &mut Settings) -> Result<(), String> {
    settings.base_url = validate_base_url(&settings.base_url)?;
    settings
        .timezone
        .parse::<chrono_tz::Tz>()
        .map_err(|_| "Enter a valid IANA timezone, such as UTC.".to_string())?;
    for (name, value, max) in [
        ("Max concurrent runs", &settings.max_concurrent, 256),
        ("Max log size", &settings.max_log_mb, 1024),
        ("Log retention", &settings.retention_days, 36500),
    ] {
        if !value.parse::<i64>().is_ok_and(|n| (1..=max).contains(&n)) {
            return Err(format!("{name} must be between 1 and {max}."));
        }
    }
    let (url, topic) = notify::validate_settings(&settings.ntfy_url, &settings.ntfy_topic)?;
    settings.ntfy_url = url;
    settings.ntfy_topic = topic;
    settings.ntfy_token = notify::validate_token(&settings.ntfy_token)?;
    if settings.clear_ntfy_token.is_some() && !settings.ntfy_token.is_empty() {
        return Err("Enter a new ntfy token or clear the saved token, not both.".into());
    }
    Ok(())
}

#[derive(Deserialize)]
struct PreviewQuery {
    #[serde(default)]
    schedule: String,
}

#[derive(Serialize)]
struct PreviewJson {
    timezone: String,
    times: Vec<String>,
}

async fn schedule_preview(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<PreviewQuery>,
) -> WebResult {
    if session_user(&app.pool, &headers)
        .await
        .map_err(internal)?
        .is_none()
    {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let tz = scheduler::timezone(&app.pool).await.map_err(internal)?;
    match scheduler::format_preview(&query.schedule, tz, chrono::Utc::now(), 5) {
        Ok(times) => Ok(Json(PreviewJson {
            timezone: tz.name().to_string(),
            times,
        })
        .into_response()),
        Err(error) => Ok((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response()),
    }
}

struct ScheduleInfo {
    timezone: String,
    next_runs: Vec<String>,
    schedule_error: String,
}

async fn schedule_info(
    pool: &SqlitePool,
    schedule: Option<&str>,
) -> Result<ScheduleInfo, StatusCode> {
    let tz = scheduler::timezone(pool).await.map_err(internal)?;
    let timezone = tz.name().to_string();
    let Some(schedule) = schedule.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(ScheduleInfo {
            timezone,
            next_runs: Vec::new(),
            schedule_error: String::new(),
        });
    };
    match scheduler::format_preview(schedule, tz, chrono::Utc::now(), 5) {
        Ok(next_runs) => Ok(ScheduleInfo {
            timezone,
            next_runs,
            schedule_error: String::new(),
        }),
        Err(schedule_error) => Ok(ScheduleInfo {
            timezone,
            next_runs: Vec::new(),
            schedule_error,
        }),
    }
}

pub fn validate_password(password: &str) -> Result<(), &'static str> {
    if password.chars().count() < 12 || password.len() > 1024 {
        return Err("Password must be at least 12 characters and at most 1024 bytes.");
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String, String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

async fn hash_async(password: String) -> Result<String, StatusCode> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(internal)?
        .map_err(internal)
}

async fn settings_values(pool: &SqlitePool) -> Result<Settings, sqlx::Error> {
    let mut settings = Settings::default();
    for row in sqlx::query("SELECT key, value FROM settings WHERE key IN ('base_url','timezone','max_concurrent','max_log_mb','retention_days','ntfy_url','ntfy_topic','ntfy_token')").fetch_all(pool).await? {
        let key: String = row.try_get("key")?;
        let value: String = row.try_get("value")?;
        match key.as_str() {
            "base_url" => settings.base_url = value,
            "timezone" => settings.timezone = value,
            "max_concurrent" => settings.max_concurrent = value,
            "max_log_mb" => settings.max_log_mb = value,
            "retention_days" => settings.retention_days = value,
            "ntfy_url" => settings.ntfy_url = value,
            "ntfy_topic" => settings.ntfy_topic = value,
            "ntfy_token" => settings.ntfy_token_saved = !value.trim().is_empty(),
            _ => {}
        }
    }
    Ok(settings)
}

async fn write_settings(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    settings: &Settings,
) -> Result<(), sqlx::Error> {
    for (key, value) in [
        ("base_url", &settings.base_url),
        ("timezone", &settings.timezone),
        ("max_concurrent", &settings.max_concurrent),
        ("max_log_mb", &settings.max_log_mb),
        ("retention_days", &settings.retention_days),
    ] {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key).bind(value).execute(&mut **tx).await?;
    }
    Ok(())
}

async fn write_ntfy_settings(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    settings: &Settings,
) -> Result<(), sqlx::Error> {
    for (key, value) in [
        ("ntfy_url", &settings.ntfy_url),
        ("ntfy_topic", &settings.ntfy_topic),
    ] {
        if value.trim().is_empty() {
            sqlx::query("DELETE FROM settings WHERE key = ?")
                .bind(key)
                .execute(&mut **tx)
                .await?;
        } else {
            sqlx::query("INSERT INTO settings (key, value, is_secret) VALUES (?, ?, 0) ON CONFLICT(key) DO UPDATE SET value = excluded.value, is_secret = 0")
                .bind(key)
                .bind(value)
                .execute(&mut **tx)
                .await?;
        }
    }
    if settings.clear_ntfy_token.is_some() {
        sqlx::query("DELETE FROM settings WHERE key = 'ntfy_token'")
            .execute(&mut **tx)
            .await?;
    } else if !settings.ntfy_token.trim().is_empty() {
        sqlx::query("INSERT INTO settings (key, value, is_secret) VALUES ('ntfy_token', ?, 1) ON CONFLICT(key) DO UPDATE SET value = excluded.value, is_secret = 1")
            .bind(settings.ntfy_token.trim())
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn create_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    user: i64,
    expected_hash: Option<&str>,
) -> Result<Option<String>, StatusCode> {
    let token = random_token().map_err(internal)?;
    sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(db::now())
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
    let inserted = sqlx::query("INSERT INTO sessions (token_hash, user_id, expires_at) SELECT ?, id, ? FROM users WHERE id = ? AND (? IS NULL OR password_hash = ?)")
        .bind(digest(&token)).bind(db::now() + SESSION_SECONDS).bind(user)
        .bind(expected_hash).bind(expected_hash).execute(&mut **tx).await.map_err(internal)?;
    Ok((inserted.rows_affected() == 1).then_some(token))
}

async fn setup_page(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if has_user(&app.pool).await.map_err(internal)? {
        return Err(StatusCode::NOT_FOUND);
    }
    let settings = Settings::default();
    csrf_page(&app, &headers, |csrf| {
        render(SetupPage {
            csrf,
            error: "",
            code: "",
            username: "",
            settings: &settings,
        })
    })
    .await
}

async fn setup(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(mut form): Form<SetupForm>,
) -> WebResult {
    if has_user(&app.pool).await.map_err(internal)? {
        return Err(StatusCode::NOT_FOUND);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let ip = peer_ip(&headers, peer, app.trust_proxy);
    let _attempt = match allowed(&app, ip) {
        Ok(attempt) => attempt,
        Err(AttemptError::Blocked(seconds)) => {
            let error = format!("Too many attempts. Try again in {seconds} seconds.");
            return throttled(
                SetupPage {
                    csrf: &form.csrf,
                    error: &error,
                    code: &form.code,
                    username: &form.username,
                    settings: &form.settings,
                },
                seconds,
            );
        }
        Err(AttemptError::Busy) => return Err(StatusCode::TOO_MANY_REQUESTS),
    };
    if !valid_setup_code(&app, form.code.trim())? {
        failed(&app, ip)?;
        return render(SetupPage {
            csrf: &form.csrf,
            error: "The setup code is incorrect.",
            code: &form.code,
            username: &form.username,
            settings: &form.settings,
        });
    }
    let error = if form.username.trim().is_empty() || form.username.len() > 128 {
        Some("Enter a username of at most 128 bytes.".to_owned())
    } else if let Err(e) = validate_password(&form.password) {
        Some(e.to_owned())
    } else if form.password != form.confirm {
        Some("Passwords do not match.".to_owned())
    } else {
        validate_settings(&mut form.settings).err()
    };
    if let Some(error) = error {
        return render(SetupPage {
            csrf: &form.csrf,
            error: &error,
            code: &form.code,
            username: &form.username,
            settings: &form.settings,
        });
    }
    let _slot = app
        .hash_slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let hash = hash_async(form.password).await?;
    let previous = settings_values(&app.pool).await.map_err(internal)?;
    let mut tx = app.pool.begin().await.map_err(internal)?;
    let inserted = sqlx::query("INSERT INTO users (id, username, password_hash, created_at) SELECT 1, ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM users)")
        .bind(form.username.trim()).bind(hash).bind(db::now()).execute(&mut *tx).await.map_err(internal)?;
    if inserted.rows_affected() == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    write_settings(&mut tx, &form.settings)
        .await
        .map_err(internal)?;
    let token = create_session(&mut tx, 1, None)
        .await?
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    tx.commit().await.map_err(internal)?;
    if previous.timezone != form.settings.timezone {
        scheduler::recompute_all(&app.pool, chrono::Utc::now())
            .await
            .map_err(internal)?;
    }
    clear_failures(&app, ip)?;
    let secure = cookie_is_secure(Some(&form.settings.base_url), &headers, app.trust_proxy);
    add_cookie(
        Redirect::to("/").into_response(),
        &cookie_header(SESSION_COOKIE, &token, secure, Some(SESSION_SECONDS), "Lax"),
    )
}

async fn login_page(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if !has_user(&app.pool).await.map_err(internal)? {
        return Ok(Redirect::to("/setup").into_response());
    }
    if session_user(&app.pool, &headers)
        .await
        .map_err(internal)?
        .is_some()
    {
        return Ok(Redirect::to("/").into_response());
    }
    csrf_page(&app, &headers, |csrf| render(LoginPage { csrf, error: "" })).await
}

async fn login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> WebResult {
    if !has_user(&app.pool).await.map_err(internal)? {
        return Ok(Redirect::to("/setup").into_response());
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let ip = peer_ip(&headers, peer, app.trust_proxy);
    let _attempt = match allowed(&app, ip) {
        Ok(attempt) => attempt,
        Err(AttemptError::Blocked(seconds)) => {
            let error = format!("Too many attempts. Try again in {seconds} seconds.");
            return throttled(
                LoginPage {
                    csrf: &form.csrf,
                    error: &error,
                },
                seconds,
            );
        }
        Err(AttemptError::Busy) => return Err(StatusCode::TOO_MANY_REQUESTS),
    };
    let row = sqlx::query("SELECT id, username, password_hash FROM users LIMIT 1")
        .fetch_optional(&app.pool)
        .await
        .map_err(internal)?
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let user: i64 = row.get("id");
    let username: String = row.get("username");
    let hash: String = row.get("password_hash");
    let candidate = hash.clone();
    let password = form.password;
    let _slot = app
        .hash_slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let valid = tokio::task::spawn_blocking(move || {
        password.len() <= 1024
            && PasswordHash::new(&candidate).ok().is_some_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            })
    })
    .await
    .map_err(internal)?;
    if !valid || username != form.username {
        failed(&app, ip)?;
        return render(LoginPage {
            csrf: &form.csrf,
            error: "Incorrect username or password.",
        });
    }
    let mut tx = app.pool.begin().await.map_err(internal)?;
    let token = create_session(&mut tx, user, Some(&hash)).await?;
    let Some(token) = token else {
        failed(&app, ip)?;
        return render(LoginPage {
            csrf: &form.csrf,
            error: "Incorrect username or password.",
        });
    };
    tx.commit().await.map_err(internal)?;
    clear_failures(&app, ip)?;
    let settings = settings_values(&app.pool).await.map_err(internal)?;
    add_cookie(
        Redirect::to("/").into_response(),
        &cookie_header(
            SESSION_COOKIE,
            &token,
            cookie_is_secure(Some(&settings.base_url), &headers, app.trust_proxy),
            Some(SESSION_SECONDS),
            "Lax",
        ),
    )
}

async fn logout(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    check_csrf(&app, &headers, &form.csrf)?;
    if let Some(token) = cookie(&headers, SESSION_COOKIE) {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(digest(token))
            .execute(&app.pool)
            .await
            .map_err(internal)?;
    }
    let settings = settings_values(&app.pool).await.map_err(internal)?;
    add_cookie(
        Redirect::to("/login").into_response(),
        &cookie_header(
            SESSION_COOKIE,
            "",
            cookie_is_secure(Some(&settings.base_url), &headers, app.trust_proxy),
            Some(0),
            "Lax",
        ),
    )
}

#[derive(Deserialize, Default)]
struct SettingsQuery {
    #[serde(default)]
    imported: Option<String>,
}

async fn settings_page(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<SettingsQuery>,
) -> WebResult {
    if session_user(&app.pool, &headers)
        .await
        .map_err(internal)?
        .is_none()
    {
        return Ok(Redirect::to("/login").into_response());
    }
    let settings = settings_values(&app.pool).await.map_err(internal)?;
    let ssh_public_key = ssh::public_key(&app.data_dir).unwrap_or_default();
    let imported = query.imported.is_some();
    csrf_page(&app, &headers, |csrf| {
        render(SettingsPage {
            csrf,
            section: "settings",
            error: "",
            saved: false,
            imported,
            settings,
            ssh_public_key,
            notice: "",
        })
    })
    .await
}

async fn save_settings(
    State(app): State<App>,
    headers: HeaderMap,
    Form(mut form): Form<SettingsForm>,
) -> WebResult {
    if session_user(&app.pool, &headers)
        .await
        .map_err(internal)?
        .is_none()
    {
        return Ok(Redirect::to("/login").into_response());
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let previous = settings_values(&app.pool).await.map_err(internal)?;
    if let Err(error) = validate_settings(&mut form.settings) {
        form.settings.ntfy_token_saved = previous.ntfy_token_saved;
        let ssh_public_key = ssh::public_key(&app.data_dir).unwrap_or_default();
        return render(SettingsPage {
            csrf: &form.csrf,
            section: "settings",
            error: &error,
            saved: false,
            imported: false,
            settings: form.settings,
            ssh_public_key,
            notice: "",
        });
    }
    let token_saved = if form.settings.clear_ntfy_token.is_some() {
        false
    } else if !form.settings.ntfy_token.is_empty() {
        true
    } else {
        previous.ntfy_token_saved
    };
    let mut tx = app.pool.begin().await.map_err(internal)?;
    write_settings(&mut tx, &form.settings)
        .await
        .map_err(internal)?;
    write_ntfy_settings(&mut tx, &form.settings)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    if previous.timezone != form.settings.timezone {
        scheduler::recompute_all(&app.pool, chrono::Utc::now())
            .await
            .map_err(internal)?;
    }
    form.settings.ntfy_token.clear();
    form.settings.clear_ntfy_token = None;
    form.settings.ntfy_token_saved = token_saved;
    let ssh_public_key = ssh::public_key(&app.data_dir).unwrap_or_default();
    let response = render(SettingsPage {
        csrf: &form.csrf,
        section: "settings",
        error: "",
        saved: true,
        imported: false,
        settings: form.settings,
        ssh_public_key,
        notice: "",
    })?;
    refresh_session_cookie(&app, &headers, response).await
}

async fn test_notify(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let result = send_test_notification(&app).await;
    let (error, notice) = match result {
        Ok(()) => (String::new(), "Test notification sent.".to_string()),
        Err(e) => (e, String::new()),
    };
    let settings = settings_values(&app.pool).await.map_err(internal)?;
    let ssh_public_key = ssh::public_key(&app.data_dir).unwrap_or_default();
    csrf_page(&app, &headers, move |csrf| {
        render(SettingsPage {
            csrf,
            section: "settings",
            error: &error,
            saved: false,
            imported: false,
            settings,
            ssh_public_key,
            notice: &notice,
        })
    })
    .await
}

async fn send_test_notification(app: &App) -> Result<(), String> {
    let Some(ntfy) = notify::ntfy_from_settings(&app.pool).await? else {
        return Err("Configure an ntfy server URL and topic first.".into());
    };
    let base_url = notify::base_url(&app.pool).await?;
    let link =
        (!base_url.trim().is_empty()).then(|| format!("{}/", base_url.trim_end_matches('/')));
    let message = notify::Message {
        title: "tideci: test notification".into(),
        message: "This is a test notification from tideci.".into(),
        priority: notify::DEFAULT_PRIORITY,
        link,
    };
    tokio::task::spawn_blocking(move || ntfy.send(&message))
        .await
        .map_err(|e| e.to_string())?
}

async fn refresh_session_cookie(app: &App, headers: &HeaderMap, response: Response) -> WebResult {
    let token = cookie(headers, SESSION_COOKIE).ok_or(StatusCode::UNAUTHORIZED)?;
    let expiry = sqlx::query_scalar::<_, i64>(
        "SELECT expires_at FROM sessions WHERE token_hash = ? AND expires_at > ?",
    )
    .bind(digest(token))
    .bind(db::now())
    .fetch_optional(&app.pool)
    .await
    .map_err(internal)?;
    let Some(expiry) = expiry else {
        return Ok(Redirect::to("/login").into_response());
    };
    let settings = settings_values(&app.pool).await.map_err(internal)?;
    let secure = cookie_is_secure(Some(&settings.base_url), headers, app.trust_proxy);
    add_cookie(
        response,
        &cookie_header(
            SESSION_COOKIE,
            token,
            secure,
            Some(expiry - db::now()),
            "Lax",
        ),
    )
}

#[derive(Deserialize)]
struct ExportForm {
    csrf: String,
    passphrase: String,
}

async fn render_settings_message(
    app: &App,
    csrf: &str,
    error: &str,
    saved: bool,
    imported: bool,
) -> WebResult {
    let settings = settings_values(&app.pool).await.map_err(internal)?;
    let ssh_public_key = ssh::public_key(&app.data_dir).unwrap_or_default();
    render(SettingsPage {
        csrf,
        section: "settings",
        error,
        saved,
        imported,
        settings,
        ssh_public_key,
        notice: "",
    })
}

async fn export_settings(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<ExportForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    match export::export_toml(&app.pool, &form.passphrase).await {
        Ok(toml) => Ok((
            [
                (
                    header::CONTENT_TYPE,
                    "application/toml; charset=utf-8".to_owned(),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"tideci-export.toml\"".to_owned(),
                ),
            ],
            toml,
        )
            .into_response()),
        Err(error) => render_settings_message(&app, &form.csrf, &error, false, false).await,
    }
}

#[derive(Deserialize)]
struct ImportForm {
    csrf: String,
    passphrase: String,
    content: String,
}

fn session_digest(headers: &HeaderMap) -> String {
    cookie(headers, SESSION_COOKIE).map_or_else(String::new, digest)
}

async fn import_submit(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<ImportForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    match export::prepare(&app.pool, &form.content, &form.passphrase).await {
        Ok(prepared) => {
            let token = random_token().map_err(internal)?;
            let session = session_digest(&headers);
            let mut pending = app.pending_imports.lock().map_err(internal)?;
            let now = Instant::now();
            expire_pending_imports(&mut pending, now);
            pending.insert(
                token.clone(),
                PendingImport {
                    session,
                    expires: now + Duration::from_secs(600),
                    prepared,
                },
            );
            Ok(Redirect::to(&format!("/import/{token}")).into_response())
        }
        Err(error) => render_settings_message(&app, &form.csrf, &error, false, false).await,
    }
}

#[derive(Template)]
#[template(path = "import_preview.html")]
struct ImportPreviewPage {
    csrf: String,
    section: &'static str,
    token: String,
    folders_added: Vec<String>,
    jobs_added: Vec<String>,
    jobs_updated: Vec<String>,
    settings_changed: Vec<String>,
    secret_count: usize,
}

async fn import_preview(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let session = session_digest(&headers);
    let preview = {
        let mut pending = app.pending_imports.lock().map_err(internal)?;
        expire_pending_imports(&mut pending, Instant::now());
        let Some(item) = pending.get(&token).filter(|item| item.session == session) else {
            return Err(StatusCode::NOT_FOUND);
        };
        item.prepared.preview.clone()
    };
    csrf_page(&app, &headers, move |csrf| {
        render(ImportPreviewPage {
            csrf: csrf.to_owned(),
            section: "settings",
            token,
            folders_added: preview.folders_added,
            jobs_added: preview.jobs_added,
            jobs_updated: preview.jobs_updated,
            settings_changed: preview.settings_changed,
            secret_count: preview.secret_count,
        })
    })
    .await
}

async fn import_merge(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let session = session_digest(&headers);
    let prepared = {
        let mut pending = app.pending_imports.lock().map_err(internal)?;
        expire_pending_imports(&mut pending, Instant::now());
        match pending.get(&token) {
            Some(item) if item.session == session => {}
            _ => return Err(StatusCode::NOT_FOUND),
        }
        pending
            .remove(&token)
            .ok_or(StatusCode::NOT_FOUND)?
            .prepared
    };
    match export::apply(&app.pool, &app.data_dir, &prepared, chrono::Utc::now()).await {
        Ok(()) => {
            let response = Redirect::to("/settings?imported=1").into_response();
            refresh_session_cookie(&app, &headers, response).await
        }
        Err(error) => render_settings_message(&app, &form.csrf, &error, false, false).await,
    }
}

async fn import_cancel(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let session = session_digest(&headers);
    let mut pending = app.pending_imports.lock().map_err(internal)?;
    expire_pending_imports(&mut pending, Instant::now());
    if pending
        .get(&token)
        .is_some_and(|item| item.session == session)
    {
        pending.remove(&token);
    }
    Ok(Redirect::to("/settings").into_response())
}

// --- Jobs, folders and runs pages ---

fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn status_class(status: Option<&str>) -> &'static str {
    match status {
        Some("passed") => "passed",
        Some("running") => "running",
        Some("queued" | "skipped") => "queued",
        Some("failed" | "timed_out" | "config_error" | "interrupted") => "failed",
        _ => "muted",
    }
}

fn status_label(status: Option<&str>) -> String {
    match status {
        Some("passed") => "Passed".into(),
        Some("running") => "Running".into(),
        Some("queued") => "Queued".into(),
        Some("failed") => "Failed".into(),
        Some("timed_out") => "Timed out".into(),
        Some("cancelled") => "Cancelled".into(),
        Some("config_error") => "Config error".into(),
        Some("interrupted") => "Interrupted".into(),
        Some("skipped") => "Skipped".into(),
        _ => "Not run".into(),
    }
}

fn format_duration(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    } else if secs < 86_400 {
        let h = secs / 3600;
        let m = secs % 3600 / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        format!("{}d {}h", secs / 86_400, secs % 86_400 / 3600)
    }
}

fn when(ts: Option<i64>, now: i64) -> String {
    let Some(ts) = ts else {
        return "—".into();
    };
    let ago = (now - ts).max(0);
    if ago < 60 {
        "Just now".into()
    } else if ago < 3600 {
        format!("{} min ago", ago / 60)
    } else if ago < 86_400 {
        format!("{} h ago", ago / 3600)
    } else {
        utc_timestamp(ts as u64).chars().take(10).collect()
    }
}

fn short_commit(commit: Option<&str>) -> String {
    commit.map_or_else(|| "—".into(), |c| c.chars().take(8).collect())
}

fn folder_path(folders: &[FolderRow], id: i64) -> String {
    jobs::folder_path(folders, id)
}

fn folder_display(folders: &[FolderRow], selected: Option<i64>) -> String {
    match selected {
        Some(id) => folder_path(folders, id),
        None => "No folder (top level)".into(),
    }
}

fn tree_html(
    folders: &[FolderRow],
    jobs: &[JobRow],
    statuses: &BTreeMap<i64, String>,
    manage: bool,
) -> String {
    let mut out = String::from("<div class=\"panel\"><div class=\"tree\"><ul>");
    write_tree(&mut out, folders, jobs, statuses, None, manage);
    out.push_str("</ul></div></div>");
    if jobs.is_empty() && folders.is_empty() {
        return "<div class=\"panel empty\"><p>No jobs yet. Create your first job to get started.</p></div>".into();
    }
    out
}

fn write_tree(
    out: &mut String,
    folders: &[FolderRow],
    jobs: &[JobRow],
    statuses: &BTreeMap<i64, String>,
    parent: Option<i64>,
    manage: bool,
) {
    enum Entry<'a> {
        Folder(&'a FolderRow),
        Job(&'a JobRow),
    }
    let mut entries: Vec<(&str, Entry)> = Vec::new();
    for folder in folders.iter().filter(|f| f.parent_id == parent) {
        entries.push((&folder.name, Entry::Folder(folder)));
    }
    for job in jobs.iter().filter(|j| j.folder_id == parent) {
        entries.push((&job.name, Entry::Job(job)));
    }
    entries.sort_by_key(|(name, _)| name.to_lowercase());
    for (name, entry) in entries {
        match entry {
            Entry::Folder(folder) => {
                out.push_str("<li class=\"tree-folder\"><details open><summary>");
                out.push_str(&esc(name));
                out.push('/');
                if manage {
                    out.push_str(&format!(
                        " <a class=\"folder-manage\" href=\"/folders/{}\">Manage</a>",
                        folder.id
                    ));
                }
                out.push_str("</summary><ul>");
                write_tree(out, folders, jobs, statuses, Some(folder.id), manage);
                out.push_str("</ul></details></li>");
            }
            Entry::Job(job) => {
                let status = statuses.get(&job.id).map(String::as_str);
                out.push_str(&format!(
                    "<li><div class=\"tree-job\"><a href=\"/jobs/{}\">{}</a><span class=\"badge {}\">{}</span></div></li>",
                    job.id,
                    esc(name),
                    status_class(status),
                    status_label(status)
                ));
            }
        }
    }
}

fn picker_tree_html(folders: &[FolderRow], selected: Option<i64>) -> String {
    let mut out = String::from("<ul>");
    let none_checked = if selected.is_none() { " checked" } else { "" };
    out.push_str(&format!(
        "<li><label><input type=\"radio\" name=\"folder-choice\" value=\"\"{none_checked}> No folder <span class=\"minor\">Top level</span></label></li>"
    ));
    write_picker(&mut out, folders, None, selected);
    out.push_str("</ul>");
    out
}

fn write_picker(
    out: &mut String,
    folders: &[FolderRow],
    parent: Option<i64>,
    selected: Option<i64>,
) {
    let mut children: Vec<&FolderRow> = folders.iter().filter(|f| f.parent_id == parent).collect();
    children.sort_by_key(|f| f.name.to_lowercase());
    for folder in children {
        let checked = if selected == Some(folder.id) {
            " checked"
        } else {
            ""
        };
        out.push_str("<li class=\"picker-folder\"><label><input type=\"radio\" name=\"folder-choice\" value=\"");
        out.push_str(&folder.id.to_string());
        out.push('"');
        out.push_str(checked);
        out.push_str(" data-path=\"");
        out.push_str(&esc(&folder_path(folders, folder.id)));
        out.push_str("\">");
        out.push_str(&esc(&folder.name));
        out.push_str("/</label>");
        let has_children = folders.iter().any(|f| f.parent_id == Some(folder.id));
        if has_children {
            out.push_str("<details open><summary aria-label=\"Toggle folder\"></summary><ul>");
            write_picker(out, folders, Some(folder.id), selected);
            out.push_str("</ul></details>");
        }
        out.push_str("</li>");
    }
}

fn folder_options_html(
    folders: &[FolderRow],
    selected: Option<i64>,
    exclude: &BTreeSet<i64>,
) -> String {
    let mut list: Vec<(String, i64)> = folders
        .iter()
        .filter(|f| !exclude.contains(&f.id))
        .map(|f| (folder_path(folders, f.id), f.id))
        .collect();
    list.sort_by_key(|(path, _)| path.to_lowercase());
    let selected_attr = if selected.is_none() { " selected" } else { "" };
    let mut out = format!("<option value=\"\"{selected_attr}>Top level</option>");
    for (path, id) in list {
        let selected_attr = if selected == Some(id) {
            " selected"
        } else {
            ""
        };
        out.push_str(&format!(
            "<option value=\"{id}\"{selected_attr}>{}</option>",
            esc(&path)
        ));
    }
    out
}

async fn gate(app: &App, headers: &HeaderMap) -> Result<Option<Response>, StatusCode> {
    if !has_user(&app.pool).await.map_err(internal)? {
        return Ok(Some(Redirect::to("/setup").into_response()));
    }
    if session_user(&app.pool, headers)
        .await
        .map_err(internal)?
        .is_none()
    {
        return Ok(Some(Redirect::to("/login").into_response()));
    }
    Ok(None)
}

#[derive(Template)]
#[template(path = "overview.html")]
struct OverviewPage {
    csrf: String,
    section: &'static str,
    tree: String,
    job_count: String,
    active: Vec<ActiveView>,
    active_count: String,
}

#[derive(Template)]
#[template(path = "running.html")]
struct RunningPage {
    csrf: String,
    section: &'static str,
    running: Vec<ActiveView>,
    queued: Vec<ActiveView>,
    running_count: String,
    queued_count: String,
}

#[derive(Template)]
#[template(path = "jobs.html")]
struct JobsPage {
    csrf: String,
    section: &'static str,
    tree: String,
    job_count: String,
    folder_count: String,
}

#[derive(Clone)]
struct ActiveView {
    run_id: i64,
    job_id: i64,
    job_name: String,
    job_path: String,
    number: i64,
    status_class: &'static str,
    status_label: String,
    step: String,
    elapsed: String,
    since: i64,
    queued: bool,
}

async fn active_views(pool: &SqlitePool) -> Result<Vec<ActiveView>, StatusCode> {
    let folders = jobs::folders(pool).await.map_err(internal)?;
    let job_rows = jobs::jobs(pool).await.map_err(internal)?;
    let active = runs::active(pool).await.map_err(internal)?;
    let now = db::now();
    Ok(active
        .into_iter()
        .map(|run| {
            let path = job_rows
                .iter()
                .find(|j| j.id == run.job_id)
                .map(|job| match job.folder_id {
                    Some(folder) => format!("{}/{}", folder_path(&folders, folder), job.name),
                    None => job.name.clone(),
                })
                .unwrap_or_default();
            let queued = run.status == "queued";
            let since = run.started_at.unwrap_or(run.queued_at);
            let step = if queued {
                "Waiting to start".to_string()
            } else if let Some(step) = &run.current_step {
                format!("Step: {step}")
            } else {
                "Starting…".to_string()
            };
            ActiveView {
                run_id: run.id,
                job_id: run.job_id,
                job_name: run.job_name,
                job_path: path,
                number: run.number,
                status_class: status_class(Some(&run.status)),
                status_label: status_label(Some(&run.status)),
                step,
                elapsed: format_duration(now - since),
                since,
                queued,
            }
        })
        .collect())
}

async fn tree_and_counts(
    pool: &SqlitePool,
    manage: bool,
) -> Result<(String, usize, usize), StatusCode> {
    let folders = jobs::folders(pool).await.map_err(internal)?;
    let job_rows = jobs::jobs(pool).await.map_err(internal)?;
    let statuses = runs::latest_statuses(pool).await.map_err(internal)?;
    let tree = tree_html(&folders, &job_rows, &statuses, manage);
    Ok((tree, job_rows.len(), folders.len()))
}

async fn overview(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let (tree, jobs, _) = tree_and_counts(&app.pool, false).await?;
    let active = active_views(&app.pool).await?;
    let active_count = active.len().to_string();
    let job_count = match jobs {
        1 => "1 job".to_string(),
        n => format!("{n} jobs"),
    };
    csrf_page(&app, &headers, move |csrf| {
        render(OverviewPage {
            csrf: csrf.to_owned(),
            section: "overview",
            tree,
            job_count,
            active,
            active_count,
        })
    })
    .await
}

async fn running_page(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let active = active_views(&app.pool).await?;
    let (queued, running): (Vec<_>, Vec<_>) = active.into_iter().partition(|run| run.queued);
    let running_count = running.len().to_string();
    let queued_count = queued.len().to_string();
    csrf_page(&app, &headers, move |csrf| {
        render(RunningPage {
            csrf: csrf.to_owned(),
            section: "running",
            running,
            queued,
            running_count,
            queued_count,
        })
    })
    .await
}

async fn jobs_page(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let (tree, jobs, folders) = tree_and_counts(&app.pool, true).await?;
    let job_count = match jobs {
        1 => "1 job".to_string(),
        n => format!("{n} jobs"),
    };
    let folder_count = match folders {
        1 => "1 folder".to_string(),
        n => format!("{n} folders"),
    };
    csrf_page(&app, &headers, move |csrf| {
        render(JobsPage {
            csrf: csrf.to_owned(),
            section: "jobs",
            tree,
            job_count,
            folder_count,
        })
    })
    .await
}

#[derive(Template)]
#[template(path = "folder_form.html")]
struct FolderFormPage {
    csrf: String,
    section: &'static str,
    heading: String,
    form_action: String,
    delete_action: String,
    existing: bool,
    nonempty: bool,
    name: String,
    parent_options: String,
    error: String,
}

#[derive(Deserialize)]
struct FolderForm {
    csrf: String,
    name: String,
    parent_id: String,
}

async fn render_folder_form(
    app: &App,
    csrf: String,
    existing: Option<i64>,
    name: String,
    parent_id: Option<i64>,
    error: String,
) -> WebResult {
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let job_rows = jobs::jobs(&app.pool).await.map_err(internal)?;
    let mut exclude = BTreeSet::new();
    let nonempty = if let Some(id) = existing {
        if !folders.iter().any(|f| f.id == id) {
            return Err(StatusCode::NOT_FOUND);
        }
        let mut stack = vec![id];
        while let Some(current) = stack.pop() {
            exclude.insert(current);
            for child in folders.iter().filter(|f| f.parent_id == Some(current)) {
                stack.push(child.id);
            }
        }
        let children = folders.iter().filter(|f| f.parent_id == Some(id)).count()
            + job_rows.iter().filter(|j| j.folder_id == Some(id)).count();
        children > 0
    } else {
        false
    };
    let parent_options = folder_options_html(&folders, parent_id, &exclude);
    let (heading, form_action, delete_action) = match existing {
        Some(id) => (
            "Edit folder".to_string(),
            format!("/folders/{id}"),
            format!("/folders/{id}/delete"),
        ),
        None => (
            "New folder".to_string(),
            "/folders".to_string(),
            String::new(),
        ),
    };
    render(FolderFormPage {
        csrf,
        section: "jobs",
        heading,
        form_action,
        delete_action,
        existing: existing.is_some(),
        nonempty,
        name,
        parent_options,
        error,
    })
}

async fn new_folder_page(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let options = folder_options_html(&folders, None, &BTreeSet::new());
    csrf_page(&app, &headers, move |csrf| {
        render(FolderFormPage {
            csrf: csrf.to_owned(),
            section: "jobs",
            heading: "New folder".into(),
            form_action: "/folders".into(),
            delete_action: String::new(),
            existing: false,
            nonempty: false,
            name: String::new(),
            parent_options: options,
            error: String::new(),
        })
    })
    .await
}

async fn create_folder(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<FolderForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let parent_id = match parse_optional_id(&form.parent_id) {
        Ok(id) => id,
        Err(e) => {
            return render_folder_form(&app, form.csrf, None, form.name, None, e).await;
        }
    };
    match jobs::create_folder(&app.pool, parent_id, &form.name)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(_) => Ok(Redirect::to("/jobs").into_response()),
        Err(error) => render_folder_form(&app, form.csrf, None, form.name, parent_id, error).await,
    }
}

async fn folder_page(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(folder) = jobs::folder(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let job_rows = jobs::jobs(&app.pool).await.map_err(internal)?;
    let mut exclude = BTreeSet::new();
    let mut stack = vec![folder.id];
    while let Some(current) = stack.pop() {
        exclude.insert(current);
        for child in folders.iter().filter(|f| f.parent_id == Some(current)) {
            stack.push(child.id);
        }
    }
    let nonempty = folders.iter().any(|f| f.parent_id == Some(id))
        || job_rows.iter().any(|j| j.folder_id == Some(id));
    let options = folder_options_html(&folders, folder.parent_id, &exclude);
    csrf_page(&app, &headers, move |csrf| {
        render(FolderFormPage {
            csrf: csrf.to_owned(),
            section: "jobs",
            heading: "Edit folder".into(),
            form_action: format!("/folders/{id}"),
            delete_action: format!("/folders/{id}/delete"),
            existing: true,
            nonempty,
            name: folder.name,
            parent_options: options,
            error: String::new(),
        })
    })
    .await
}

async fn update_folder(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<FolderForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let parent_id = match parse_optional_id(&form.parent_id) {
        Ok(id) => id,
        Err(e) => {
            return render_folder_form(&app, form.csrf, Some(id), form.name, None, e).await;
        }
    };
    match jobs::update_folder(&app.pool, id, parent_id, &form.name)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(()) => Ok(Redirect::to("/jobs").into_response()),
        Err(error) => {
            render_folder_form(&app, form.csrf, Some(id), form.name, parent_id, error).await
        }
    }
}

async fn delete_folder(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    match jobs::delete_folder(&app.pool, id)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(()) => Ok(Redirect::to("/jobs").into_response()),
        Err(error) => {
            let Some(folder) = jobs::folder(&app.pool, id).await.map_err(internal)? else {
                return Err(StatusCode::NOT_FOUND);
            };
            render_folder_form(
                &app,
                form.csrf,
                Some(id),
                folder.name,
                folder.parent_id,
                error,
            )
            .await
        }
    }
}

fn parse_optional_id(value: &str) -> Result<Option<i64>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<i64>()
        .map(Some)
        .map_err(|_| "Choose a valid folder.".to_string())
}

#[derive(Template)]
#[template(path = "job_new.html")]
struct NewJobPage {
    csrf: String,
    section: &'static str,
    error: String,
    name: String,
    folder_id: String,
    folder_display: String,
    folder_picker: String,
    repo_url: String,
    branch: String,
    file_path: String,
}

#[derive(Deserialize)]
struct NewJobForm {
    csrf: String,
    name: String,
    folder_id: String,
    repo_url: String,
    branch: String,
    file_path: String,
}

async fn new_job_page(State(app): State<App>, headers: HeaderMap) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let picker = picker_tree_html(&folders, None);
    csrf_page(&app, &headers, move |csrf| {
        render(NewJobPage {
            csrf: csrf.to_owned(),
            section: "jobs",
            error: String::new(),
            name: String::new(),
            folder_id: String::new(),
            folder_display: "No folder (top level)".into(),
            folder_picker: picker,
            repo_url: String::new(),
            branch: "main".into(),
            file_path: "tide.lua".into(),
        })
    })
    .await
}

struct JobFormValues {
    name: String,
    folder_id: Option<i64>,
    repo_url: String,
    branch: String,
    file_path: String,
}

async fn render_new_job(
    app: &App,
    csrf: String,
    error: String,
    values: JobFormValues,
) -> WebResult {
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let picker = picker_tree_html(&folders, values.folder_id);
    render(NewJobPage {
        csrf,
        section: "jobs",
        error,
        name: values.name,
        folder_id: values
            .folder_id
            .map(|id| id.to_string())
            .unwrap_or_default(),
        folder_display: folder_display(&folders, values.folder_id),
        folder_picker: picker,
        repo_url: values.repo_url,
        branch: values.branch,
        file_path: values.file_path,
    })
}

async fn create_job(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<NewJobForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let folder_id = match parse_optional_id(&form.folder_id) {
        Ok(id) => id,
        Err(e) => {
            return render_new_job(
                &app,
                form.csrf,
                e,
                JobFormValues {
                    name: form.name,
                    folder_id: None,
                    repo_url: form.repo_url,
                    branch: form.branch,
                    file_path: form.file_path,
                },
            )
            .await;
        }
    };
    let repo_url = form.repo_url.trim().to_string();
    let branch = form.branch.trim().to_string();
    let file_path = form.file_path.trim().to_string();
    if repo_url.is_empty() || branch.is_empty() || file_path.is_empty() {
        return render_new_job(
            &app,
            form.csrf,
            "Enter a repository URL, branch, and job file path.".into(),
            JobFormValues {
                name: form.name,
                folder_id,
                repo_url: form.repo_url,
                branch: form.branch,
                file_path: form.file_path,
            },
        )
        .await;
    }
    let new_job = NewJob {
        repo_url,
        branch,
        file_path,
        timeout_secs: 1800,
        pinned_commit: None,
        queue_cap: None,
    };
    match jobs::create_job_in_folder(&app.pool, folder_id, &form.name, &new_job)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(id) => {
            let dir = app.data_dir.join("jobs").join(id.to_string());
            if let Err(e) = fs::create_dir_all(&dir) {
                eprintln!("cannot create job folder {}: {e}", dir.display());
            }
            Ok(Redirect::to(&format!("/jobs/{id}/config?created=1")).into_response())
        }
        Err(error) => {
            render_new_job(
                &app,
                form.csrf,
                error,
                JobFormValues {
                    name: form.name,
                    folder_id,
                    repo_url: form.repo_url,
                    branch: form.branch,
                    file_path: form.file_path,
                },
            )
            .await
        }
    }
}

#[derive(Template)]
#[template(path = "job.html")]
struct JobPage {
    csrf: String,
    section: &'static str,
    id: i64,
    name: String,
    path: String,
    file: String,
    branch: String,
    timeout: String,
    schedule: String,
    timezone: String,
    next_runs: Vec<String>,
    schedule_error: String,
    status_class: &'static str,
    status_label: String,
    runs: Vec<RunRowView>,
    run_count: String,
}

struct RunRowView {
    id: i64,
    number: i64,
    status_class: &'static str,
    status_label: String,
    trigger: String,
    commit: String,
    started: String,
    duration: String,
}

async fn job_page(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(job) = jobs::job(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let path = match job.folder_id {
        Some(folder) => format!("{} / {}", folder_path(&folders, folder), job.name),
        None => job.name.clone(),
    };
    let statuses = runs::latest_statuses(&app.pool).await.map_err(internal)?;
    let status = statuses.get(&id).map(String::as_str);
    let now = db::now();
    let mut run_rows = runs::list(&app.pool, id).await.map_err(internal)?;
    run_rows.reverse();
    let run_count = run_rows.len();
    let runs = run_rows
        .into_iter()
        .map(|run| {
            let started = run.started_at.or(Some(run.queued_at));
            let duration = match (run.started_at, run.finished_at) {
                (Some(start), Some(end)) => format_duration(end - start),
                (Some(start), None) => format_duration(now - start),
                _ => "—".into(),
            };
            RunRowView {
                id: run.id,
                number: run.number,
                status_class: status_class(Some(&run.status)),
                status_label: status_label(Some(&run.status)),
                trigger: run.trigger_type,
                commit: short_commit(run.commit_sha.as_deref()),
                started: when(started, now),
                duration,
            }
        })
        .collect();
    let schedule_info = schedule_info(&app.pool, job.schedule.as_deref()).await?;
    let page = JobPage {
        csrf: String::new(),
        section: "jobs",
        id,
        name: job.name.clone(),
        path,
        file: job.file_path.clone(),
        branch: job.branch.clone(),
        timeout: format_duration(job.timeout_secs),
        schedule: job.schedule.clone().unwrap_or_else(|| "Not set".into()),
        timezone: schedule_info.timezone,
        next_runs: schedule_info.next_runs,
        schedule_error: schedule_info.schedule_error,
        status_class: status_class(status),
        status_label: status_label(status),
        runs,
        run_count: match run_count {
            1 => "1 run".into(),
            n => format!("{n} runs"),
        },
    };
    csrf_page(&app, &headers, move |csrf| {
        let mut page = page;
        page.csrf = csrf.to_owned();
        render(page)
    })
    .await
}

#[derive(Template)]
#[template(path = "job_file.html")]
struct JobFilePage {
    csrf: String,
    section: &'static str,
    job_id: i64,
    job_name: String,
    file_path: String,
    has_file: bool,
    commit: String,
    commit_short: String,
    content_hash: String,
    fetched: String,
    content: String,
}

async fn job_file_page(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(job) = jobs::job(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let saved = jobs::saved_version(&app.pool, id, job.pinned_commit.as_deref())
        .await
        .map_err(internal)?;
    let page = JobFilePage {
        csrf: String::new(),
        section: "jobs",
        job_id: id,
        job_name: job.name,
        file_path: job.file_path,
        has_file: saved.is_some(),
        commit: saved
            .as_ref()
            .map(|v| v.commit_sha.clone())
            .unwrap_or_default(),
        commit_short: saved
            .as_ref()
            .map(|v| v.commit_sha.chars().take(8).collect())
            .unwrap_or_default(),
        content_hash: saved
            .as_ref()
            .map(|v| v.content_hash.chars().take(12).collect())
            .unwrap_or_default(),
        fetched: saved
            .as_ref()
            .map(|v| utc_timestamp(v.fetched_at as u64))
            .unwrap_or_default(),
        content: saved.map(|v| v.content).unwrap_or_default(),
    };
    csrf_page(&app, &headers, move |csrf| {
        let mut page = page;
        page.csrf = csrf.to_owned();
        render(page)
    })
    .await
}

#[derive(Template)]
#[template(path = "job_config.html")]
struct JobConfigPage {
    csrf: String,
    section: &'static str,
    notice: String,
    error: String,
    view: JobConfigView,
    folder_picker: String,
    folder_display: String,
}

struct JobConfigView {
    id: i64,
    name: String,
    path: String,
    folder_id: String,
    folder_display: String,
    folder_picker: String,
    repo_url: String,
    branch: String,
    file_path: String,
    timeout_secs: String,
    schedule: String,
    timezone: String,
    next_runs: Vec<String>,
    schedule_error: String,
    catch_up: bool,
    notify_on_failure: bool,
    pinned_commit: String,
    queue_cap: String,
    config_error: String,
    env: Vec<EnvView>,
    overrides: Vec<OverrideView>,
    run_count: i64,
    running: bool,
    status_class: &'static str,
    status_label: String,
}

struct VersionView {
    commit: String,
    short: String,
    fetched: String,
}

struct EnvView {
    key: String,
    input_value: String,
    input_type: &'static str,
    placeholder: &'static str,
    is_secret: bool,
}

struct OverrideView {
    name: String,
    input_value: String,
    input_type: &'static str,
    placeholder: &'static str,
    is_secret: bool,
    orphaned: bool,
}

#[derive(Deserialize, Default)]
struct ConfigQuery {
    created: Option<String>,
    saved: Option<String>,
    refreshed: Option<String>,
    wiped: Option<String>,
}

fn config_notice(query: &ConfigQuery) -> String {
    if query.created.is_some() {
        "Job created.".into()
    } else if query.saved.is_some() {
        "Settings saved.".into()
    } else if query.refreshed.is_some() {
        "Job file refreshed and validated.".into()
    } else if query.wiped.is_some() {
        "Workspace wiped.".into()
    } else {
        String::new()
    }
}

async fn load_config_view(app: &App, id: i64) -> Result<Option<JobConfigView>, StatusCode> {
    let Some(job) = jobs::job(&app.pool, id).await.map_err(internal)? else {
        return Ok(None);
    };
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let path = match job.folder_id {
        Some(folder) => format!("{} / {}", folder_path(&folders, folder), job.name),
        None => job.name.clone(),
    };
    let env_rows = jobs::env(&app.pool, id).await.map_err(internal)?;
    let override_rows = jobs::overrides(&app.pool, id).await.map_err(internal)?;
    let param_defs = jobs::param_defs(&app.pool, id).await.map_err(internal)?;
    let known: BTreeSet<String> = param_defs.iter().map(|p| p.name.clone()).collect();
    let run_count = runs::count_for_job(&app.pool, id).await.map_err(internal)?;
    let running = runs::running_count(&app.pool, id).await.map_err(internal)? > 0;
    let statuses = runs::latest_statuses(&app.pool).await.map_err(internal)?;
    let status = statuses.get(&id).map(String::as_str);
    let schedule_info = schedule_info(&app.pool, job.schedule.as_deref()).await?;
    Ok(Some(JobConfigView {
        id,
        name: job.name.clone(),
        path,
        folder_id: job.folder_id.map(|v| v.to_string()).unwrap_or_default(),
        folder_display: folder_display(&folders, job.folder_id),
        folder_picker: picker_tree_html(&folders, job.folder_id),
        repo_url: job.repo_url.clone(),
        branch: job.branch.clone(),
        file_path: job.file_path.clone(),
        timeout_secs: job.timeout_secs.to_string(),
        schedule: job.schedule.clone().unwrap_or_default(),
        timezone: schedule_info.timezone,
        next_runs: schedule_info.next_runs,
        schedule_error: schedule_info.schedule_error,
        catch_up: job.catch_up,
        notify_on_failure: job.notify_on_failure,
        pinned_commit: job.pinned_commit.clone().unwrap_or_default(),
        queue_cap: job.queue_cap.map(|v| v.to_string()).unwrap_or_default(),
        config_error: job.last_config_error.clone().unwrap_or_default(),
        env: env_rows
            .into_iter()
            .map(|row| EnvView {
                key: row.key,
                input_value: if row.is_secret {
                    String::new()
                } else {
                    row.value
                },
                input_type: if row.is_secret { "password" } else { "text" },
                placeholder: if row.is_secret {
                    "Leave blank to keep the saved value"
                } else {
                    ""
                },
                is_secret: row.is_secret,
            })
            .collect(),
        overrides: override_rows
            .into_iter()
            .map(|row| OverrideView {
                orphaned: !known.contains(&row.name),
                input_value: if row.is_secret {
                    String::new()
                } else {
                    row.value
                },
                input_type: if row.is_secret { "password" } else { "text" },
                placeholder: if row.is_secret {
                    "Leave blank to keep the saved value"
                } else {
                    ""
                },
                is_secret: row.is_secret,
                name: row.name,
            })
            .collect(),
        run_count,
        running,
        status_class: status_class(status),
        status_label: status_label(status),
    }))
}

async fn job_config_page(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Query(query): Query<ConfigQuery>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(view) = load_config_view(&app, id).await? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let notice = config_notice(&query);
    csrf_page(&app, &headers, move |csrf| {
        render(JobConfigPage {
            csrf: csrf.to_owned(),
            section: "jobs",
            notice,
            error: String::new(),
            folder_picker: view.folder_picker.clone(),
            folder_display: view.folder_display.clone(),
            view,
        })
    })
    .await
}

async fn render_config(
    app: &App,
    id: i64,
    csrf: String,
    notice: String,
    error: String,
) -> WebResult {
    let Some(view) = load_config_view(app, id).await? else {
        return Err(StatusCode::NOT_FOUND);
    };
    render(JobConfigPage {
        csrf,
        section: "jobs",
        notice,
        error,
        folder_picker: view.folder_picker.clone(),
        folder_display: view.folder_display.clone(),
        view,
    })
}

async fn render_config_schedule_error(
    app: &App,
    id: i64,
    csrf: String,
    error: String,
) -> WebResult {
    let Some(mut view) = load_config_view(app, id).await? else {
        return Err(StatusCode::NOT_FOUND);
    };
    view.schedule_error = error;
    render(JobConfigPage {
        csrf,
        section: "jobs",
        notice: String::new(),
        error: String::new(),
        folder_picker: view.folder_picker.clone(),
        folder_display: view.folder_display.clone(),
        view,
    })
}

#[derive(Deserialize)]
struct JobConfigForm {
    csrf: String,
    name: String,
    folder_id: String,
    repo_url: String,
    branch: String,
    file_path: String,
    timeout_secs: String,
    #[serde(default)]
    schedule: Option<String>,
    #[serde(default)]
    catch_up: Option<String>,
    #[serde(default)]
    notify_on_failure: Option<String>,
    #[serde(default)]
    pinned_commit: Option<String>,
    #[serde(default)]
    queue_cap: Option<String>,
}

async fn save_job(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<JobConfigForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let folder_id = match parse_optional_id(&form.folder_id) {
        Ok(id) => id,
        Err(e) => return render_config(&app, id, form.csrf, String::new(), e).await,
    };
    let timeout_secs = match form.timeout_secs.trim().parse::<i64>() {
        Ok(n) if (1..=5_256_000).contains(&n) => n,
        _ => {
            return render_config(
                &app,
                id,
                form.csrf,
                String::new(),
                "Timeout must be a whole number of seconds between 1 and 5256000.".into(),
            )
            .await;
        }
    };
    let queue_cap = match form.queue_cap.as_deref().map(str::trim).unwrap_or("") {
        "" => None,
        value => match value.parse::<i64>() {
            Ok(n) if n >= 1 => Some(n),
            _ => {
                return render_config(
                    &app,
                    id,
                    form.csrf,
                    String::new(),
                    "Queue cap must be a whole number of at least 1, or empty.".into(),
                )
                .await;
            }
        },
    };
    let repo_url = form.repo_url.trim().to_string();
    let branch = form.branch.trim().to_string();
    let file_path = form.file_path.trim().to_string();
    if repo_url.is_empty() || branch.is_empty() || file_path.is_empty() {
        return render_config(
            &app,
            id,
            form.csrf,
            String::new(),
            "Enter a repository URL, branch, and job file path.".into(),
        )
        .await;
    }
    let schedule = form
        .schedule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(value) = schedule.as_deref()
        && let Err(error) = scheduler::validate(value)
    {
        return render_config_schedule_error(&app, id, form.csrf, error).await;
    }
    let pinned = form
        .pinned_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let job = NewJob {
        repo_url,
        branch,
        file_path,
        timeout_secs,
        pinned_commit: pinned,
        queue_cap,
    };
    let options = jobs::JobOptions {
        schedule: schedule.as_deref(),
        catch_up: form.catch_up.is_some(),
        notify_on_failure: form.notify_on_failure.is_some(),
    };
    match jobs::update_job(&app.pool, id, folder_id, &form.name, &job, &options)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(()) => Ok(Redirect::to(&format!("/jobs/{id}/config?saved=1")).into_response()),
        Err(error) => render_config(&app, id, form.csrf, String::new(), error).await,
    }
}

async fn refresh_job(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let ctx = Context {
        pool: app.pool.clone(),
        handle: tokio::runtime::Handle::current(),
        data_dir: app.data_dir.clone(),
        logs: app.logs.clone(),
    };
    let result = tokio::task::spawn_blocking(move || lifecycle::refresh(&ctx, id)).await;
    match result {
        Ok(Ok(())) => Ok(Redirect::to(&format!("/jobs/{id}/config?refreshed=1")).into_response()),
        Ok(Err(_)) | Err(_) => Ok(Redirect::to(&format!("/jobs/{id}/config")).into_response()),
    }
}

async fn delete_job(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    match jobs::delete_job(&app.pool, id)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(()) => {
            let dir = app.data_dir.join("jobs").join(id.to_string());
            if let Err(e) = fs::remove_dir_all(&dir)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("cannot remove job folder {}: {e}", dir.display());
            }
            Ok(Redirect::to("/jobs").into_response())
        }
        Err(error) => render_config(&app, id, form.csrf, String::new(), error).await,
    }
}

async fn wipe_workspace(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<CsrfForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    if runs::running_count(&app.pool, id).await.map_err(internal)? > 0 {
        return render_config(
            &app,
            id,
            form.csrf,
            String::new(),
            "Stop the running job before wiping its workspace.".into(),
        )
        .await;
    }
    let workspace = app
        .data_dir
        .join("jobs")
        .join(id.to_string())
        .join("workspace");
    let result = (|| {
        if workspace.exists() {
            fs::remove_dir_all(&workspace)?;
        }
        fs::create_dir_all(&workspace)
    })();
    match result {
        Ok(()) => Ok(Redirect::to(&format!("/jobs/{id}/config?wiped=1")).into_response()),
        Err(e) => {
            render_config(
                &app,
                id,
                form.csrf,
                String::new(),
                format!("Cannot wipe the workspace: {e}"),
            )
            .await
        }
    }
}

#[derive(Deserialize)]
struct EnvForm {
    csrf: String,
    key: String,
    value: String,
    #[serde(default)]
    secret: Option<String>,
}

async fn save_env(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<EnvForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let key = form.key.trim();
    if key.is_empty() || key.contains('=') {
        return render_config(
            &app,
            id,
            form.csrf,
            String::new(),
            "Enter an env var name without `=`.".into(),
        )
        .await;
    }
    let existing = jobs::env(&app.pool, id).await.map_err(internal)?;
    let value = match existing.iter().find(|e| e.key == key) {
        Some(old) if form.value.is_empty() => old.value.clone(),
        _ => form.value,
    };
    let row = jobs::EnvRow {
        key: key.to_string(),
        value,
        is_secret: form.secret.is_some(),
    };
    match jobs::add_env(&app.pool, id, &row)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(()) => Ok(Redirect::to(&format!("/jobs/{id}/config?saved=1")).into_response()),
        Err(error) => render_config(&app, id, form.csrf, String::new(), error).await,
    }
}

#[derive(Deserialize)]
struct KeyForm {
    csrf: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    name: String,
}

async fn delete_env(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<KeyForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    jobs::remove_env(&app.pool, id, &form.key)
        .await
        .map_err(internal)?;
    Ok(Redirect::to(&format!("/jobs/{id}/config?saved=1")).into_response())
}

#[derive(Deserialize)]
struct OverrideForm {
    csrf: String,
    name: String,
    value: String,
    #[serde(default)]
    secret: Option<String>,
}

async fn save_override(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<OverrideForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    let name = form.name.trim();
    if name.is_empty() {
        return render_config(
            &app,
            id,
            form.csrf,
            String::new(),
            "Enter a param name.".into(),
        )
        .await;
    }
    let existing = jobs::overrides(&app.pool, id).await.map_err(internal)?;
    let value = match existing.iter().find(|o| o.name == name) {
        Some(old) if form.value.is_empty() => old.value.clone(),
        _ => form.value,
    };
    let row = jobs::OverrideRow {
        name: name.to_string(),
        value,
        is_secret: form.secret.is_some(),
    };
    match jobs::add_override(&app.pool, id, &row)
        .await
        .map_err(|e| e.to_string())
    {
        Ok(()) => Ok(Redirect::to(&format!("/jobs/{id}/config?saved=1")).into_response()),
        Err(error) => render_config(&app, id, form.csrf, String::new(), error).await,
    }
}

async fn delete_override(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<KeyForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    jobs::remove_override(&app.pool, id, &form.name)
        .await
        .map_err(internal)?;
    Ok(Redirect::to(&format!("/jobs/{id}/config?saved=1")).into_response())
}

#[derive(Template)]
#[template(path = "job_run.html")]
struct RunJobPage {
    csrf: String,
    section: &'static str,
    job_id: i64,
    job_name: String,
    path: String,
    params: Vec<ParamView>,
    versions: Vec<VersionView>,
}

struct ParamView {
    name: String,
    value: String,
    placeholder: &'static str,
    input_type: &'static str,
    secret: bool,
    required: bool,
}

async fn run_job_page(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(job) = jobs::job(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let folders = jobs::folders(&app.pool).await.map_err(internal)?;
    let path = match job.folder_id {
        Some(folder) => format!("{} / {}", folder_path(&folders, folder), job.name),
        None => job.name.clone(),
    };
    let defs = jobs::param_defs(&app.pool, id).await.map_err(internal)?;
    let overrides = jobs::overrides(&app.pool, id).await.map_err(internal)?;
    let mut versions = jobs::versions(&app.pool, id).await.map_err(internal)?;
    versions.reverse();
    let params = defs
        .into_iter()
        .map(|def| {
            let saved = overrides.iter().find(|o| o.name == def.name);
            let secret = saved.is_some_and(|o| o.is_secret);
            let value = if secret {
                String::new()
            } else {
                saved
                    .map(|o| o.value.clone())
                    .or_else(|| def.default_value.clone())
                    .unwrap_or_default()
            };
            let required = def.default_value.is_none() && saved.is_none();
            let placeholder = if secret && saved.is_some() {
                "Saved secret; leave blank to keep it"
            } else if required {
                "Required"
            } else {
                ""
            };
            ParamView {
                name: def.name,
                value,
                placeholder,
                input_type: if secret { "password" } else { "text" },
                secret,
                required,
            }
        })
        .collect();
    let version_views = versions
        .into_iter()
        .map(|v| VersionView {
            short: v.commit_sha.chars().take(8).collect(),
            commit: v.commit_sha,
            fetched: utc_timestamp(v.fetched_at as u64)
                .chars()
                .take(10)
                .collect(),
        })
        .collect();
    csrf_page(&app, &headers, move |csrf| {
        render(RunJobPage {
            csrf: csrf.to_owned(),
            section: "jobs",
            job_id: id,
            job_name: job.name,
            path,
            params,
            versions: version_views,
        })
    })
    .await
}

async fn enqueue_run(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<HashMap<String, String>>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let csrf = form.get("csrf").ok_or(StatusCode::FORBIDDEN)?;
    check_csrf(&app, &headers, csrf)?;
    if jobs::job(&app.pool, id).await.map_err(internal)?.is_none() {
        return Err(StatusCode::NOT_FOUND);
    }
    let overrides = jobs::overrides(&app.pool, id).await.map_err(internal)?;
    let defs = jobs::param_defs(&app.pool, id).await.map_err(internal)?;
    let mut params = BTreeMap::new();
    for (key, value) in &form {
        let Some(name) = key.strip_prefix("param:") else {
            continue;
        };
        let secret = overrides.iter().any(|o| o.name == name && o.is_secret);
        let required_no_override = defs
            .iter()
            .any(|d| d.name == name && d.default_value.is_none())
            && !overrides.iter().any(|o| o.name == name);
        if (secret || required_no_override) && value.is_empty() {
            continue;
        }
        params.insert(name.to_string(), value.clone());
    }
    let version = form
        .get("version")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let request = runs::Request { version, params };
    let (run_id, _) = runs::enqueue(&app.pool, id, &request)
        .await
        .map_err(internal)?;
    Ok(Redirect::to(&format!("/runs/{run_id}")).into_response())
}

#[derive(Template)]
#[template(path = "run.html")]
struct RunPage {
    csrf: String,
    section: &'static str,
    id: i64,
    job_id: i64,
    job_name: String,
    number: i64,
    status_class: &'static str,
    status_label: String,
    started: String,
    elapsed: String,
    active: bool,
    since: i64,
    last_line: u64,
    can_cancel: bool,
    cancelling: bool,
    trigger: String,
    log: String,
    steps: Vec<StepView>,
    params: Vec<runs::ParamRow>,
    error: String,
    warning: String,
    failed_step: String,
    commit: String,
}

struct StepView {
    index: String,
    name: String,
    status_class: &'static str,
    status_label: String,
    duration: String,
}

fn make_step_views(steps: Vec<runs::StepRow>, now: i64) -> Vec<StepView> {
    steps
        .into_iter()
        .map(|step| StepView {
            index: (step.idx + 1).to_string(),
            name: step.name,
            status_class: status_class(Some(&step.status)),
            status_label: status_label(Some(&step.status)),
            duration: match (step.started_at, step.finished_at) {
                (Some(start), Some(end)) => format_duration(end - start),
                (Some(start), None) => format_duration(now - start),
                _ => "—".into(),
            },
        })
        .collect()
}

async fn run_page(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(run) = runs::detail(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let now = db::now();
    let steps = runs::steps(&app.pool, id).await.map_err(internal)?;
    let params = runs::params(&app.pool, id).await.map_err(internal)?;
    let log_path = app
        .data_dir
        .join("jobs")
        .join(run.job_id.to_string())
        .join("runs")
        .join(format!("{}.log", run.number));
    let log = logs::read_text(&log_path);
    let active = run.status == "queued" || run.status == "running";
    let can_cancel = active && !run.cancel_requested;
    let started = run
        .started_at
        .map(|ts| utc_timestamp(ts as u64))
        .unwrap_or_else(|| "Not started yet".into());
    let elapsed = match (run.started_at, run.finished_at) {
        (Some(start), Some(end)) => format_duration(end - start),
        (Some(start), None) => format_duration(now - start),
        _ => "—".into(),
    };
    let step_views = make_step_views(steps, now);
    let last_line = logs::parse_lines(&log).last().map_or(0, |line| line.number);
    let since = run.started_at.unwrap_or(0);
    let page = RunPage {
        csrf: String::new(),
        section: "running",
        id: run.id,
        job_id: run.job_id,
        job_name: run.job_name,
        number: run.number,
        status_class: status_class(Some(&run.status)),
        status_label: status_label(Some(&run.status)),
        started,
        elapsed,
        active,
        since,
        last_line,
        can_cancel,
        cancelling: active && run.cancel_requested,
        trigger: run.trigger_type,
        log,
        steps: step_views,
        params,
        error: run.error.unwrap_or_default(),
        warning: run.fetch_warning.unwrap_or_default(),
        failed_step: run.failed_step.unwrap_or_default(),
        commit: short_commit(run.commit_sha.as_deref()),
    };
    csrf_page(&app, &headers, move |csrf| {
        let mut page = page;
        page.csrf = csrf.to_owned();
        render(page)
    })
    .await
}

async fn run_state(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(run) = runs::detail(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let now = db::now();
    let steps = make_step_views(runs::steps(&app.pool, id).await.map_err(internal)?, now);
    let active = run.status == "queued" || run.status == "running";
    let elapsed = match (run.started_at, run.finished_at) {
        (Some(start), Some(end)) => format_duration(end - start),
        (Some(start), None) => format_duration(now - start),
        _ => "—".into(),
    };
    let steps: Vec<_> = steps
        .into_iter()
        .map(|step| {
            serde_json::json!({
                "index": step.index,
                "name": step.name,
                "status_class": step.status_class,
                "status_label": step.status_label,
                "duration": step.duration,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "active": active,
        "status": run.status,
        "status_class": status_class(Some(&run.status)),
        "status_label": status_label(Some(&run.status)),
        "elapsed": elapsed,
        "started": run.started_at.map(|ts| utc_timestamp(ts as u64)),
        "since": run.started_at,
        "can_cancel": active && !run.cancel_requested,
        "cancelling": active && run.cancel_requested,
        "steps": steps,
    }))
    .into_response())
}

#[derive(Deserialize, Default)]
struct StreamQuery {
    after: Option<u64>,
}

fn line_event(line: &LogLine) -> SseEvent {
    let data = serde_json::json!({
        "number": line.number,
        "text": line.text,
    });
    SseEvent::default()
        .event("line")
        .id(line.number.to_string())
        .data(data.to_string())
}

/// Sends log entries with a number above `last`, updating `last`. Reads complete lines one at a
/// time on a blocking thread so large logs and mid-write reads stay bounded. Returns false if the
/// client disconnected.
async fn send_file_lines(
    path: &std::path::Path,
    tx: &mpsc::Sender<Result<SseEvent, Infallible>>,
    last: &mut u64,
) -> bool {
    let path = path.to_path_buf();
    let tx = tx.clone();
    let start = *last;
    match tokio::task::spawn_blocking(move || {
        let mut last = start;
        let Ok(file) = fs::File::open(&path) else {
            return (true, last);
        };
        let mut reader = BufReader::new(file);
        let mut buf = String::new();
        let mut pending: Option<LogLine> = None;
        let mut ok = true;
        loop {
            buf.clear();
            match reader.read_line(&mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    let Some(raw) = buf.strip_suffix('\n') else {
                        break;
                    };
                    let raw = raw.strip_suffix('\r').unwrap_or(raw);
                    match logs::parse_line(raw) {
                        Some(line) => {
                            if let Some(prev) = pending.replace(line)
                                && prev.number > last
                            {
                                if tx.blocking_send(Ok(line_event(&prev))).is_err() {
                                    ok = false;
                                    break;
                                }
                                last = prev.number;
                            }
                        }
                        None => {
                            if let Some(prev) = pending.as_mut() {
                                prev.text.push('\n');
                                prev.text.push_str(raw);
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if ok
            && let Some(prev) = pending
            && prev.number > last
        {
            if tx.blocking_send(Ok(line_event(&prev))).is_err() {
                ok = false;
            } else {
                last = prev.number;
            }
        }
        (ok, last)
    })
    .await
    {
        Ok((ok, new_last)) => {
            *last = new_last;
            ok
        }
        Err(_) => false,
    }
}

async fn run_stream(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Query(query): Query<StreamQuery>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    let Some(run) = runs::detail(&app.pool, id).await.map_err(internal)? else {
        return Err(StatusCode::NOT_FOUND);
    };
    let header_after = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let after = query.after.unwrap_or(0).max(header_after);
    let path = app
        .data_dir
        .join("jobs")
        .join(run.job_id.to_string())
        .join("runs")
        .join(format!("{}.log", run.number));
    let active = run.status == "queued" || run.status == "running";
    let (tx, rx) = mpsc::channel::<Result<SseEvent, Infallible>>(512);
    if !active {
        tokio::spawn(async move {
            let mut last = after;
            if send_file_lines(&path, &tx, &mut last).await {
                let _ = tx
                    .send(Ok(SseEvent::default().event("end").data("end")))
                    .await;
            }
        });
    } else {
        let mut live = app.logs.subscribe(id);
        let pool = app.pool.clone();
        let registry = app.logs.clone();
        tokio::spawn(async move {
            let mut last = after;
            if send_file_lines(&path, &tx, &mut last).await {
                let mut tick = tokio::time::interval(Duration::from_millis(400));
                loop {
                    tokio::select! {
                        _ = tx.closed() => break,
                        event = live.recv() => match event {
                            Ok(logs::Event::Line(line)) => {
                                if line.number > last {
                                    if tx.send(Ok(line_event(&line))).await.is_err() {
                                        break;
                                    }
                                    last = line.number;
                                }
                            }
                            Ok(logs::Event::End) => {
                                if send_file_lines(&path, &tx, &mut last).await {
                                    let _ = tx
                                        .send(Ok(SseEvent::default().event("end").data("end")))
                                        .await;
                                }
                                break;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                if !send_file_lines(&path, &tx, &mut last).await {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                if send_file_lines(&path, &tx, &mut last).await {
                                    let _ = tx
                                        .send(Ok(SseEvent::default().event("end").data("end")))
                                        .await;
                                }
                                break;
                            }
                        },
                        _ = tick.tick() => {
                            let status = runs::status(&pool, id).await.ok().flatten();
                            match status.as_deref() {
                                Some("queued" | "running") => {}
                                Some(_) => {
                                    if send_file_lines(&path, &tx, &mut last).await {
                                        let _ = tx
                                            .send(Ok(SseEvent::default().event("end").data("end")))
                                            .await;
                                    }
                                    break;
                                }
                                None => break,
                            }
                        }
                    }
                }
            }
            let status = runs::status(&pool, id).await.ok().flatten();
            if !matches!(status.as_deref(), Some("queued" | "running")) {
                registry.end(id);
            }
        });
    }
    let stream = ReceiverStream::new(rx);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

#[derive(Deserialize)]
struct CancelForm {
    csrf: String,
    #[serde(default)]
    next: Option<String>,
}

fn safe_next(next: Option<&str>, fallback: &str) -> String {
    match next {
        Some(value)
            if value.starts_with('/')
                && !value.starts_with("//")
                && !value.contains('\\')
                && !value.chars().any(char::is_control) =>
        {
            value.to_string()
        }
        _ => fallback.to_string(),
    }
}

async fn cancel_run(
    State(app): State<App>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<CancelForm>,
) -> WebResult {
    if let Some(redirect) = gate(&app, &headers).await? {
        return Ok(redirect);
    }
    check_csrf(&app, &headers, &form.csrf)?;
    runs::request_cancel(&app.pool, id)
        .await
        .map_err(internal)?;
    let next = safe_next(form.next.as_deref(), "/running");
    Ok(Redirect::to(&next).into_response())
}

async fn security_headers(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn setup_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../templates/setup.js"),
    )
}

async fn app_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../templates/app.js"),
    )
}

async fn favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
        include_str!("../templates/favicon.svg"),
    )
}

async fn style() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../templates/style.css"),
    )
}
