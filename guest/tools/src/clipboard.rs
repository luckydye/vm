//! Serves the guest clipboard to the host on the `clipboard` virtio-console port.
//!
//! Frames are `[u32 len][u8 type][u32 paste][payload]`, little endian, where
//! `len` counts the payload (see src/clipboard.rs). Text copied here goes to
//! the host; the host pastes text or a PNG, and each paste is confirmed with
//! its number.
use crate::{poll_fd, write_all};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const PORT: &str = "/dev/virtio-ports/clipboard";
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const MAX_FRAME: usize = 16 * 1024 * 1024;
const HEADER: usize = 9;
const TEXT: u8 = 0;
const PNG: u8 = 1;
const PASTED: u8 = 2;

pub fn run() -> ! {
    loop {
        if let Err(error) = session() {
            eprintln!("varmint-clipboard-agent: {error}");
            crate::sleep(RETRY_INTERVAL);
        }
    }
}

fn find_port() -> io::Result<PathBuf> {
    let port = Path::new(PORT);
    if port.exists() {
        return Ok(port.to_path_buf());
    }
    for entry in fs::read_dir("/sys/class/virtio-ports")? {
        let entry = entry?;
        let name = fs::read_to_string(entry.path().join("name"))?;
        if name.trim() == "clipboard" {
            return Ok(Path::new("/dev").join(entry.file_name()));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "clipboard virtio-console port is not available",
    ))
}

fn session() -> io::Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err(io::Error::other("WAYLAND_DISPLAY is not set"));
    }
    let path = find_port()?;
    let mut port = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)?;
    let mut received = Vec::new();
    let mut last = read_clipboard();
    eprintln!("varmint-clipboard-agent: using {}", path.display());

    loop {
        if poll_fd(port.as_raw_fd(), libc::POLLIN, POLL_INTERVAL.as_millis() as i32)? != 0 {
            let mut chunk = [0u8; 65536];
            match port.read(&mut chunk) {
                Ok(0) => return Err(io::Error::other("the clipboard port closed")),
                Ok(count) => received.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            while received.len() >= HEADER {
                let length = u32::from_le_bytes(received[..4].try_into().unwrap()) as usize;
                let kind = received[4];
                let paste = u32::from_le_bytes(received[5..9].try_into().unwrap());
                if length > MAX_FRAME {
                    return Err(io::Error::other(format!("clipboard frame is too large: {length}")));
                }
                if received.len() < HEADER + length {
                    break;
                }
                let payload = received[HEADER..HEADER + length].to_vec();
                received.drain(..HEADER + length);
                write_clipboard(kind, &payload)?;
                last = read_clipboard();
                let mut answer = [0u8; HEADER];
                answer[4] = PASTED;
                answer[5..].copy_from_slice(&paste.to_le_bytes());
                write_all(port.as_raw_fd(), &answer)?;
            }
        }

        let payload = read_clipboard();
        if payload.is_none() || payload == last {
            continue;
        }
        let payload = payload.unwrap();
        if payload.len() > MAX_FRAME {
            eprintln!(
                "varmint-clipboard-agent: clipboard contents are too large: {}",
                payload.len()
            );
        } else {
            let mut frame = [0u8; HEADER];
            frame[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            frame[4] = TEXT;
            write_all(port.as_raw_fd(), &frame)?;
            write_all(port.as_raw_fd(), &payload)?;
        }
        last = Some(payload);
    }
}

fn read_clipboard() -> Option<Vec<u8>> {
    let output = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn write_clipboard(kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut command = Command::new("wl-copy");
    if payload.is_empty() {
        command.arg("--clear");
    } else if kind == PNG {
        command.args(["--type", "image/png"]);
    }
    // wl-copy forks and keeps serving the selection, so none of its output may be a pipe.
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if payload.is_empty() {
        drop(child.stdin.take());
    } else if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload)?;
    }
    child.wait()?;
    Ok(())
}
