//! Error reports from `vm ui`: the notice's button appends a failed run's
//! error to `errors.log` in the vm home, and, when the build has an endpoint,
//! also posts it in the query string there, with the build's token as the
//! bearer, so a stock nginx access log keeps it where `grep` finds it.

use crate::{instance, telemetry};
use serde_json::json;
#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt;
use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// The endpoint a build was made with, `None` when it was made without one.
const ENDPOINT: Option<&str> = option_env!("VM_ERROR_REPORT_URL");
/// The bearer token of that endpoint, when the build was made with one.
const TOKEN: Option<&str> = option_env!("VM_ERROR_REPORT_TOKEN");
/// A report must never keep the window waiting.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Whether this build has somewhere to post reports.
pub fn configured() -> bool {
    ENDPOINT.is_some_and(|url| !url.is_empty())
}

/// Where a filed report went besides the log.
pub enum Delivery {
    /// The build has no endpoint, or reports are not sent.
    Local,
    Sent,
    /// The log has it, but the endpoint did not get it.
    Failed(String),
}

/// A report in the log, and how its delivery went.
pub struct Filed {
    pub path: PathBuf,
    pub delivery: Delivery,
}

/// Appends `error` with what describes the build it happened in to
/// `errors.log` in the vm home, then, when `send` is set and the build has an
/// endpoint, posts it to that endpoint too.
pub fn record(error: &str, machine: Option<&str>, send: bool) -> Result<Filed, String> {
    let reported_at = telemetry::now();
    let line = json!({
        "error": error,
        "machine": machine,
        "version": env!("CARGO_PKG_VERSION"),
        "os": env::consts::OS,
        "arch": env::consts::ARCH,
        "reported_at": reported_at,
    })
    .to_string();
    let home = instance::home();
    fs::create_dir_all(&home).map_err(|error| format!("failed to create {}: {error}", home.display()))?;
    let path = home.join("errors.log");
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()))
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;

    let url = if send { ENDPOINT.filter(|url| !url.is_empty()) } else { None };
    let Some(url) = url else {
        return Ok(Filed { path, delivery: Delivery::Local });
    };
    // Spaces go as `+` to keep the log readable, and newlines as `%0A` to keep
    // a report on one line, as a form body would.
    let query = format!(
        "error={}&version={}&os={}&arch={}&reported_at={reported_at:.3}{}",
        encode(error),
        encode(env!("CARGO_PKG_VERSION")),
        encode(env::consts::OS),
        encode(env::consts::ARCH),
        machine.map_or_else(String::new, |machine| format!("&machine={}", encode(machine))),
    );
    let separator = if url.contains('?') { '&' } else { '?' };
    let token = TOKEN.filter(|token| !token.is_empty());
    let delivery = match post(&format!("{url}{separator}{query}"), token) {
        Ok(()) => Delivery::Sent,
        Err(error) => Delivery::Failed(error),
    };
    Ok(Filed { path, delivery })
}

/// Posts to `url` with curl's options in a temporary file rather than the
/// arguments, where `ps` would show the report and the token.
fn post(url: &str, token: Option<&str>) -> Result<(), String> {
    let mut config = format!(
        "url = {}\nrequest = \"POST\"\nmax-time = {}\nsilent\nshow-error\nfail\n",
        quote(url),
        TIMEOUT.as_secs()
    );
    if let Some(token) = token {
        config.push_str(&format!("header = {}\n", quote(&format!("authorization: Bearer {token}"))));
    }

    let path = env::temp_dir().join(format!("vm-error-report-{}.curl", uuid::Uuid::new_v4()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(config.as_bytes()))
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    let result = run(&path);
    let _ = fs::remove_file(&path);
    result
}

/// Runs curl with the config, then waits for it either way.
fn run(config: &Path) -> Result<(), String> {
    let mut command = Command::new("curl");
    command
        .arg("--config")
        .arg(config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // macOS posix_spawn rejects stdio pipes at or above OPEN_MAX (10240), and
    // virtio-fs pins a fd per guest directory, so the VM process gets there.
    // A closure makes std spawn with fork+exec, which has no such limit.
    #[cfg(target_os = "macos")]
    unsafe {
        command.pre_exec(|| Ok(()));
    }
    let output = command.output().map_err(|error| format!("failed to run curl: {error}"))?;
    if !output.status.success() {
        return Err(format!("curl failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(())
}

/// `value` as a query string parameter, with spaces as `+` and everything
/// else outside the unreserved set percent-encoded.
fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => encoded.push(byte as char),
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// A curl config value, quoted and escaped.
fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}
