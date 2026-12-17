mod support;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    address: String,
    data: PathBuf,
}

impl Server {
    fn start(name: &str) -> Self {
        Self::start_with_proxy(name, false)
    }

    fn start_with_proxy(name: &str, trust_proxy: bool) -> Self {
        Self::launch(name, None, Some(trust_proxy))
    }

    fn start_with_toml(name: &str, toml: &str) -> Self {
        Self::launch(name, Some(toml), None)
    }

    fn launch(name: &str, toml: Option<&str>, env_trust_proxy: Option<bool>) -> Self {
        let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&data);
        fs::create_dir_all(&data).unwrap();
        if let Some(toml) = toml {
            fs::write(data.join("tideci.toml"), toml).unwrap();
        }
        let log = File::create(data.join("server.log")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_tide"));
        command
            .arg("serve")
            .env("TIDE_DATA_DIR", &data)
            .stdout(Stdio::from(log))
            .stderr(Stdio::null());
        match env_trust_proxy {
            Some(trust_proxy) => {
                command.env("TIDE_LISTEN", "localhost:0").env(
                    "TIDE_TRUST_PROXY",
                    if trust_proxy { "true" } else { "false" },
                );
            }
            None => {
                command
                    .env_remove("TIDE_LISTEN")
                    .env_remove("TIDE_TRUST_PROXY");
            }
        }
        let child = command.spawn().unwrap();
        let mut server = Self {
            child,
            address: String::new(),
            data,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = fs::read_to_string(server.data.join("server.log")).unwrap();
            if let Some(address) = log
                .lines()
                .find_map(|line| line.strip_prefix("Web UI listening on http://"))
            {
                server.address = address.to_owned();
                break;
            }
            if let Some(status) = server.child.try_wait().unwrap() {
                panic!("server exited before listening: {status}");
            }
            assert!(Instant::now() < deadline, "server never started listening");
            thread::sleep(Duration::from_millis(50));
        }
        server
    }

    fn request(&self, method: &str, path: &str, cookie: &str, body: &str) -> String {
        self.request_from(method, path, cookie, body, "http://localhost")
    }

    fn request_from(
        &self,
        method: &str,
        path: &str,
        cookie: &str,
        body: &str,
        origin: &str,
    ) -> String {
        self.request_with_host(method, path, cookie, body, origin, "localhost")
    }

