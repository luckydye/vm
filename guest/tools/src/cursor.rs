//! Streams the pointer shape Hyprland shows, for `vm ui` to draw on the host.
use std::{
    fs,
    io::{self, Write},
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(50);
/// A line now and then closes a read the host no longer waits for once the
/// screen closed, and lets a reopened one catch up.
const HEARTBEAT: Duration = Duration::from_secs(5);

pub fn run() -> io::Result<()> {
    let runtime = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(runtime) => runtime,
        None => format!("/run/user/{}", unsafe { libc::getuid() }).into(),
    };
    let path = std::path::Path::new(&runtime).join("varmint-cursor");
    let mut last: Option<String> = None;
    let mut printed = Instant::now();
    let mut stdout = io::stdout();
    loop {
        let name = fs::read_to_string(&path)
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "default".into());
        if last.as_deref() != Some(name.as_str()) || printed.elapsed() >= HEARTBEAT {
            if writeln!(stdout, "{name}").is_err() || stdout.flush().is_err() {
                return Ok(());
            }
            last = Some(name);
            printed = Instant::now();
        }
        std::thread::sleep(POLL);
    }
}
