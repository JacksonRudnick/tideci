//! Notifications (design §9): the notifier trait, ntfy through curl, and settings validation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use sqlx::{Row, SqlitePool};

pub const DEFAULT_PRIORITY: u8 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub title: String,
    pub message: String,
    pub priority: u8,
    pub link: Option<String>,
}

pub trait Notifier {
    fn send(&self, message: &Message) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ntfy {
    server: String,
    topic: String,
    token: Option<String>,
}

impl Ntfy {
    pub fn new(server: impl Into<String>, topic: impl Into<String>, token: Option<String>) -> Self {
        Self {
            server: server.into(),
            topic: topic.into(),
            token,
        }
    }
}

impl Notifier for Ntfy {
    fn send(&self, message: &Message) -> Result<(), String> {
        let config = self.token.as_deref().map(token_config).transpose()?;
        let url = format!("{}/{}", self.server.trim_end_matches('/'), self.topic);
        let mut command = Command::new("curl");
        command.args([
            "--silent",
            "--show-error",
            "--fail-with-body",
            "--max-time",
            "10",
            "--proto",
            "=http,https",
        ]);
        command
            .arg("-H")
            .arg(format!("Title: {}", one_line(&message.title)));
        command
            .arg("-H")
            .arg(format!("Priority: {}", message.priority));
        command.arg("-H").arg("Expect:");
        if let Some(link) = &message.link {
            command.arg("-H").arg(format!("Click: {}", one_line(link)));
        }
        if let Some(config) = &config {
            command.arg("--config").arg(&config.0);
        }
        command
            .arg("--data-binary")
            .arg("@-")
            .arg(&url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot run curl: {e}"))?;
        if let Some(mut stdin) = child.stdin.take()
            && let Err(e) = stdin.write_all(message.message.as_bytes())
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("cannot send to ntfy: {e}"));
        }
        let output = child
            .wait_with_output()
            .map_err(|e| format!("cannot finish curl: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            output.status.to_string()
        };
        Err(format!("ntfy request failed: {detail}"))
    }
}

static TEMP: AtomicU64 = AtomicU64::new(0);

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Writes the token header to a private temp file, so the token never appears in `ps`.
fn token_config(token: &str) -> Result<TempFile, String> {
    if token.chars().any(char::is_control) {
        return Err("The ntfy token cannot contain control characters.".into());
    }
    let path = std::env::temp_dir().join(format!(
        "tide-ntfy-{}-{}.conf",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("cannot write the ntfy token file: {e}"))?;
    let temp = TempFile(path);
    let escaped = token.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(file, "header = \"Authorization: Bearer {escaped}\"")
        .map_err(|e| format!("cannot write the ntfy token file: {e}"))?;
    Ok(temp)
}

fn one_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

pub fn validate_settings(server: &str, topic: &str) -> Result<(String, String), String> {
    let server = server.trim();
    let topic = topic.trim();
    if server.is_empty() && topic.is_empty() {
        return Ok((String::new(), String::new()));
    }
    if server.is_empty() || topic.is_empty() {
        return Err("Enter both an ntfy server URL and topic, or leave both empty.".into());
    }
    let url = url::Url::parse(server)
        .map_err(|_| "Enter a valid ntfy server URL, such as https://ntfy.sh.".to_string())?;
    if url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || !matches!(url.scheme(), "http" | "https")
    {
        return Err(
            "Enter an ntfy server URL with http or https, and no credentials, query, or fragment."
                .into(),
        );
    }
    if topic.len() > 64
        || !topic
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "Enter an ntfy topic of up to 64 letters, numbers, dashes, or underscores.".into(),
        );
    }
    Ok((
        url.to_string().trim_end_matches('/').to_owned(),
        topic.to_owned(),
    ))
}

pub fn validate_token(token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.chars().any(char::is_control) {
        return Err("The ntfy token cannot contain control characters.".into());
    }
    Ok(token.to_owned())
}