    fn request_with_host(
        &self,
        method: &str,
        path: &str,
        cookie: &str,
        body: &str,
        origin: &str,
        host: &str,
    ) -> String {
        self.send(&format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nCookie: {cookie}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()))
    }

    fn send(&self, request: &str) -> String {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn setup_code(&self) -> String {
        let log = fs::read_to_string(self.data.join("server.log")).unwrap();
        log.lines()
            .find_map(|line| line.strip_prefix("Setup code: "))
            .expect("setup code in log")
            .to_owned()
    }

    fn complete_setup(&self) -> String {
        self.complete_setup_with_url("http%3A%2F%2Flocalhost%3A8080")
    }

    fn complete_setup_with_url(&self, base_url: &str) -> String {
        let page = self.request("GET", "/setup", "", "");
        let token = csrf(&page);
        let cookie = header(&page, "set-cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = format!(
            "csrf={token}&code={}&username=admin&password=correct-horse-battery&confirm=correct-horse-battery&base_url={base_url}&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30",
            self.setup_code()
        );
        let result = self.request("POST", "/setup", &cookie, &body);
        assert!(result.starts_with("HTTP/1.1 303"), "setup did not redirect");
        header(&result, "set-cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn header(response: &str, name: &str) -> String {
    response
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
        .unwrap_or_else(|| panic!("missing {name} header"))
}

fn csrf(response: &str) -> String {
    let start = response.find("name=\"csrf\" value=\"").expect("csrf field")
        + "name=\"csrf\" value=\"".len();
    response[start..].split('"').next().unwrap().to_owned()
}

#[test]
fn listen_address_can_be_set_in_the_data_folder_config() {
    let server = Server::start_with_toml(
        "web_toml_listen",
        "listen = \"localhost:0\"\ntrust_proxy = false\n",
    );
    let address: std::net::SocketAddr = server.address.parse().unwrap();
    assert_ne!(
        address.port(),
        8080,
        "configured ephemeral port was not used"
    );
    assert!(
        server
            .request("GET", "/setup", "", "")
            .starts_with("HTTP/1.1 200")
    );
}

#[test]
fn shutdown_does_not_wait_for_an_incomplete_http_request() {
    let mut server = Server::start("web_shutdown_incomplete_request");
    let mut client = TcpStream::connect(&server.address).unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    // SAFETY: the PID belongs to the server child owned by this test.
    assert_eq!(
        unsafe { libc::kill(server.child.id() as i32, libc::SIGTERM) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(7);
    loop {
        if let Some(status) = server.child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "an incomplete HTTP request blocked shutdown"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn setup_page_uses_a_restrictive_content_security_policy() {
    let server = Server::start("web_security_headers");
    let page = server.request("GET", "/setup", "", "");
    let policy = header(&page, "content-security-policy");
    assert!(policy.contains("script-src 'self'") && !policy.contains("unsafe-inline"));
    assert!(policy.contains("frame-ancestors 'none'"));
    assert_eq!(header(&page, "referrer-policy"), "same-origin");
    assert!(page.contains("src=\"/setup.js\""));
    assert!(
        server
            .request("GET", "/setup.js", "", "")
            .starts_with("HTTP/1.1 200")
    );
}

#[test]
fn fresh_server_offers_setup() {
    let server = Server::start("web_fresh_setup");
    let response = server.request("GET", "/setup", "", "");
    assert!(
        response.starts_with("HTTP/1.1 200"),
        "setup page did not load"
    );
    assert!(response.contains("Create your account"));
}

#[test]
fn setup_code_ignores_surrounding_whitespace() {
    let server = Server::start("web_setup_code_trim");
    let page = server.request("GET", "/setup", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let code = format!(" {} ", server.setup_code());
    let body = format!(
        "csrf={token}&code={}&username=admin&password=correct-horse-battery&confirm=correct-horse-battery&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30",
        code.replace(' ', "%20")
    );
    let response = server.request("POST", "/setup", &cookie, &body);
    assert!(
        response.starts_with("HTTP/1.1 303"),
        "surrounding whitespace should be trimmed: {}",
        &response[..50]
    );
}

#[test]
fn a_rejected_setup_setting_keeps_the_entered_values_without_the_password() {
    let server = Server::start("web_setup_rejected_setting");
    let code = server.setup_code();
    let page = server.request("GET", "/setup", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!(
        "csrf={token}&code={code}&username=admin&password=correct-horse-battery&confirm=correct-horse-battery&base_url=http%3A%2F%2Fexample.com&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30"
    );
    let rejected = server.request("POST", "/setup", &cookie, &body);
    assert!(
        rejected.starts_with("HTTP/1.1 200"),
        "invalid base URL should return the form"
    );
    assert!(rejected.contains("Use HTTPS, except for localhost development."));
    let error_at = rejected.find("class=\"error\"").unwrap();
    let account_at = rejected.find("id=\"account\"").unwrap();
    assert!(
        error_at < account_at,
        "the error must be visible above the account step"
    );
    assert!(
        rejected.contains(&format!("value=\"{code}\"")),
        "setup code should be kept"
    );
    assert!(
        rejected.contains("value=\"admin\""),
        "username should be kept"
    );
    assert!(
        rejected.contains("value=\"http://example.com\""),
        "settings should be kept"
    );
    assert!(
        !rejected.contains("correct-horse-battery"),
        "passwords must not be echoed into the page"
    );
}

#[test]
fn setup_requires_csrf_and_creates_a_single_user_session() {
    let server = Server::start("web_setup_session");
    let code = server.setup_code();
    let page = server.request("GET", "/setup", "", "");
    let csrf = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!(
        "csrf={csrf}&code={code}&username=admin&password=correct-horse-battery&confirm=correct-horse-battery&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30"
    );
    let rejected = server.request("POST", "/setup", "", &body);
    assert!(rejected.starts_with("HTTP/1.1 403"));
    let created = server.request("POST", "/setup", &cookie, &body);
    assert!(created.starts_with("HTTP/1.1 303"));
    let session = header(&created, "set-cookie");
    assert!(
        session.contains("HttpOnly") && session.contains("SameSite=Lax"),
        "session cookie lacks required attributes"
    );
    let session = session.split(';').next().unwrap();
    let home = server.request("GET", "/", session, "");
    assert!(home.starts_with("HTTP/1.1 200"));
    let setup_again = server.request("GET", "/setup", "", "");
    assert!(setup_again.starts_with("HTTP/1.1 404"));
}

#[test]
fn setup_preserves_jobs_created_before_the_web_account() {
    let server = Server::start("web_existing_jobs");
    let run_dev = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tide"))
            .arg("dev")
            .args(args)
            .env("TIDE_DATA_DIR", &server.data)
            .output()
            .unwrap()
    };
    assert!(
        run_dev(&["create-job", "personal/build", "--repo", "file:///repo.git"])
            .status
            .success()
    );
    server.complete_setup();
    let listed = run_dev(&["list-jobs"]);
    assert!(listed.status.success());
    assert!(String::from_utf8_lossy(&listed.stdout).contains("build"));
}

#[test]
fn expired_sessions_are_rejected() {
    let server = Server::start("web_expired_session");
    let session = server.complete_setup();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        sqlx::query("UPDATE sessions SET expires_at = 0")
            .execute(&pool)
            .await
            .unwrap();
    });
    let response = server.request("GET", "/", &session, "");
    assert_eq!(header(&response, "location"), "/login");
}

fn setup_page_with_proto(server: &Server, proto: &str) -> String {
    server.send(&format!("GET /setup HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nX-Forwarded-Proto: {proto}\r\nConnection: close\r\n\r\n"))
}

#[test]
fn forwarded_proto_marks_cookies_secure_only_when_proxy_trust_is_enabled() {
    for trusted in [false, true] {
        let server = Server::start_with_proxy(
            if trusted {
                "web_proto_trusted"
            } else {
                "web_proto_untrusted"
            },
            trusted,
        );
        let page = setup_page_with_proto(&server, "https");
        let cookie = header(&page, "set-cookie");
        assert_eq!(
            cookie.contains("; Secure"),
            trusted,
            "unexpected Secure flag: {cookie}"
        );
    }
}

#[test]
fn trust_proxy_setting_in_tideci_toml_is_honoured() {
    let server = Server::start_with_toml(
        "web_toml_trust_proxy",
        "listen = \"localhost:0\"\ntrust_proxy = true\n",
    );
    server.complete_setup();
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!("csrf={token}&username=admin&password=wrong-password");
    let first_ip = std::net::Ipv4Addr::new(192, 0, 2, 10).to_string();
    let second_ip = std::net::Ipv4Addr::new(192, 0, 2, 11).to_string();
    let first = wrong_login_with_forwarded_ip(&server, &cookie, &body, &first_ip);
    let second = wrong_login_with_forwarded_ip(&server, &cookie, &body, &second_ip);
    assert!(
        first.starts_with("HTTP/1.1 200"),
        "first: {}",
        &first[..first.find('\r').unwrap_or(20)]
    );
    assert!(
        second.starts_with("HTTP/1.1 200"),
        "second: {}",
        &second[..second.find('\r').unwrap_or(20)]
    );
}

#[test]
fn invalid_settings_are_rejected_without_changing_saved_values() {
    let server = Server::start("web_invalid_settings");
    let session = server.complete_setup();
    let page = server.request("GET", "/settings", &session, "");
    let token = csrf(&page);
    let csrf_cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let cookies = format!("{session}; {csrf_cookie}");
    let cases = [
        (
            "max_concurrent=0&max_log_mb=50&timezone=UTC&base_url=http%3A%2F%2Flocalhost%3A8080",
            "Max concurrent runs must be between 1 and 256.",
        ),
        (
            "max_concurrent=2&max_log_mb=1025&timezone=UTC&base_url=http%3A%2F%2Flocalhost%3A8080",
            "Max log size must be between 1 and 1024.",
        ),
        (
            "max_concurrent=2&max_log_mb=50&timezone=Not%2FAZone&base_url=http%3A%2F%2Flocalhost%3A8080",
            "Enter a valid IANA timezone",
        ),
        (
            "max_concurrent=2&max_log_mb=50&timezone=UTC&base_url=http%3A%2F%2Fexample.com",
            "Use HTTPS, except for localhost development.",
        ),
        (
            "max_concurrent=2&max_log_mb=50&timezone=UTC&base_url=http%3A%2F%2Flocalhost%3A8080&ntfy_url=https%3A%2F%2Fntfy.sh&ntfy_topic=tideci-alerts&ntfy_token=new&clear_ntfy_token=1",
            "Enter a new ntfy token or clear the saved token, not both.",
        ),
    ];
    for (fields, expected) in cases {
        let body = format!("csrf={token}&{fields}&retention_days=30");
        let response = server.request("POST", "/settings", &cookies, &body);
        assert!(
            response.starts_with("HTTP/1.1 200") && response.contains(expected),
            "missing error {expected}"
        );
    }
    let saved = server.request("GET", "/settings", &session, "");
    assert!(saved.contains("name=\"max_concurrent\"") && saved.contains("value=\"2\""));
    assert!(saved.contains("name=\"max_log_mb\"") && saved.contains("value=\"50\""));
}

#[test]
fn correct_password_with_the_wrong_username_does_not_create_a_session() {
    let server = Server::start("web_wrong_username");
    server.complete_setup();
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!("csrf={token}&username=someone-else&password=correct-horse-battery");
    let response = server.request("POST", "/login", &cookie, &body);
    assert!(
        response.starts_with("HTTP/1.1 200")
            && response.contains("Incorrect username or password.")
    );
    assert!(
        !response.contains("tide_session="),
        "wrong username must not get a session cookie"
    );
}

#[test]
fn throttled_login_shows_the_form_and_how_long_to_wait() {
    let server = Server::start("web_throttle_form");
    server.complete_setup();
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!("csrf={token}&username=admin&password=wrong-password");
    assert!(
        server
            .request("POST", "/login", &cookie, &body)
            .contains("Incorrect username or password.")
    );
    let throttled = server.request("POST", "/login", &cookie, &body);
    assert!(throttled.starts_with("HTTP/1.1 429"));
    let wait: u64 = header(&throttled, "retry-after").parse().unwrap();
    assert!((1..=2).contains(&wait), "unexpected retry delay: {wait}");
    assert!(
        throttled.contains("Too many attempts"),
        "the retry should explain the wait"
    );
    assert!(throttled.contains("action=\"/login\"") && throttled.contains(&token));
}

#[test]
fn logout_revokes_the_session_and_login_creates_a_new_one() {
    let server = Server::start("web_login_logout");
    let session = server.complete_setup();
    let home = server.request("GET", "/", &session, "");
    let token = csrf(&home);
    let csrf_cookie = header(&home, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let cookies = format!("{session}; {csrf_cookie}");
    let rejected = server.request("POST", "/logout", &session, &format!("csrf={token}"));
    assert!(rejected.starts_with("HTTP/1.1 403"));
    let logout = server.request("POST", "/logout", &cookies, &format!("csrf={token}"));
    assert!(logout.starts_with("HTTP/1.1 303"));
    assert_eq!(
        header(&server.request("GET", "/", &session, ""), "location"),
        "/login"
    );
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!("csrf={token}&username=admin&password=correct-horse-battery");
    let login = server.request("POST", "/login", &cookie, &body);
    assert!(login.starts_with("HTTP/1.1 303"));
    assert!(header(&login, "set-cookie").contains("tide_session="));
}

#[test]
fn cross_origin_posts_are_rejected_even_with_a_valid_token() {
    let server = Server::start("web_origin");
    let session = server.complete_setup();
    let page = server.request("GET", "/settings", &session, "");
    let token = csrf(&page);
    let csrf_cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let cookies = format!("{session}; {csrf_cookie}");
    let body = format!(
        "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=3&max_log_mb=10&retention_days=30"
    );
    let response = server.request_from(
        "POST",
        "/settings",
        &cookies,
        &body,
        "https://attacker.example",
    );
    assert!(
        response.starts_with("HTTP/1.1 403"),
        "cross-origin request was accepted"
    );
}

#[test]
fn csrf_token_remains_valid_when_another_tab_loads() {
    let server = Server::start("web_multiple_tabs");
    let session = server.complete_setup();
    let settings = server.request("GET", "/settings", &session, "");
    let token = csrf(&settings);
    let old_cookie = header(&settings, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let cookies = format!("{session}; {old_cookie}");
    let home = server.request("GET", "/", &cookies, "");
    let new_cookie = header(&home, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let cookies = format!("{session}; {new_cookie}");
    let body = format!(
        "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=3&max_log_mb=10&retention_days=30"
    );
    let saved = server.request("POST", "/settings", &cookies, &body);
    assert!(
        saved.starts_with("HTTP/1.1 200") && saved.contains("Settings saved."),
        "previous tab's form should still work"
    );
    let page = server.request("GET", "/settings", &cookies, "");
    assert!(
        page.contains("value=\"3\"") && page.contains("value=\"10\""),
        "saved settings must be loaded"
    );
}

#[test]
fn local_ipv6_setup_uses_a_cookie_that_works_over_http() {
    let server = Server::start("web_ipv6_cookie");
    let host = format!("[{}]:8080", std::net::Ipv6Addr::LOCALHOST);
    let page = server.request_with_host("GET", "/setup", "", "", &format!("http://{host}"), &host);
    let cookie = header(&page, "set-cookie");
    assert!(
        !cookie.contains("; Secure"),
        "local HTTP setup cookie must not require HTTPS"
    );
}

#[test]
fn wrong_setup_code_is_throttled_without_creating_an_account() {
    let server = Server::start("web_setup_throttle");
    let page = server.request("GET", "/setup", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!(
        "csrf={token}&code=wrong&username=admin&password=correct-horse-battery&confirm=correct-horse-battery&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30"
    );
    let invalid = server.request("POST", "/setup", &cookie, &body);
    assert!(invalid.contains("setup code is incorrect"));
    let throttled = server.request("POST", "/setup", &cookie, &body);
    assert!(throttled.starts_with("HTTP/1.1 429"));
    assert!(throttled.contains("Too many attempts") && throttled.contains("action=\"/setup\""));
    assert!(header(&throttled, "retry-after").parse::<u64>().is_ok());
    assert!(
        server
            .request("GET", "/setup", "", "")
            .starts_with("HTTP/1.1 200")
    );
}

fn wrong_login_with_forwarded_ip(
    server: &Server,
    cookie: &str,
    body: &str,
    forwarded: &str,
) -> String {
    server.send(&format!("POST /login HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nCookie: {cookie}\r\nX-Forwarded-For: {forwarded}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()))
}

#[test]
fn forwarded_ips_are_ignored_unless_proxy_trust_is_enabled() {
    for trusted in [false, true] {
        let server = Server::start_with_proxy(
            if trusted {
                "web_proxy_trusted"
            } else {
                "web_proxy_untrusted"
            },
            trusted,
        );
        server.complete_setup();
        let page = server.request("GET", "/login", "", "");
        let token = csrf(&page);
        let cookie = header(&page, "set-cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = format!("csrf={token}&username=admin&password=wrong-password");
        assert!(
            wrong_login_with_forwarded_ip(&server, &cookie, &body, "192.0.2.1")
                .starts_with("HTTP/1.1 200")
        );
        let second = wrong_login_with_forwarded_ip(&server, &cookie, &body, "192.0.2.2");
        assert!(second.starts_with(if trusted {
            "HTTP/1.1 200"
        } else {
            "HTTP/1.1 429"
        }));
        if trusted {
            let spoof =
                wrong_login_with_forwarded_ip(&server, &cookie, &body, "198.51.100.7, 192.0.2.2");
            assert!(
                spoof.starts_with("HTTP/1.1 429"),
                "client-supplied first address must not bypass the limit"
            );
        }
    }
}

#[test]
fn concurrent_logins_from_many_ips_have_a_global_limit() {
    let server = Server::start_with_proxy("web_global_login_limit", true);
    server.complete_setup();
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!("csrf={token}&username=admin&password=definitely-not-correct");
    let barrier = std::sync::Barrier::new(8);
    let responses = thread::scope(|scope| {
        let tasks: Vec<_> = (1..=8)
            .map(|n| {
                let (server, cookie, body, barrier) = (&server, &cookie, &body, &barrier);
                scope.spawn(move || {
                    let ip = std::net::Ipv4Addr::new(192, 0, 2, n).to_string();
                    barrier.wait();
                    wrong_login_with_forwarded_ip(server, cookie, body, &ip)
                })
            })
            .collect();
        tasks
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    let attempts = responses
        .iter()
        .filter(|response| response.starts_with("HTTP/1.1 200"))
        .count();
    assert!(
        attempts <= 4,
        "too many password verifications started concurrently: {attempts}"
    );
}

#[test]
fn concurrent_wrong_logins_cannot_bypass_per_ip_throttling() {
    let server = Server::start("web_concurrent_throttle");
    server.complete_setup();
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = format!("csrf={token}&username=admin&password=definitely-not-correct");
    let barrier = std::sync::Barrier::new(8);
    let responses = thread::scope(|scope| {
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    server.request("POST", "/login", &cookie, &body)
                })
            })
            .collect();
        tasks
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    let attempts = responses
        .iter()
        .filter(|response| response.starts_with("HTTP/1.1 200"))
        .count();
    assert_eq!(
        attempts, 1,
        "only one password verification should start for the same IP"
    );
    assert_eq!(
        responses
            .iter()
            .filter(|response| response.starts_with("HTTP/1.1 429"))
            .count(),
        7
    );
}

#[test]
fn csrf_cookie_is_secure_when_the_configured_base_url_is_https() {
    let server = Server::start("web_csrf_secure");
    let session = server.complete_setup_with_url("https%3A%2F%2Ftide.example.com");
    let page = server.request_with_host(
        "GET",
        "/settings",
        &session,
        "",
        "https://tide.example.com",
        "localhost:8080",
    );
    assert!(page.starts_with("HTTP/1.1 200"));
    let cookie = header(&page, "set-cookie");
    assert!(
        cookie.contains("tide_csrf=") && cookie.contains("; Secure"),
        "CSRF cookie must be Secure when the configured base URL is HTTPS"
    );
}

#[test]
fn csrf_cookie_uses_lax_same_site() {
    let server = Server::start("web_csrf_lax");
    let session = server.complete_setup();
    let page = server.request("GET", "/settings", &session, "");
    assert!(header(&page, "set-cookie").contains("SameSite=Lax"));
}

#[test]
fn settings_page_offers_sign_out() {
    let server = Server::start("web_settings_logout");
    let session = server.complete_setup();
    let settings = server.request("GET", "/settings", &session, "");
    assert!(
        settings.contains("action=\"/logout\""),
        "settings must offer sign out"
    );
}

#[test]
fn changing_base_url_to_https_secures_the_current_session_cookie() {
    let server = Server::start("web_secure_settings");
    let session = server.complete_setup();
    let page = server.request("GET", "/settings", &session, "");
    let token = csrf(&page);
    let csrf_cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let cookies = format!("{session}; {csrf_cookie}");
    let body = format!(
        "csrf={token}&base_url=https%3A%2F%2Ftide.example.com&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30"
    );
    let saved = server.request("POST", "/settings", &cookies, &body);
    assert!(saved.contains("Settings saved."));
    let updated = header(&saved, "set-cookie");
    assert!(
        updated.contains("tide_session=") && updated.contains("; Secure"),
        "session cookie must become secure"
    );
}

#[test]
fn base_url_can_be_recovered_from_the_cli() {
    let server = Server::start("web_base_url_recovery");
    let session = server.complete_setup();
    let command = |url: &str| {
        Command::new(env!("CARGO_BIN_EXE_tide"))
            .args(["set-base-url", url])
            .env("TIDE_DATA_DIR", &server.data)
            .output()
            .unwrap()
    };
    assert!(command("https://tide.example.com").status.success());
    assert!(!command("http://example.com").status.success());
    let settings = server.request("GET", "/settings", &session, "");
    assert!(settings.contains("https://tide.example.com"));
}

fn read_prompt(terminal: &mut File, prompt: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = Vec::new();
    while !String::from_utf8_lossy(&text).contains(prompt) {
        assert!(Instant::now() < deadline, "missing prompt {prompt}");
        let mut fd = libc::pollfd {
            fd: terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is valid and remains owned by terminal during this call.
        let ready = unsafe { libc::poll(&mut fd, 1, 100) };
        if ready > 0 {
            let mut byte = [0];
            terminal.read_exact(&mut byte).unwrap();
            text.push(byte[0]);
        }
    }
}

fn wait_for_password_input(terminal: &File) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut term = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: term is a valid output buffer and terminal owns its file descriptor.
        assert_eq!(
            unsafe { libc::tcgetattr(terminal.as_raw_fd(), term.as_mut_ptr()) },
            0
        );
        // SAFETY: tcgetattr succeeded and initialized term.
        let term = unsafe { term.assume_init() };
        if term.c_lflag & (libc::ECHO | libc::ICANON) == 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "terminal never entered password mode"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn interactive_password_reset_revokes_existing_sessions() {
    let server = Server::start("web_reset_sessions");
    let session = server.complete_setup();
    let (mut master_fd, mut slave_fd) = (-1, -1);
    // SAFETY: both pointers are valid outputs; unused terminal options are null.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    // SAFETY: openpty returned two new, uniquely owned file descriptors.
    let mut terminal = unsafe { File::from_raw_fd(master_fd) };
    // SAFETY: the slave descriptor is newly owned and distinct from master_fd.
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    let mut command = Command::new(env!("CARGO_BIN_EXE_tide"));
    command
        .arg("reset-password")
        .env("TIDE_DATA_DIR", &server.data)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: only async-signal-safe libc calls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    read_prompt(&mut terminal, "New password: ");
    wait_for_password_input(&terminal);
    terminal.write_all(b"another-correct-password\n").unwrap();
    read_prompt(&mut terminal, "Confirm password: ");
    wait_for_password_input(&terminal);
    terminal.write_all(b"another-correct-password\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("password reset did not exit");
        }
        // The child may wait for terminal output to drain before it exits.
        let mut fd = libc::pollfd {
            fd: terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd refers to the open terminal throughout the call.
        if unsafe { libc::poll(&mut fd, 1, 50) } > 0 {
            let mut buffer = [0; 1024];
            let _ = terminal.read(&mut buffer);
        }
    }
    assert_eq!(
        header(&server.request("GET", "/", &session, ""), "location"),
        "/login"
    );
    let page = server.request("GET", "/login", "", "");
    let token = csrf(&page);
    let cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let login = server.request(
        "POST",
        "/login",
        &cookie,
        &format!("csrf={token}&username=admin&password=another-correct-password"),
    );
    assert!(login.starts_with("HTTP/1.1 303"));
}

#[test]
fn password_reset_requires_a_terminal() {
    let server = Server::start("web_reset_tty");
    server.complete_setup();
    let output = Command::new(env!("CARGO_BIN_EXE_tide"))
        .arg("reset-password")
        .env("TIDE_DATA_DIR", &server.data)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("terminal"));
}

// --- Jobs, folders and runs UI ---

fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .expect("failed to run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A bare local repo whose `tide.lua` is `job`, with `file://` URL.
fn repo(name: &str, job: &str) -> String {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("tide.lua"), job).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "tide.lua"]);
    git(&work, &["commit", "-q", "-m", "job"]);
    git(&root, &["clone", "-q", "--bare", "work", "repo.git"]);
    let bare = root.join("repo.git");
    git(&bare, &["config", "uploadpack.allowFilter", "true"]);
    format!("file://{}", bare.display())
}

fn authed_page(server: &Server, session: &str, path: &str) -> (String, String) {
    let page = server.request("GET", path, session, "");
    assert!(
        page.starts_with("HTTP/1.1 200"),
        "GET {path} failed: {page}"
    );
    let csrf_cookie = header(&page, "set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    (page, format!("{session}; {csrf_cookie}"))
}

fn wait_for_run_page(server: &Server, session: &str, run_id: i64, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let page = server.request("GET", &format!("/runs/{run_id}"), session, "");
        if page.contains(want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "run page never showed {want}: {page}"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn creating_a_job_and_running_it_from_the_browser() {
    let server = Server::start("web_job_flow");
    let session = server.complete_setup();
    let url = repo(
        "web_job_flow_repo",
        "return {\n  params = { who = \"world\" },\n  steps = {\n    { name = \"greet\", run = { \"sh\", \"-c\", \"echo hello {{who}}\" } },\n  },\n}\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    assert!(page.contains("Choose a folder") && page.contains("No folder"));
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Greeter&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    let created = server.request("POST", "/jobs", &cookies, &body);
    assert!(created.starts_with("HTTP/1.1 303"), "{created}");
    assert!(header(&created, "location").starts_with("/jobs/"));

    let overview = server.request("GET", "/", &session, "");
    assert!(overview.contains("Greeter"), "{overview}");
    assert!(overview.contains("href=\"/jobs/1\""), "{overview}");

    let (config, cookies) = authed_page(&server, &session, "/jobs/1/config");
    assert!(config.contains("Greeter") && config.contains("Refresh job file"));
    let token = csrf(&config);
    let refreshed = server.request(
        "POST",
        "/jobs/1/refresh",
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(refreshed.starts_with("HTTP/1.1 303"), "{refreshed}");

    let (run_page, cookies) = authed_page(&server, &session, "/jobs/1/run");
    assert!(
        run_page.contains("who") && run_page.contains("world"),
        "{run_page}"
    );
    assert!(run_page.contains("Job file version"), "{run_page}");
    let token = csrf(&run_page);
    let started = server.request(
        "POST",
        "/jobs/1/run",
        &cookies,
        &format!("csrf={token}&param%3Awho=there&version="),
    );
    assert!(started.starts_with("HTTP/1.1 303"), "{started}");
    let location = header(&started, "location");
    let run_id: i64 = location.rsplit('/').next().unwrap().parse().unwrap();
    wait_for_run_page(&server, &session, run_id, "Passed");
    let page = server.request("GET", &location, &session, "");
    assert!(page.contains("hello there"), "{page}");
    assert!(page.contains("greet"), "{page}");

    let job = server.request("GET", "/jobs/1", &session, "");
    assert!(job.contains("Passed") && job.contains("#1"), "{job}");
}

#[test]
fn folders_can_be_created_renamed_moved_and_deleted_when_empty() {
    let server = Server::start("web_folders");
    let session = server.complete_setup();
    let (page, cookies) = authed_page(&server, &session, "/folders/new");
    let token = csrf(&page);
    let created = server.request(
        "POST",
        "/folders",
        &cookies,
        &format!("csrf={token}&name=Builds&parent_id="),
    );
    assert!(created.starts_with("HTTP/1.1 303"), "{created}");
    let jobs = server.request("GET", "/jobs", &session, "");
    assert!(jobs.contains("Builds/"), "{jobs}");

    let (page, cookies) = authed_page(&server, &session, "/folders/1");
    let token = csrf(&page);
    let renamed = server.request(
        "POST",
        "/folders/1",
        &cookies,
        &format!("csrf={token}&name=Work&parent_id="),
    );
    assert!(renamed.starts_with("HTTP/1.1 303"), "{renamed}");
    let jobs = server.request("GET", "/jobs", &session, "");
    assert!(
        jobs.contains("Work/") && !jobs.contains("Builds/"),
        "{jobs}"
    );

    let url = repo(
        "web_folders_repo",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Inside&folder_id=1&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let page = server.request("GET", "/jobs/1", &session, "");
    assert!(page.contains("Work / Inside"), "{page}");

    // A non-empty folder cannot be deleted.
    let (page, cookies) = authed_page(&server, &session, "/folders/1");
    let token = csrf(&page);
    let refused = server.request(
        "POST",
        "/folders/1/delete",
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(refused.contains("must be empty"), "{refused}");

    // Move the job to the top level, then the folder can go.
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Inside&folder_id=&repo_url={}&branch=main&file_path=tide.lua&timeout_secs=1800",
        enc(&url)
    );
    let saved = server.request("POST", "/jobs/1/config", &cookies, &body);
    assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    let page = server.request("GET", "/jobs/1", &session, "");
    assert!(!page.contains("Work / Inside"), "{page}");

    let (page, cookies) = authed_page(&server, &session, "/folders/1");
    let token = csrf(&page);
    let deleted = server.request(
        "POST",
        "/folders/1/delete",
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(deleted.starts_with("HTTP/1.1 303"), "{deleted}");
    let jobs = server.request("GET", "/jobs", &session, "");
    assert!(!jobs.contains("Work/"), "{jobs}");
}

#[test]
fn secrets_are_hidden_and_overrides_can_be_deleted() {
    let server = Server::start("web_secrets");
    let session = server.complete_setup();
    let url = repo(
        "web_secrets_repo",
        "return { params = { api_key = \"\" }, steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=SecretJob&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    let saved = server.request(
        "POST",
        "/jobs/1/overrides",
        &cookies,
        &format!("csrf={token}&name=api_key&value=sup3r-secret&secret=1"),
    );
    assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    let page = server.request("GET", "/jobs/1/config", &session, "");
    assert!(
        !page.contains("sup3r-secret"),
        "secret leaked in page: {page}"
    );
    assert!(
        page.contains("api_key") && page.contains("checked"),
        "{page}"
    );

    // A job file refresh that drops the param shows the override as unused.
    let url2 = repo(
        "web_secrets_repo2",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=SecretJob&folder_id=&repo_url={}&branch=main&file_path=tide.lua&timeout_secs=1800",
        enc(&url2)
    );
    assert!(
        server
            .request("POST", "/jobs/1/config", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    assert!(
        server
            .request(
                "POST",
                "/jobs/1/refresh",
                &cookies,
                &format!("csrf={token}")
            )
            .starts_with("HTTP/1.1 303")
    );
    let page = server.request("GET", "/jobs/1/config", &session, "");
    assert!(page.contains("Unused"), "{page}");

    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    assert!(
        server
            .request(
                "POST",
                "/jobs/1/overrides/delete",
                &cookies,
                &format!("csrf={token}&name=api_key"),
            )
            .starts_with("HTTP/1.1 303")
    );
    let page = server.request("GET", "/jobs/1/config", &session, "");
    assert!(!page.contains("api_key"), "{page}");
}

#[test]
fn deleting_a_job_shows_its_run_count_and_removes_it() {
    let server = Server::start("web_delete_job");
    let session = server.complete_setup();
    let url = repo(
        "web_delete_job_repo",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Gone&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    assert!(page.contains("its 0 recorded run(s)"), "{page}");
    let token = csrf(&page);
    let deleted = server.request("POST", "/jobs/1/delete", &cookies, &format!("csrf={token}"));
    assert!(deleted.starts_with("HTTP/1.1 303"), "{deleted}");
    let jobs = server.request("GET", "/jobs", &session, "");
    assert!(!jobs.contains("Gone"), "{jobs}");
    assert!(!server.data.join("jobs").join("1").exists());
}

#[test]
fn running_page_lists_active_and_queued_runs_and_cancels() {
    let server = Server::start("web_running");
    let session = server.complete_setup();
    let url = repo(
        "web_running_repo",
        "return { steps = { { name = \"wait\", run = { \"sh\", \"-c\", \"sleep 30\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Sleeper&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/run");
    let token = csrf(&page);
    let started = server.request(
        "POST",
        "/jobs/1/run",
        &cookies,
        &format!("csrf={token}&version="),
    );
    assert!(started.starts_with("HTTP/1.1 303"), "{started}");
    let run_id: i64 = header(&started, "location")
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let page = server.request("GET", "/running", &session, "");
        if page.contains("Sleeper") && page.contains("sleep") || page.contains("Step: wait") {
            assert!(page.contains("Cancel"), "{page}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "run never showed on Running: {page}"
        );
        thread::sleep(Duration::from_millis(200));
    }
    let (page, cookies) = authed_page(&server, &session, "/running");
    let token = csrf(&page);
    let cancelled = server.request(
        "POST",
        &format!("/runs/{run_id}/cancel"),
        &cookies,
        &format!("csrf={token}&next=/running"),
    );
    assert!(cancelled.starts_with("HTTP/1.1 303"), "{cancelled}");
    wait_for_run_page(&server, &session, run_id, "Cancelled");
}

fn response_body(response: &str) -> String {
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or(("", response));
    if !head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        return body.to_string();
    }
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 || after.len() < size {
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].strip_prefix("\r\n").unwrap_or(&after[size..]);
    }
    out
}

#[test]
fn run_stream_sends_live_log_lines_once_and_ends() {
    let server = Server::start("web_run_stream");
    let session = server.complete_setup();
    let url = repo(
        "web_run_stream_repo",
        "return { steps = { { name = \"slow\", run = { \"sh\", \"-c\", \"echo first; sleep 1; echo second\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Streamer&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/run");
    let token = csrf(&page);
    let started = server.request(
        "POST",
        "/jobs/1/run",
        &cookies,
        &format!("csrf={token}&version="),
    );
    assert!(started.starts_with("HTTP/1.1 303"), "{started}");
    let run_id: i64 = header(&started, "location")
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();

    let response = server.request(
        "GET",
        &format!("/runs/{run_id}/stream?after=0"),
        &session,
        "",
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(header(&response, "content-type").starts_with("text/event-stream"));
    let body = response_body(&response);
    assert!(body.contains("event: line"), "{body}");
    assert!(body.contains("event: end"), "{body}");
    assert!(body.contains("first") && body.contains("second"), "{body}");
    let total = body.matches("event: line").count();
    assert!(
        total >= 3,
        "expected command echo, output lines and status: {body}"
    );
    for number in 1..=total {
        assert_eq!(
            body.matches(&format!("\"number\":{number},")).count(),
            1,
            "line {number} should be sent once: {body}"
        );
    }

    let tail = server.request(
        "GET",
        &format!("/runs/{run_id}/stream?after=2"),
        &session,
        "",
    );
    let tail_body = response_body(&tail);
    assert_eq!(tail_body.matches("event: line").count(), total - 2);
    assert!(!tail_body.contains("\"number\":1,"), "{tail_body}");
    assert!(!tail_body.contains("\"number\":2,"), "{tail_body}");

    let state = server.request("GET", &format!("/runs/{run_id}/state"), &session, "");
    let state_body = response_body(&state);
    assert!(state_body.contains("\"status\":\"passed\""), "{state_body}");
    assert!(state_body.contains("\"active\":false"), "{state_body}");
    assert!(state_body.contains("\"name\":\"slow\""), "{state_body}");
}

#[test]
fn current_job_file_can_be_viewed_readonly_after_fetch() {
    let server = Server::start("web_job_file");
    let session = server.complete_setup();
    let url = repo(
        "web_job_file_repo",
        "-- visible-lua-marker\nreturn { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=FileView&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );

    let before = server.request("GET", "/jobs/1/file", &session, "");
    assert!(before.starts_with("HTTP/1.1 200"), "{before}");
    assert!(
        before.contains("has not been fetched from git yet"),
        "{before}"
    );

    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    assert!(page.contains("href=\"/jobs/1/file\""), "{page}");
    let token = csrf(&page);
    assert!(
        server
            .request(
                "POST",
                "/jobs/1/refresh",
                &cookies,
                &format!("csrf={token}")
            )
            .starts_with("HTTP/1.1 303")
    );

    let page = server.request("GET", "/jobs/1/file", &session, "");
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("visible-lua-marker"), "{page}");
    assert!(page.contains("Read only"), "{page}");
    assert!(page.contains("<pre class=\"file-view\""), "{page}");
    assert!(!page.contains("<textarea"), "{page}");
    let job = server.request("GET", "/jobs/1", &session, "");
    assert!(job.contains("href=\"/jobs/1/file\""), "{job}");
}

fn repo_head(url: &str) -> String {
    let path = url.strip_prefix("file://").unwrap();
    let out = Command::new("git")
        .args(["--git-dir", path, "rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn pinned_job_file_page_shows_the_pinned_file() {
    let server = Server::start("web_pinned_file");
    let session = server.complete_setup();
    let url = repo(
        "web_pinned_file_repo",
        "-- pinned-lua-marker\nreturn { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let head = repo_head(&url);
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Pinned&folder_id=&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );

    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Pinned&folder_id=&repo_url={}&branch=main&file_path=tide.lua&timeout_secs=1800&pinned_commit={}",
        enc(&url),
        enc(&head)
    );
    assert!(
        server
            .request("POST", "/jobs/1/config", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );

    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    assert!(
        server
            .request(
                "POST",
                "/jobs/1/refresh",
                &cookies,
                &format!("csrf={token}")
            )
            .starts_with("HTTP/1.1 303")
    );

    let page = server.request("GET", "/jobs/1/file", &session, "");
    assert!(page.contains("pinned-lua-marker"), "{page}");
    assert!(page.contains(&head[..8]), "{page}");
    assert!(!page.contains("has not been fetched"), "{page}");
}

fn create_simple_job(server: &Server, session: &str, name: &str) {
    let (page, cookies) = authed_page(server, session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name={name}&folder_id=&repo_url=file%3A%2F%2F%2Fnonexistent&branch=main&file_path=tide.lua"
    );
    let created = server.request("POST", "/jobs", &cookies, &body);
    assert!(created.starts_with("HTTP/1.1 303"), "{created}");
}

fn next_due(server: &Server) -> i64 {
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        let due: Option<i64> = sqlx::query_scalar("SELECT next_due_at FROM jobs WHERE id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        due.expect("next_due_at is set")
    })
}

#[test]
fn scheduling_uses_cron_with_preview_and_rejects_invalid_schedules() {
    let server = Server::start("web_schedule");
    let session = server.complete_setup();
    create_simple_job(&server, &session, "Scheduled");

    let response = server.request(
        "GET",
        "/schedule-preview?schedule=0%203%20%2A%20%2A%20%2A",
        &session,
        "",
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"timezone\":\"UTC\""), "{response}");
    assert_eq!(response.matches("03:00 UTC").count(), 5, "{response}");
    let bad = server.request(
        "GET",
        "/schedule-preview?schedule=0%2030%202%20%2A%20%2A%20%2A",
        &session,
        "",
    );
    assert!(bad.starts_with("HTTP/1.1 400"), "{bad}");
    assert!(bad.contains("5-field"), "{bad}");
    let empty = server.request("GET", "/schedule-preview?schedule=", &session, "");
    assert!(
        empty.starts_with("HTTP/1.1 200") && empty.contains("\"times\":[]"),
        "{empty}"
    );
    let unauth = server.request(
        "GET",
        "/schedule-preview?schedule=0%203%20%2A%20%2A%20%2A",
        "",
        "",
    );
    assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");

    let (config, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&config);
    let save = |schedule: &str, timeout: &str| {
        format!(
            "csrf={token}&name=Scheduled&folder_id=&repo_url=file%3A%2F%2F%2Fnonexistent&branch=main&file_path=tide.lua&timeout_secs={timeout}&schedule={}&notify_on_failure=1",
            enc(schedule)
        )
    };
    let saved = server.request(
        "POST",
        "/jobs/1/config",
        &cookies,
        &save("0 3 * * *", "1800"),
    );
    assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");

    let config = server.request("GET", "/jobs/1/config", &session, "");
    assert!(config.contains("value=\"0 3 * * *\""), "{config}");
    assert!(config.matches("03:00 UTC").count() >= 5, "{config}");
    assert!(
        !config.contains("Scheduling is not available yet"),
        "{config}"
    );
    let job = server.request("GET", "/jobs/1", &session, "");
    assert!(job.matches("03:00 UTC").count() >= 5, "{job}");

    let (config, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&config);
    let refused = server.request(
        "POST",
        "/jobs/1/config",
        &cookies,
        &format!(
            "csrf={token}&name=Scheduled&folder_id=&repo_url=file%3A%2F%2F%2Fnonexistent&branch=main&file_path=tide.lua&timeout_secs=1800&schedule={}&notify_on_failure=1",
            enc("0 30 2 * * *")
        ),
    );
    assert!(refused.starts_with("HTTP/1.1 200"), "{refused}");
    assert!(
        refused.contains("Use a 5-field cron expression"),
        "{refused}"
    );
    let message = refused.find("Use a 5-field cron expression").unwrap();
    let pin = refused.find("id=\"job-pin\"").unwrap();
    assert!(message < pin, "schedule error is not next to the field");
    let config = server.request("GET", "/jobs/1/config", &session, "");
    assert!(config.contains("value=\"0 3 * * *\""), "{config}");
}

#[test]
fn timezone_changes_recompute_due_times_and_unrelated_edits_keep_them() {
    let server = Server::start("web_schedule_tz");
    let session = server.complete_setup();
    create_simple_job(&server, &session, "Scheduled");
    let run_dev = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tide"))
            .arg("dev")
            .args(args)
            .env("TIDE_DATA_DIR", &server.data)
            .output()
            .unwrap()
    };
    let set = run_dev(&[
        "set-schedule",
        "Scheduled",
        "0 3 * * *",
        "--at",
        "2026-01-01T00:00:00Z",
    ]);
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    let due = next_due(&server);
    assert_eq!(due % 86400, 3 * 3600, "03:00 UTC on the hour: {due}");

    let (config, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&config);
    let body = format!(
        "csrf={token}&name=Scheduled&folder_id=&repo_url=file%3A%2F%2F%2Fnonexistent&branch=main&file_path=tide.lua&timeout_secs=60&schedule={}&notify_on_failure=1",
        enc("0 3 * * *")
    );
    let saved = server.request("POST", "/jobs/1/config", &cookies, &body);
    assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    assert_eq!(next_due(&server), due, "unrelated save moved next_due_at");

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=3&max_log_mb=50&retention_days=30"
    );
    let saved = server.request("POST", "/settings", &cookies, &body);
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    assert_eq!(
        next_due(&server),
        due,
        "settings save without a timezone change moved next_due_at"
    );

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=Asia%2FTokyo&max_concurrent=2&max_log_mb=50&retention_days=30"
    );
    let saved = server.request("POST", "/settings", &cookies, &body);
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    let due = next_due(&server);
    assert_eq!(due % 86400, 18 * 3600, "03:00 JST is 18:00 UTC: {due}");
    let preview = server.request(
        "GET",
        "/schedule-preview?schedule=0%203%20%2A%20%2A%20%2A",
        &session,
        "",
    );
    assert!(preview.contains("\"timezone\":\"Asia/Tokyo\""), "{preview}");
    assert!(preview.contains("03:00 JST"), "{preview}");

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30"
    );
    assert!(
        server
            .request("POST", "/settings", &cookies, &body)
            .starts_with("HTTP/1.1 200")
    );
    let due = next_due(&server);
    assert_eq!(due % 86400, 3 * 3600, "03:00 UTC: {due}");
}

fn export_body(server: &Server, session: &str, passphrase: &str) -> String {
    let (page, cookies) = authed_page(server, session, "/settings");
    let token = csrf(&page);
    let response = server.request(
        "POST",
        "/settings/export",
        &cookies,
        &format!("csrf={token}&passphrase={}", enc(passphrase)),
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    response_body(&response)
}

#[test]
fn settings_export_downloads_toml_without_plaintext_secrets() {
    let server = Server::start("web_export_download");
    let session = server.complete_setup();
    let (page, cookies) = authed_page(&server, &session, "/folders/new");
    let token = csrf(&page);
    assert!(
        server
            .request(
                "POST",
                "/folders",
                &cookies,
                &format!("csrf={token}&name=Team&parent_id=")
            )
            .starts_with("HTTP/1.1 303")
    );
    let url = repo(
        "web_export_download_repo",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Build&folder_id=1&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    for form in [
        "key=PLAIN&value=ordinary",
        "key=TOKEN&value=env-secret&secret=1",
    ] {
        let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
        let token = csrf(&page);
        let saved = server.request(
            "POST",
            "/jobs/1/env",
            &cookies,
            &format!("csrf={token}&{form}"),
        );
        assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    }
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    let saved = server.request(
        "POST",
        "/jobs/1/overrides",
        &cookies,
        &format!("csrf={token}&name=api_key&value=param-secret&secret=1"),
    );
    assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let saved = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=Europe%2FBerlin&max_concurrent=3&max_log_mb=20&retention_days=45"
        ),
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO settings (key, value, is_secret) VALUES ('ntfy_token', 'ntfy-secret', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
    });

    let (page, cookies) = authed_page(&server, &session, "/settings");
    assert!(page.contains("Export") && page.contains("Import"), "{page}");
    assert!(
        page.contains("type=\"file\"") && page.contains("data-import-file"),
        "{page}"
    );
    let token = csrf(&page);
    let refused = server.request(
        "POST",
        "/settings/export",
        &cookies,
        &format!("csrf={token}&passphrase="),
    );
    assert!(refused.starts_with("HTTP/1.1 200"), "{refused}");
    assert!(refused.contains("Enter a passphrase"), "{refused}");

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let response = server.request(
        "POST",
        "/settings/export",
        &cookies,
        &format!("csrf={token}&passphrase=test-pass"),
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        header(&response, "content-disposition")
            .contains("attachment; filename=\"tideci-export.toml\""),
        "{response}"
    );
    assert!(
        header(&response, "content-type").contains("toml"),
        "{response}"
    );
    let body = response_body(&response);
    assert!(body.contains("format_version = 1"), "{body}");
    assert!(body.contains("BEGIN AGE ENCRYPTED FILE"), "{body}");
    assert!(body.contains("path = \"Team/Build\""), "{body}");
    for secret in ["env-secret", "param-secret", "ntfy-secret"] {
        assert!(!body.contains(secret), "secret leaked: {secret}\n{body}");
    }
}

fn create_export_fixture(server: &Server, session: &str, passphrase: &str) -> String {
    let (page, cookies) = authed_page(server, session, "/folders/new");
    let token = csrf(&page);
    assert!(
        server
            .request(
                "POST",
                "/folders",
                &cookies,
                &format!("csrf={token}&name=Work&parent_id=")
            )
            .starts_with("HTTP/1.1 303")
    );
    let url = repo(
        "web_export_import_repo",
        r#"return {
  params = { api_key = "", who = "" },
  steps = {
    { name = "check", run = { "sh", "-c", "test \"$PLAIN\" = yes && test \"$TOKEN\" = env-secret && test \"{{api_key}}\" = param-secret && test \"{{who}}\" = world && echo restored-secrets" } },
  },
}
"#,
    );
    let (page, cookies) = authed_page(server, session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Inside&folder_id=1&repo_url={}&branch=main&file_path=tide.lua",
        enc(&url)
    );
    assert!(
        server
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    for form in ["key=PLAIN&value=yes", "key=TOKEN&value=env-secret&secret=1"] {
        let (page, cookies) = authed_page(server, session, "/jobs/1/config");
        let token = csrf(&page);
        let saved = server.request(
            "POST",
            "/jobs/1/env",
            &cookies,
            &format!("csrf={token}&{form}"),
        );
        assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    }
    for form in [
        "name=api_key&value=param-secret&secret=1",
        "name=who&value=world",
    ] {
        let (page, cookies) = authed_page(server, session, "/jobs/1/config");
        let token = csrf(&page);
        let saved = server.request(
            "POST",
            "/jobs/1/overrides",
            &cookies,
            &format!("csrf={token}&{form}"),
        );
        assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    }
    let (page, cookies) = authed_page(server, session, "/jobs/1/config");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Inside&folder_id=1&repo_url={}&branch=main&file_path=tide.lua&timeout_secs=120&queue_cap=4&schedule={}&catch_up=1&notify_on_failure=1",
        enc(&url),
        enc("0 3 * * *")
    );
    let saved = server.request("POST", "/jobs/1/config", &cookies, &body);
    assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    let (page, cookies) = authed_page(server, session, "/settings");
    let token = csrf(&page);
    let saved = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=Europe%2FBerlin&max_concurrent=3&max_log_mb=20&retention_days=45"
        ),
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO settings (key, value, is_secret) VALUES ('ntfy_token', 'ntfy-secret', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
    });
    export_body(server, session, passphrase)
}

#[test]
fn export_can_be_imported_into_a_fresh_server_with_jobs_settings_and_secrets() {
    let source = Server::start("web_import_roundtrip_source");
    let source_session = source.complete_setup();
    let exported = create_export_fixture(&source, &source_session, "round-trip-pass");

    let target = Server::start("web_import_roundtrip_target");
    let session = target.complete_setup();
    let (page, cookies) = authed_page(&target, &session, "/settings");
    let token = csrf(&page);
    let wrong = target.request(
        "POST",
        "/import",
        &cookies,
        &format!("csrf={token}&passphrase=wrong&content={}", enc(&exported)),
    );
    assert!(wrong.starts_with("HTTP/1.1 200"), "{wrong}");
    assert!(
        wrong.contains("Wrong passphrase or corrupt export file."),
        "{wrong}"
    );
    assert_eq!(
        target
            .request("GET", "/jobs", &session, "")
            .matches("Inside")
            .count(),
        0
    );

    let (page, cookies) = authed_page(&target, &session, "/settings");
    let token = csrf(&page);
    let prepared = target.request(
        "POST",
        "/import",
        &cookies,
        &format!(
            "csrf={token}&passphrase=round-trip-pass&content={}",
            enc(&exported)
        ),
    );
    assert!(prepared.starts_with("HTTP/1.1 303"), "{prepared}");
    let location = header(&prepared, "location");
    assert!(location.starts_with("/import/"), "{location}");

    let (preview, cookies) = authed_page(&target, &session, &location);
    assert!(preview.contains("Import preview"), "{preview}");
    assert!(preview.contains("Folders to add"), "{preview}");
    assert!(preview.contains("Work"), "{preview}");
    assert!(
        preview.contains("Jobs to add") && preview.contains("Work/Inside"),
        "{preview}"
    );
    assert!(preview.contains("Settings to overwrite"), "{preview}");
    assert!(preview.contains("timezone"), "{preview}");
    assert!(preview.contains("ntfy_token"), "{preview}");
    assert!(preview.contains("3 secret values"), "{preview}");
    for secret in ["env-secret", "param-secret", "ntfy-secret"] {
        assert!(
            !preview.contains(secret),
            "secret leaked in preview: {secret}"
        );
    }

    let token = csrf(&preview);
    let merged = target.request(
        "POST",
        &format!("{location}/merge"),
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(merged.starts_with("HTTP/1.1 303"), "{merged}");
    assert_eq!(header(&merged, "location"), "/settings?imported=1");

    let settings = target.request("GET", "/settings?imported=1", &session, "");
    assert!(settings.contains("Import complete."), "{settings}");
    assert!(settings.contains("value=\"Europe/Berlin\""), "{settings}");
    assert!(
        settings
            .contains("name=\"max_concurrent\" type=\"number\" min=\"1\" max=\"256\" value=\"3\""),
        "{settings}"
    );
    assert!(settings.contains("value=\"45\""), "{settings}");

    let jobs = target.request("GET", "/jobs", &session, "");
    assert!(jobs.contains("Work") && jobs.contains("Inside"), "{jobs}");
    let job = target.request("GET", "/jobs/1", &session, "");
    assert!(job.contains("0 3 * * *"), "{job}");
    let config = target.request("GET", "/jobs/1/config", &session, "");
    for key in ["PLAIN", "TOKEN", "api_key", "who"] {
        assert!(config.contains(key), "missing {key}: {config}");
    }
    for secret in ["env-secret", "param-secret"] {
        assert!(
            !config.contains(secret),
            "secret leaked in config: {secret}"
        );
    }
    let token_restored: i64 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool =
            sqlx::SqlitePool::connect(&format!("sqlite:{}", target.data.join("tideci.db").display()))
                .await
                .unwrap();
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM settings WHERE key = 'ntfy_token' AND value = 'ntfy-secret' AND is_secret = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    });
    assert_eq!(token_restored, 1);

    let (run_page, cookies) = authed_page(&target, &session, "/jobs/1/run");
    let token = csrf(&run_page);
    let started = target.request(
        "POST",
        "/jobs/1/run",
        &cookies,
        &format!("csrf={token}&version="),
    );
    assert!(started.starts_with("HTTP/1.1 303"), "{started}");
    let run_location = header(&started, "location");
    let run_id: i64 = run_location.rsplit('/').next().unwrap().parse().unwrap();
    wait_for_run_page(&target, &session, run_id, "restored-secrets");
    let page = target.request("GET", &run_location, &session, "");
    assert!(page.contains("Passed"), "{page}");
}

#[test]
fn import_merge_overwrites_matching_jobs_and_keeps_unrelated_jobs() {
    let source = Server::start("web_import_merge_source");
    let source_session = source.complete_setup();
    let source_url = repo(
        "web_import_merge_source_repo",
        "return { steps = { { name = \"a\", run = { \"true\" } } } }\n",
    );
    let (page, cookies) = authed_page(&source, &source_session, "/folders/new");
    let token = csrf(&page);
    assert!(
        source
            .request(
                "POST",
                "/folders",
                &cookies,
                &format!("csrf={token}&name=Team&parent_id=")
            )
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&source, &source_session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Build&folder_id=1&repo_url={}&branch=main&file_path=tide.lua",
        enc(&source_url)
    );
    assert!(
        source
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    for (path, form) in [
        ("env", "key=FROM&value=source"),
        ("env", "key=TOKEN&value=source-secret&secret=1"),
        ("overrides", "name=who&value=source-world"),
    ] {
        let (page, cookies) = authed_page(&source, &source_session, "/jobs/1/config");
        let token = csrf(&page);
        let saved = source.request(
            "POST",
            &format!("/jobs/1/{path}"),
            &cookies,
            &format!("csrf={token}&{form}"),
        );
        assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    }
    let (page, cookies) = authed_page(&source, &source_session, "/jobs/1/config");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Build&folder_id=1&repo_url={}&branch=main&file_path=tide.lua&timeout_secs=99&queue_cap=4&schedule={}&catch_up=1&notify_on_failure=1",
        enc(&source_url),
        enc("0 4 * * *")
    );
    assert!(
        source
            .request("POST", "/jobs/1/config", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&source, &source_session, "/settings");
    let token = csrf(&page);
    let saved = source.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&base_url=https%3A%2F%2Fci.example.com&timezone=Asia%2FTokyo&max_concurrent=4&max_log_mb=50&retention_days=30"
        ),
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    let exported = export_body(&source, &source_session, "merge-pass");

    let target = Server::start("web_import_merge_target");
    let session = target.complete_setup();
    let (page, cookies) = authed_page(&target, &session, "/folders/new");
    let token = csrf(&page);
    assert!(
        target
            .request(
                "POST",
                "/folders",
                &cookies,
                &format!("csrf={token}&name=Team&parent_id=")
            )
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&target, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Build&folder_id=1&repo_url=file%3A%2F%2F%2Fold&branch=old&file_path=old.lua"
    );
    assert!(
        target
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let (page, cookies) = authed_page(&target, &session, "/jobs/new");
    let token = csrf(&page);
    let body = format!(
        "csrf={token}&name=Keep&folder_id=&repo_url=file%3A%2F%2F%2Fkeep&branch=main&file_path=tide.lua"
    );
    assert!(
        target
            .request("POST", "/jobs", &cookies, &body)
            .starts_with("HTTP/1.1 303")
    );
    let set = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args([
            "dev",
            "set-schedule",
            "Keep",
            "0 3 * * *",
            "--at",
            "2026-01-01T00:00:00Z",
        ])
        .env("TIDE_DATA_DIR", &target.data)
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    for (job, form) in [
        (1, "key=FROM&value=old"),
        (1, "key=OLD&value=stale"),
        (1, "name=who&value=old-world"),
        (2, "key=KEEP&value=stay"),
    ] {
        let (page, cookies) = authed_page(&target, &session, "/jobs/1/config");
        let token = csrf(&page);
        let path = if form.starts_with("name=") {
            format!("/jobs/{job}/overrides")
        } else {
            format!("/jobs/{job}/env")
        };
        let saved = target.request("POST", &path, &cookies, &format!("csrf={token}&{form}"));
        assert!(saved.starts_with("HTTP/1.1 303"), "{saved}");
    }

    let (page, cookies) = authed_page(&target, &session, "/settings");
    let token = csrf(&page);
    let prepared = target.request(
        "POST",
        "/import",
        &cookies,
        &format!(
            "csrf={token}&passphrase=merge-pass&content={}",
            enc(&exported)
        ),
    );
    assert!(prepared.starts_with("HTTP/1.1 303"), "{prepared}");
    let location = header(&prepared, "location");
    let (preview, cookies) = authed_page(&target, &session, &location);
    assert!(preview.contains("Jobs to update"), "{preview}");
    assert!(preview.contains("Team/Build"), "{preview}");
    assert!(
        preview.contains("<h2>Jobs to add</h2></div>\n<p class=\"hint\">None.</p>"),
        "{preview}"
    );
    assert!(!preview.contains("source-secret"), "{preview}");
    let token = csrf(&preview);
    let cancelled = target.request(
        "POST",
        &format!("{location}/cancel"),
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(cancelled.starts_with("HTTP/1.1 303"), "{cancelled}");
    assert!(
        target
            .request("GET", &location, &session, "")
            .starts_with("HTTP/1.1 404")
    );

    let (page, cookies) = authed_page(&target, &session, "/settings");
    let token = csrf(&page);
    let prepared = target.request(
        "POST",
        "/import",
        &cookies,
        &format!(
            "csrf={token}&passphrase=merge-pass&content={}",
            enc(&exported)
        ),
    );
    assert!(prepared.starts_with("HTTP/1.1 303"), "{prepared}");
    let location = header(&prepared, "location");
    let (preview, cookies) = authed_page(&target, &session, &location);
    let token = csrf(&preview);
    let merged = target.request(
        "POST",
        &format!("{location}/merge"),
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(merged.starts_with("HTTP/1.1 303"), "{merged}");
    assert!(header(&merged, "set-cookie").contains("Secure"), "{merged}");

    let config = target.request("GET", "/jobs/1/config", &session, "");
    assert!(config.contains("value=\"source\""), "{config}");
    assert!(
        !config.contains("OLD") && !config.contains("stale"),
        "{config}"
    );
    assert!(!config.contains("source-secret"), "{config}");
    assert!(config.contains("value=\"source-world\""), "{config}");
    assert!(!config.contains("old-world"), "{config}");
    assert!(config.contains("value=\"99\""), "{config}");
    assert!(config.contains("value=\"0 4 * * *\""), "{config}");
    assert!(config.contains("value=\"4\""), "{config}");
    let keep = target.request("GET", "/jobs/2/config", &session, "");
    assert!(
        keep.contains("Keep") && keep.contains("KEEP") && keep.contains("stay"),
        "{keep}"
    );
    assert!(keep.contains("value=\"main\""), "{keep}");
    let settings = target.request("GET", "/settings", &session, "");
    assert!(settings.contains("value=\"Asia/Tokyo\""), "{settings}");
    assert!(settings.contains("value=\"4\""), "{settings}");
    let keep_due: i64 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            target.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        sqlx::query_scalar("SELECT next_due_at FROM jobs WHERE id = 2")
            .fetch_one(&pool)
            .await
            .unwrap()
    });
    assert_eq!(
        keep_due % 86400,
        18 * 3600,
        "untouched scheduled job should move to 03:00 Asia/Tokyo"
    );
}

#[test]
fn job_and_folder_names_cannot_contain_path_syntax() {
    let server = Server::start("web_name_rules");
    let session = server.complete_setup();
    let (page, cookies) = authed_page(&server, &session, "/folders/new");
    let token = csrf(&page);
    let refused = server.request(
        "POST",
        "/folders",
        &cookies,
        &format!("csrf={token}&name=..&parent_id="),
    );
    assert!(refused.starts_with("HTTP/1.1 200"), "{refused}");
    assert!(
        refused.contains("folder name cannot be `.` or `..`"),
        "{refused}"
    );

    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let refused = server.request(
        "POST",
        "/jobs",
        &cookies,
        &format!(
            "csrf={token}&name=a%2Fb&folder_id=&repo_url=file%3A%2F%2F%2Fnope&branch=main&file_path=tide.lua"
        ),
    );
    assert!(refused.starts_with("HTTP/1.1 200"), "{refused}");
    assert!(refused.contains("job name cannot contain `/`"), "{refused}");

    let (page, cookies) = authed_page(&server, &session, "/jobs/new");
    let token = csrf(&page);
    let created = server.request(
        "POST",
        "/jobs",
        &cookies,
        &format!(
            "csrf={token}&name=Build&folder_id=&repo_url=file%3A%2F%2F%2Fnope&branch=main&file_path=tide.lua"
        ),
    );
    assert!(created.starts_with("HTTP/1.1 303"), "{created}");
    let (page, cookies) = authed_page(&server, &session, "/jobs/1/config");
    let token = csrf(&page);
    let refused = server.request(
        "POST",
        "/jobs/1/config",
        &cookies,
        &format!(
            "csrf={token}&name=..&folder_id=&repo_url=file%3A%2F%2F%2Fnope&branch=main&file_path=tide.lua&timeout_secs=1800"
        ),
    );
    assert!(refused.starts_with("HTTP/1.1 200"), "{refused}");
    assert!(
        refused.contains("job name cannot be `.` or `..`"),
        "{refused}"
    );
    let config = server.request("GET", "/jobs/1/config", &session, "");
    assert!(config.contains("value=\"Build\""), "{config}");
}

#[test]
fn notification_settings_validate_save_and_clear_the_token() {
    let server = Server::start("web_ntfy_settings");
    let session = server.complete_setup();
    let base = "base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30";
    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);

    let refused = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!("csrf={token}&{base}&ntfy_url=https%3A%2F%2Fntfy.sh"),
    );
    assert!(
        refused.contains("Enter both an ntfy server URL and topic"),
        "{refused}"
    );
    let refused = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!("csrf={token}&{base}&ntfy_url=ftp%3A%2F%2Fntfy.sh&ntfy_topic=tideci-alerts"),
    );
    assert!(refused.contains("http or https"), "{refused}");
    let refused = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!("csrf={token}&{base}&ntfy_url=https%3A%2F%2Fntfy.sh&ntfy_topic=bad%2Ftopic"),
    );
    assert!(refused.contains("ntfy topic"), "{refused}");

    let saved = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&{base}&ntfy_url=https%3A%2F%2Fntfy.sh&ntfy_topic=tideci-alerts&ntfy_token=top-secret"
        ),
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    assert!(
        !saved.contains("top-secret"),
        "token leaked into the page: {saved}"
    );
    assert!(saved.contains("Saved; leave blank to keep"), "{saved}");

    let token_row: (String, i64) = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        let value: String =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ntfy_token'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let secret: i64 =
            sqlx::query_scalar("SELECT is_secret FROM settings WHERE key = 'ntfy_token'")
                .fetch_one(&pool)
                .await
                .unwrap();
        (value, secret)
    });
    assert_eq!(token_row, ("top-secret".to_string(), 1));

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let saved = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&{base}&ntfy_url=https%3A%2F%2Fntfy.sh&ntfy_topic=tideci-alerts&ntfy_token="
        ),
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        let value: String =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ntfy_token'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(value, "top-secret");
    });

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let disabled = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!("csrf={token}&{base}&ntfy_url=&ntfy_topic=&ntfy_token="),
    );
    assert!(disabled.starts_with("HTTP/1.1 200"), "{disabled}");
    assert!(
        disabled.contains("Saved; leave blank to keep"),
        "{disabled}"
    );
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        let url: Option<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ntfy_url'")
                .fetch_optional(&pool)
                .await
                .unwrap();
        let topic: Option<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ntfy_topic'")
                .fetch_optional(&pool)
                .await
                .unwrap();
        let token_value: String =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ntfy_token'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(url, None);
        assert_eq!(topic, None);
        assert_eq!(token_value, "top-secret");
    });
    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let restored = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&{base}&ntfy_url=https%3A%2F%2Fntfy.sh&ntfy_topic=tideci-alerts&ntfy_token="
        ),
    );
    assert!(restored.starts_with("HTTP/1.1 200"), "{restored}");

    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let cleared = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&{base}&ntfy_url=https%3A%2F%2Fntfy.sh&ntfy_topic=tideci-alerts&clear_ntfy_token=1"
        ),
    );
    assert!(cleared.starts_with("HTTP/1.1 200"), "{cleared}");
    assert!(!cleared.contains("Saved; leave blank to keep"), "{cleared}");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            server.data.join("tideci.db").display()
        ))
        .await
        .unwrap();
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ntfy_token'")
                .fetch_optional(&pool)
                .await
                .unwrap();
        assert_eq!(value, None);
    });
}

