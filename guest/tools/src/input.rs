//! Sends the terminal's keyboard and mouse to the guest's Wayland compositor.
//!
//! [`crate::vm`] draws the guest's own screen; this is the other half. Keys
//! go through wtype's virtual keyboard, buttons and the wheel through
//! wlrctl's virtual pointer, and the pointer moves absolutely through
//! Hyprland's socket.
use crate::poll_fd;
use std::{
    collections::BTreeMap,
    env,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// The last frame: where the image is in terminal pixels, and its pixel size.
#[derive(Clone, Copy)]
pub struct Frame {
    pub terminal_width: f64,
    pub terminal_height: f64,
    pub width: u32,
    pub height: u32,
}

pub struct Input {
    frame: Arc<Mutex<Option<Frame>>>,
    quit: Arc<AtomicBool>,
}

impl Input {
    /// Starts reading the terminal. The caller has already put it in cbreak
    /// mode, and enabled the mouse reporting these events need.
    pub fn start(environment: BTreeMap<String, String>) -> Self {
        let frame = Arc::new(Mutex::new(None));
        let quit = Arc::new(AtomicBool::new(false));
        let thread_frame = Arc::clone(&frame);
        let thread_quit = Arc::clone(&quit);
        thread::spawn(move || read(environment, thread_frame, thread_quit));
        Self { frame, quit }
    }

    pub fn set_frame(&self, frame: Frame) {
        *self.frame.lock().unwrap() = Some(frame);
    }

    pub fn quit(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }
}

fn read(environment: BTreeMap<String, String>, frame: Arc<Mutex<Option<Frame>>>, quit: Arc<AtomicBool>) {
    let mut stdin = io::stdin();
    let mut buffer = Vec::new();
    let mut bytes = [0u8; 4096];
    loop {
        let count = match stdin.read(&mut bytes) {
            Ok(0) => {
                quit.store(true, Ordering::Relaxed);
                return;
            }
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        buffer.extend_from_slice(&bytes[..count]);
        if !consume(&mut buffer, &environment, &frame, &quit) {
            return;
        }
    }
}

/// Handles the complete sequences in `buffer`, leaving an unfinished one for
/// the next read. Returns false when the viewer should stop.
fn consume(
    buffer: &mut Vec<u8>,
    environment: &BTreeMap<String, String>,
    frame: &Mutex<Option<Frame>>,
    quit: &AtomicBool,
) -> bool {
    while !buffer.is_empty() {
        match buffer[0] {
            0x1b => {
                if buffer.len() == 1 {
                    // A lone Escape: give a sequence a moment to arrive, then
                    // treat it as the key. Otherwise return so the next read
                    // brings the rest of the sequence in.
                    if poll_fd(0, libc::POLLIN, 20).unwrap_or(0) == 0 {
                        key(environment, "Escape");
                        buffer.clear();
                        continue;
                    }
                    return true;
                }
                match buffer[1] {
                    b'[' => {
                        let Some(end) = buffer
                            .iter()
                            .skip(2)
                            .position(|byte| (0x40..=0x7e).contains(byte))
                            .map(|index| index + 2)
                        else {
                            return true;
                        };
                        let parameters = buffer[2..end].to_vec();
                        let final_byte = buffer[end];
                        buffer.drain(..=end);
                        csi(&parameters, final_byte, environment, frame);
                    }
                    b'O' => {
                        if buffer.len() < 3 {
                            return true;
                        }
                        let name = match buffer[2] {
                            b'A' => "Up",
                            b'B' => "Down",
                            b'C' => "Right",
                            b'D' => "Left",
                            b'H' => "Home",
                            b'F' => "End",
                            b'M' => "Return",
                            b'P' => "F1",
                            b'Q' => "F2",
                            b'R' => "F3",
                            b'S' => "F4",
                            _ => "Escape",
                        };
                        buffer.drain(..3);
                        key(environment, name);
                    }
                    _ => {
                        let Some((length, character)) = character(&buffer[1..]) else {
                            return true;
                        };
                        buffer.drain(..=length);
                        if !character.is_control() {
                            modified(environment, &["alt"], &character.to_string());
                        }
                    }
                }
            }
            byte if byte < 0x20 || byte == 0x7f => {
                buffer.remove(0);
                if !control(byte, environment, quit) {
                    return false;
                }
            }
            _ => {
                let end = buffer
                    .iter()
                    .position(|&byte| byte < 0x20 || byte == 0x7f)
                    .unwrap_or(buffer.len());
                match std::str::from_utf8(&buffer[..end]) {
                    Ok(text) => {
                        type_text(environment, text);
                        buffer.drain(..end);
                    }
                    Err(error) => {
                        let valid = error.valid_up_to();
                        if valid > 0 {
                            type_text(environment, std::str::from_utf8(&buffer[..valid]).unwrap());
                            buffer.drain(..valid);
                        } else if error.error_len().is_some() {
                            buffer.remove(0);
                        } else {
                            return true;
                        }
                    }
                }
            }
        }
    }
    true
}

fn character(bytes: &[u8]) -> Option<(usize, char)> {
    let first = *bytes.first()?;
    let length = match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Some((1, '\u{fffd}')),
    };
    let text = std::str::from_utf8(bytes.get(..length)?).ok()?;
    text.chars().next().map(|character| (length, character))
}

fn control(byte: u8, environment: &BTreeMap<String, String>, quit: &AtomicBool) -> bool {
    match byte {
        0x1d => {
            quit.store(true, Ordering::Relaxed);
            return false;
        }
        0x0d | 0x0a => key(environment, "Return"),
        0x09 => key(environment, "Tab"),
        0x7f | 0x08 => key(environment, "BackSpace"),
        0x01..=0x1a => modified(
            environment,
            &["ctrl"],
            &((b'a' + byte - 1) as char).to_string(),
        ),
        0x1c => modified(environment, &["ctrl"], "\\"),
        0x1e => modified(environment, &["ctrl"], "^"),
        0x1f => modified(environment, &["ctrl"], "_"),
        _ => {}
    }
    true
}

fn csi(
    parameters: &[u8],
    final_byte: u8,
    environment: &BTreeMap<String, String>,
    frame: &Mutex<Option<Frame>>,
) {
    let parameters = std::str::from_utf8(parameters).unwrap_or("");
    if final_byte == b'M' || final_byte == b'm' {
        if let Some(parameters) = parameters.strip_prefix('<') {
            mouse(parameters, final_byte == b'M', environment, frame);
        }
        return;
    }
    if parameters.starts_with('?') {
        return;
    }
    let mut parts = parameters.split(';');
    let first: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    let modifiers: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(1);
    let name = match (final_byte, first) {
        (b'~', 1) => "Home",
        (b'~', 2) => "Insert",
        (b'~', 3) => "Delete",
        (b'~', 4) => "End",
        (b'~', 5) => "Page_Up",
        (b'~', 6) => "Page_Down",
        (b'~', 11) => "F1",
        (b'~', 12) => "F2",
        (b'~', 13) => "F3",
        (b'~', 14) => "F4",
        (b'~', 15) => "F5",
        (b'~', 17) => "F6",
        (b'~', 18) => "F7",
        (b'~', 19) => "F8",
        (b'~', 20) => "F9",
        (b'~', 21) => "F10",
        (b'~', 23) => "F11",
        (b'~', 24) => "F12",
        (b'A', _) => "Up",
        (b'B', _) => "Down",
        (b'C', _) => "Right",
        (b'D', _) => "Left",
        (b'H', _) => "Home",
        (b'F', _) => "End",
        (b'Z', _) => {
            modified(environment, &["shift"], "Tab");
            return;
        }
        _ => return,
    };
    modified_key(environment, name, modifiers);
}

fn modified_key(environment: &BTreeMap<String, String>, name: &str, modifiers: u32) {
    let bits = modifiers.saturating_sub(1);
    let mut names = Vec::new();
    for (bit, modifier) in [
        (1, "shift"),
        (2, "alt"),
        (4, "ctrl"),
        (8, "super"),
        (16, "hyper"),
        (32, "meta"),
    ] {
        if bits & bit != 0 {
            names.push(modifier);
        }
    }
    match names.is_empty() {
        true => key(environment, name),
        false => modified(environment, &names, name),
    }
}

fn mouse(
    parameters: &str,
    press: bool,
    environment: &BTreeMap<String, String>,
    frame: &Mutex<Option<Frame>>,
) {
    let mut parts = parameters.split(';');
    let (Some(button), Some(x), Some(y)) = (
        parts.next().and_then(|part| part.parse::<u32>().ok()),
        parts.next().and_then(|part| part.parse::<f64>().ok()),
        parts.next().and_then(|part| part.parse::<f64>().ok()),
    ) else {
        return;
    };
    let frame = *frame.lock().unwrap();
    let Some(frame) = frame else {
        return;
    };
    let x = x - 1.0;
    let y = y - 1.0;
    if x < 0.0 || y < 0.0 || x >= frame.terminal_width || y >= frame.terminal_height {
        return;
    }
    let x = (x / frame.terminal_width * f64::from(frame.width)) as i32;
    let y = (y / frame.terminal_height * f64::from(frame.height)) as i32;
    move_cursor(environment, x, y);
    if button & 64 != 0 {
        let (dx, dy) = match button & 3 {
            0 => (0, -1),
            1 => (0, 1),
            2 => (-1, 0),
            _ => (1, 0),
        };
        scroll(environment, dx, dy);
    } else if press && button & 32 == 0 {
        let name = match button & 3 {
            0 => "left",
            1 => "middle",
            2 => "right",
            _ => return,
        };
        click(environment, name);
    }
}

fn move_cursor(environment: &BTreeMap<String, String>, x: i32, y: i32) {
    let Some(path) = hyprland_socket(environment) else {
        return;
    };
    let Ok(mut socket) = UnixStream::connect(path) else {
        return;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
    if socket
        .write_all(format!("dispatch movecursor {x} {y}").as_bytes())
        .is_err()
    {
        return;
    }
    let mut reply = [0u8; 256];
    let _ = socket.read(&mut reply);
}

fn hyprland_socket(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    let runtime = Path::new(environment.get("XDG_RUNTIME_DIR")?);
    if let Ok(signature) = env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let path = runtime.join("hypr").join(signature).join(".socket.sock");
        if path.exists() {
            return Some(path);
        }
    }
    for entry in std::fs::read_dir(runtime.join("hypr")).ok()?.flatten() {
        let path = entry.path().join(".socket.sock");
        if path.exists() {
            return Some(path);
        }
    }
    None
}

fn type_text(environment: &BTreeMap<String, String>, text: &str) {
    if !text.is_empty() {
        run(environment, "wtype", &["--", text]);
    }
}

fn key(environment: &BTreeMap<String, String>, name: &str) {
    run(environment, "wtype", &["-k", name]);
}

fn modified(environment: &BTreeMap<String, String>, modifiers: &[&str], name: &str) {
    let mut arguments = Vec::new();
    for modifier in modifiers {
        arguments.push("-M".to_string());
        arguments.push((*modifier).to_string());
    }
    arguments.push("-k".to_string());
    arguments.push(name.to_string());
    for modifier in modifiers.iter().rev() {
        arguments.push("-m".to_string());
        arguments.push((*modifier).to_string());
    }
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    run(environment, "wtype", &arguments);
}

fn click(environment: &BTreeMap<String, String>, button: &str) {
    run(environment, "wlrctl", &["pointer", "click", button]);
}

fn scroll(environment: &BTreeMap<String, String>, dx: i32, dy: i32) {
    let dx = dx.to_string();
    let dy = dy.to_string();
    run(environment, "wlrctl", &["pointer", "scroll", &dx, &dy]);
}

fn run(environment: &BTreeMap<String, String>, program: &str, arguments: &[&str]) {
    let _ = Command::new(program)
        .args(arguments)
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