/// The saved ntfy configuration, or `None` when the URL or topic is empty.
pub async fn ntfy_from_settings(pool: &SqlitePool) -> Result<Option<Ntfy>, String> {
    let rows = sqlx::query(
        "SELECT key, value FROM settings WHERE key IN ('ntfy_url','ntfy_topic','ntfy_token')",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut url = String::new();
    let mut topic = String::new();
    let mut token = String::new();
    for row in rows {
        let key: String = row.try_get("key").map_err(|e| e.to_string())?;
        let value: String = row.try_get("value").map_err(|e| e.to_string())?;
        match key.as_str() {
            "ntfy_url" => url = value,
            "ntfy_topic" => topic = value,
            "ntfy_token" => token = value,
            _ => {}
        }
    }
    if url.trim().is_empty() || topic.trim().is_empty() {
        return Ok(None);
    }
    let (server, topic) = validate_settings(&url, &topic)?;
    let token = validate_token(&token)?;
    Ok(Some(Ntfy::new(
        server,
        topic,
        (!token.is_empty()).then_some(token),
    )))
}

pub async fn base_url(pool: &SqlitePool) -> Result<String, String> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'base_url'")
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
    Ok(value.unwrap_or_default())
}

pub struct Failure<'a> {
    pub path: &'a str,
    pub run_number: i64,
    pub run_id: i64,
    pub status: &'a str,
    pub failed_step: Option<&'a str>,
    pub error: Option<&'a str>,
    pub log_tail: &'a [String],
    pub base_url: &'a str,
}

const MAX_LINE_CHARS: usize = 300;
const MAX_ERROR_CHARS: usize = 500;
const MAX_MESSAGE_BYTES: usize = 3800;

fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        out.push_str("...");
    }
    out
}

pub fn failure_message(failure: Failure<'_>) -> Message {
    let Failure {
        path,
        run_number,
        run_id,
        status,
        failed_step,
        error,
        log_tail,
        base_url,
    } = failure;
    let link = (!base_url.trim().is_empty())
        .then(|| format!("{}/runs/{run_id}", base_url.trim_end_matches('/')));
    let link_block = link
        .as_ref()
        .map(|link| format!("\n\n{link}"))
        .unwrap_or_default();
    let mut body = vec![
        format!("Job: {path}"),
        format!("Run: #{run_number}"),
        format!("Status: {status}"),
    ];
    if let Some(step) = failed_step.filter(|s| !s.is_empty()) {
        body.push(format!(
            "Failed step: {}",
            truncate_chars(step, MAX_LINE_CHARS)
        ));
    }
    if let Some(error) = error.filter(|s| !s.is_empty()) {
        body.push(format!("Error: {}", truncate_chars(error, MAX_ERROR_CHARS)));
    }
    if !log_tail.is_empty() {
        let base_bytes: usize = body.iter().map(|line| line.len() + 1).sum::<usize>()
            + "Last log lines:".len()
            + 1
            + link_block.len();
        let mut used = base_bytes;
        let mut lines = Vec::new();
        for raw in log_tail {
            let line = truncate_chars(raw, MAX_LINE_CHARS);
            if used + line.len() + 1 > MAX_MESSAGE_BYTES {
                break;
            }
            used += line.len() + 1;
            lines.push(line);
        }
        if !lines.is_empty() {
            body.push("Last log lines:".into());
            body.extend(lines);
        }
    }
    let mut message = body.join("\n");
    message.push_str(&link_block);
    if message.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while end > 0 && !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        message.push_str("...");
    }
    Message {
        title: format!("tideci: {path} {status}"),
        message,
        priority: DEFAULT_PRIORITY,
        link,
    }
}

pub fn mask_message(message: Message, mask: impl Fn(&str) -> String) -> Message {
    Message {
        title: mask(&message.title),
        message: mask(&message.message),
        priority: message.priority,
        link: message.link.as_deref().map(mask),
    }
}