#[test]
fn test_notification_button_uses_saved_settings() {
    let server = Server::start("web_ntfy_test");
    let session = server.complete_setup();
    let (page, cookies) = authed_page(&server, &session, "/settings");
    let token = csrf(&page);
    let refused = server.request(
        "POST",
        "/settings/test-notify",
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(
        refused.contains("Configure an ntfy server URL and topic first."),
        "{refused}"
    );

    let ntfy = support::FakeNtfy::start();
    let saved = server.request(
        "POST",
        "/settings",
        &cookies,
        &format!(
            "csrf={token}&base_url=http%3A%2F%2Flocalhost%3A8080&timezone=UTC&max_concurrent=2&max_log_mb=50&retention_days=30&ntfy_url={}&ntfy_topic=tideci-alerts",
            enc(&ntfy.url)
        ),
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    let sent = server.request(
        "POST",
        "/settings/test-notify",
        &cookies,
        &format!("csrf={token}"),
    );
    assert!(sent.contains("Test notification sent."), "{sent}");
    let requests = ntfy.wait_for(1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/tideci-alerts");
    assert_eq!(
        requests[0].header("Title"),
        Some("tideci: test notification")
    );
    assert_eq!(requests[0].header("Priority"), Some("3"));
    assert_eq!(requests[0].body, "This is a test notification from tideci.");
}