/// Only these run outcomes alert (design §9).
pub fn is_failure_status(status: &str) -> bool {
    matches!(status, "failed" | "timed_out" | "config_error")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn fake_server(status: &'static str) -> (String, Arc<Mutex<String>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("localhost:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_clone = Arc::clone(&seen);
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&request);
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let headers = &text[..head_end];
                    if headers.contains("Transfer-Encoding: chunked") {
                        if text[head_end + 4..].contains("\r\n0\r\n\r\n") {
                            break;
                        }
                    } else if let Some(length) = headers.lines().find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(str::to_owned)
                    }) {
                        let length: usize = length.trim().parse().unwrap_or(0);
                        if request.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
            }
            *seen_clone.lock().unwrap() = String::from_utf8_lossy(&request).into_owned();
            let response =
                format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{address}"), seen, handle)
    }

    #[test]
    fn validation_accepts_http_and_https_and_rejects_bad_input() {
        assert_eq!(
            validate_settings("", "").unwrap(),
            (String::new(), String::new())
        );
        assert!(validate_settings("https://ntfy.sh/", "tideci-alerts").is_ok());
        assert!(validate_settings("http://ntfy.local:8080", "tideci_alerts").is_ok());
        assert!(validate_settings("https://ntfy.sh", "").is_err());
        assert!(validate_settings("", "tideci-alerts").is_err());
        assert!(validate_settings("ftp://ntfy.sh", "tideci-alerts").is_err());
        assert!(validate_settings("https://ntfy.sh", "bad/topic").is_err());
        assert!(validate_settings("https://user:pw@ntfy.sh", "tideci-alerts").is_err());
    }

    #[test]
    fn ntfy_sends_headers_body_and_token_through_curl() {
        let (url, seen, handle) = fake_server("200 OK");
        let ntfy = Ntfy::new(&url, "tideci-alerts", Some("secret-token".into()));
        let message = Message {
            title: "tideci: build failed".into(),
            message: "the body".into(),
            priority: 3,
            link: Some("https://tide.example.com/runs/7".into()),
        };
        ntfy.send(&message).unwrap();
        handle.join().unwrap();
        let request = seen.lock().unwrap().clone();
        assert!(
            request.starts_with("POST /tideci-alerts HTTP/1.1"),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("title: tideci: build failed")
        );
        assert!(request.contains("Priority: 3"));
        assert!(request.contains("Click: https://tide.example.com/runs/7"));
        assert!(request.contains("Authorization: Bearer secret-token"));
        assert!(request.ends_with("the body"), "{request}");
    }

    #[test]
    fn token_and_header_values_are_escaped_and_cleaned() {
        assert!(validate_token("bad\ntoken").is_err());
        assert_eq!(validate_token("  token  ").unwrap(), "token");
        assert_eq!(one_line("a\r\nb\nc"), "a  b c");

        let (url, seen, handle) = fake_server("200 OK");
        let ntfy = Ntfy::new(&url, "tideci-alerts", Some("a\"b\\c".into()));
        ntfy.send(&Message {
            title: "line1\r\nX-Injected: 1".into(),
            message: "body".into(),
            priority: 3,
            link: None,
        })
        .unwrap();
        handle.join().unwrap();
        let request = seen.lock().unwrap().clone();
        assert!(request.contains("Title: line1  X-Injected: 1"), "{request}");
        assert!(!request.contains("\r\nX-Injected:"), "{request}");
        assert!(
            request.contains("Authorization: Bearer a\"b\\c"),
            "{request}"
        );
    }

    #[test]
    fn failure_messages_stay_within_ntfy_inline_size_and_keep_the_link() {
        let tail: Vec<String> = (0..10)
            .map(|i| format!("{i} {}", "x".repeat(1000)))
            .collect();
        let message = failure_message(Failure {
            path: "sites / game",
            run_number: 2,
            run_id: 9,
            status: "failed",
            failed_step: Some("build"),
            error: Some(&"e".repeat(1000)),
            log_tail: &tail,
            base_url: "https://tide.example.com",
        });
        assert!(
            message.message.len() <= MAX_MESSAGE_BYTES + 3,
            "{}",
            message.message.len()
        );
        assert!(message.message.contains("https://tide.example.com/runs/9"));
        assert!(message.message.contains("Error: eeeee"));
        assert!(
            message
                .message
                .lines()
                .all(|line| line.chars().count() <= MAX_ERROR_CHARS + 10)
        );
    }

    #[test]
    fn ntfy_reports_an_http_error() {
        let (url, _seen, handle) = fake_server("500 Internal Server Error");
        let ntfy = Ntfy::new(&url, "tideci-alerts", None);
        let err = ntfy
            .send(&Message {
                title: "t".into(),
                message: "m".into(),
                priority: 3,
                link: None,
            })
            .unwrap_err();
        handle.join().unwrap();
        assert!(err.contains("ntfy request failed"), "{err}");
    }
}
