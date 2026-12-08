//! Inside a VM: look at and control the VM's own screen in the terminal.
//!
//! The host's `vm` drives VMs from the machine it runs on. This is the guest's
//! copy, so it needs no VM name: it always means the VM it runs in.
use crate::{
    input::{self, Frame},
    protocol::screen_handoff,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const IMAGE_IDS: [u32; 2] = [1, 2];
/// Kitty graphics protocol payloads are at most 4096 bytes per escape.
const PAYLOAD: usize = 4096;
/// How long to keep the drawn frame after the guest changed the display size,
/// whose first frames are the previous picture stretched or a cleared screen,
/// so the view does not flash before the guest has drawn again.
const RESIZE_SETTLE: Duration = Duration::from_millis(150);
/// How often the viewer checks for Ctrl+] while no frame arrives.
const QUIT_CHECK: Duration = Duration::from_millis(100);
/// How long the host's `vm run` has to answer a screen handoff.
const HANDOFF_TIMEOUT: Duration = Duration::from_millis(500);
/// How long the terminal keeps a size before the display takes it.
const RESIZE_DELAY: Duration = Duration::from_millis(300);

pub fn run(arguments: Vec<String>) -> i32 {
    let mut arguments = arguments.into_iter();
    let Some(command) = arguments.next() else {
        usage(&mut io::stdout());
        return 0;
    };
    let arguments: Vec<String> = arguments.collect();
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        usage(&mut io::stdout());
        return 0;
    }
    let result = match command.as_str() {
        "screen" => screen(&arguments),
        "screenshot" => screenshot(&arguments),
        _ => {
            eprintln!("vm: unknown command: {command}");
            usage(&mut io::stderr());
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("vm: {error}");
            1
        }
    }
}

fn usage(stream: &mut impl Write) {
    let _ = write!(
        stream,
        "usage: vm screen [--fps N]\n\
         \x20      vm screenshot [FILE]\n\
         \x20      vm help\n\
         \n\
         Inside a VM. `vm screen` streams this VM's screen into the terminal\n\
         with the kitty graphics protocol (Ghostty, Kitty, WezTerm); keys and\n\
         the mouse control the VM, and Ctrl+] detaches. `vm screenshot` saves\n\
         one frame as a PNG (screen.png unless FILE is given, or stdout for -).\n"
    );
}

fn wayland_environment() -> BTreeMap<String, String> {
    let mut environment = BTreeMap::new();
    let runtime =
        std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    environment.insert("XDG_RUNTIME_DIR".into(), runtime.clone());
    if let Ok(display) = std::env::var("WAYLAND_DISPLAY") {
        environment.insert("WAYLAND_DISPLAY".into(), display);
    } else if let Ok(entries) = fs::read_dir(&runtime) {
        let mut sockets: Vec<_> = entries
            .flatten()
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with("wayland-")
                    && !entry.file_name().to_string_lossy().ends_with(".lock")
            })
            .collect();
        if let Some(preferred) = sockets
            .iter()
            .find(|entry| entry.file_name().to_string_lossy() == "wayland-1")
        {
            environment.insert(
                "WAYLAND_DISPLAY".into(),
                preferred.file_name().to_string_lossy().into_owned(),
            );
        } else {
            sockets.sort_by_key(|entry| entry.metadata().and_then(|metadata| metadata.modified()).ok());
            if let Some(socket) = sockets.last() {
                environment.insert(
                    "WAYLAND_DISPLAY".into(),
                    socket.file_name().to_string_lossy().into_owned(),
                );
            }
        }
    }
    environment
}

/// A PNG of the screen. The fastest compression level takes about half the
/// time of grim's default for a slightly larger image, and the terminal
/// decodes either just as fast.
fn capture(environment: &BTreeMap<String, String>) -> Result<Vec<u8>, String> {
    let output = Command::new("grim")
        .args(["-t", "png", "-l", "1", "-"])
        .envs(environment)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(output.stdout)
}

fn png_size(png: &[u8]) -> Result<(u32, u32), String> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return Err("grim did not return a PNG".into());
    }
    Ok((
        u32::from_be_bytes(png[16..20].try_into().unwrap()),
        u32::from_be_bytes(png[20..24].try_into().unwrap()),
    ))
}

fn terminal_size() -> io::Result<(u16, u16, f64, f64)> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Without pixel sizes, assume the usual 1:2 cell.
    let cell_width = if size.ws_xpixel > 0 && size.ws_col > 0 {
        f64::from(size.ws_xpixel) / f64::from(size.ws_col)
    } else {
        8.0
    };
    let cell_height = if size.ws_ypixel > 0 && size.ws_row > 0 {
        f64::from(size.ws_ypixel) / f64::from(size.ws_row)
    } else {
        16.0
    };
    Ok((size.ws_col, size.ws_row, cell_width, cell_height))
}

fn draw(image_id: u32, previous_id: Option<u32>, columns: u32, rows: u32, png: &[u8]) -> io::Result<()> {
    let encoded = base64(png);
    let header = format!("\x1b_Ga=T,f=100,i={image_id},q=2,C=1,c={columns},r={rows}");
    let mut out = Vec::with_capacity(encoded.len() + 128);
    out.extend_from_slice(b"\x1b[?2026h\x1b[H");
    let mut chunks = encoded.chunks(PAYLOAD).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        let more = u8::from(chunks.peek().is_some());
        if first {
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(format!(",m={more};").as_bytes());
            first = false;
        } else {
            out.extend_from_slice(format!("\x1b_Gm={more};").as_bytes());
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    if let Some(previous_id) = previous_id {
        out.extend_from_slice(format!("\x1b_Ga=d,d=I,i={previous_id},q=2\x1b\\").as_bytes());
    }
    out.extend_from_slice(b"\x1b[?2026l");
    let mut stdout = io::stdout();
    stdout.write_all(&out)?;
    stdout.flush()
}

fn base64(bytes: &[u8]) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[((value >> 18) & 0x3f) as usize]);
        out.push(TABLE[((value >> 12) & 0x3f) as usize]);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 0x3f) as usize]
        } else {
            b'='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 0x3f) as usize]
        } else {
            b'='
        });
    }
    out
}

fn screen(args: &[String]) -> Result<(), String> {
    if unsafe { libc::isatty(io::stdout().as_raw_fd()) } != 1 {
        return Err("vm screen draws into a terminal".into());
    }
    let mut fps = 30u32;
    match args {
        [] => {}
        [flag, value] if flag == "--fps" => {
            fps = value.parse().map_err(|_| format!("invalid --fps: {value}"))?;
            if fps < 1 {
                return Err("--fps must be at least 1".into());
            }
        }
        _ => return Err("usage: vm screen [--fps N]".into()),
    }

    let environment = wayland_environment();
    let stdin = io::stdin();
    let interactive = unsafe { libc::isatty(stdin.as_raw_fd()) } == 1;
    let original = if interactive {
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(stdin.as_raw_fd(), &mut termios) } != 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let mut cbreak = termios;
        cbreak.c_lflag &= !(libc::ICANON | libc::ECHO);
        cbreak.c_cc[libc::VMIN] = 1;
        cbreak.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(stdin.as_raw_fd(), libc::TCSAFLUSH, &cbreak) } != 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Some(termios)
    } else {
        None
    };

    // Through the host's `vm run`, the host shows the screen, far faster than
    // images of it pushed through the session. Elsewhere this draws it.
    if let Some(termios) = original {
        let handed_off = hand_off();
        if !matches!(handed_off, Ok(false)) {
            unsafe { libc::tcsetattr(stdin.as_raw_fd(), libc::TCSADRAIN, &termios) };
            return handed_off.map(drop);
        }
    }

    let mut stdout = io::stdout();
    let _ = stdout.write_all(b"\x1b[?1049h\x1b[?25l\x1b[2J\x1b[?1003h\x1b[?1006h\x1b[?1016h");
    let _ = stdout.flush();
    let input = input::Input::start(environment.clone());

    let result = stream(&environment, fps, &input);

    let _ = stdout.write_all(b"\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?25h\x1b[?1049l");
    let _ = stdout.flush();
    if let Some(termios) = original {
        unsafe {
            libc::tcsetattr(stdin.as_raw_fd(), libc::TCSADRAIN, &termios);
        }
    }
    result
}

/// Asks the host's `vm run` to show the screen, see [`screen_handoff`].
/// Returns whether it did, and then once the user left it; without a
/// `vm run` on the other end of the terminal nothing answers.
fn hand_off() -> Result<bool, String> {
    let mut stdout = io::stdout();
    stdout
        .write_all(screen_handoff::REQUEST)
        .and_then(|()| stdout.flush())
        .map_err(|error| error.to_string())?;
    let mut received = Vec::new();
    if !receive(&mut received, screen_handoff::SHOWN, Some(Instant::now() + HANDOFF_TIMEOUT))? {
        return Ok(false);
    }
    receive(&mut received, screen_handoff::DONE, None)?;
    Ok(true)
}

/// Reads the terminal until `sequence` arrived, dropping what came before
/// it, or until `deadline` passed, returning false.
fn receive(received: &mut Vec<u8>, sequence: &[u8], deadline: Option<Instant>) -> Result<bool, String> {
    loop {
        if let Some(at) = received.windows(sequence.len()).position(|window| window == sequence) {
            received.drain(..at + sequence.len());
            return Ok(true);
        }
        let timeout = match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()).as_millis() as i32,
            None => -1,
        };
        if crate::poll_fd(0, libc::POLLIN, timeout).map_err(|error| error.to_string())? == 0 {
            return Ok(false);
        }
        let mut chunk = [0u8; 4096];
        let count = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
        match count {
            ..0 => return Err(io::Error::last_os_error().to_string()),
            0 => return Err("the terminal closed".into()),
            count => received.extend_from_slice(&chunk[..count as usize]),
        }
    }
}

/// Captures on a thread of its own, so grim takes the next frame while the
/// terminal receives this one, instead of one waiting for the other.
fn stream(environment: &BTreeMap<String, String>, fps: u32, input: &input::Input) -> Result<(), String> {
    let interval = Duration::from_secs(1) / fps;
    thread::scope(|scope| {
        // One frame waits at most, so a slow terminal gets fresh frames, not a backlog.
        let (sender, frames) = mpsc::sync_channel(1);
        scope.spawn(move || {
            loop {
                let started = Instant::now();
                let png = capture(environment);
                let failed = png.is_err();
                // The viewer quit and dropped its end.
                if sender.send(png).is_err() || failed {
                    return;
                }
                thread::sleep(interval.saturating_sub(started.elapsed()));
            }
        });
        show(frames, input, &Display::open(environment)?)
    })
}

/// Draws the frames of [`stream`] until the user quits.
fn show(frames: mpsc::Receiver<Result<Vec<u8>, String>>, input: &input::Input, display: &Display) -> Result<(), String> {
    let mut previous_id: Option<u32> = None;
    let mut last_png: Option<Vec<u8>> = None;
    let mut drawn_size: Option<(u32, u32)> = None;
    let mut settle_at: Option<Instant> = None;
    let mut last_size: Option<(u16, u16, f64, f64)> = None;
    let mut redraw = false;
    // The display takes the terminal's shape at once, and again once a resize
    // of the terminal stopped, so dragging it does not modeset on every step.
    let mut fit_at = Some(Instant::now());
    while !input.quit() {
        let size = terminal_size().map_err(|error| error.to_string())?;
        if last_size.is_some() && last_size != Some(size) {
            // The placement keeps its cells, so drawing again fits the frame to
            // the new terminal without clearing the one that is up.
            redraw = true;
            fit_at = Some(Instant::now() + RESIZE_DELAY);
        }
        last_size = Some(size);
        let (columns, rows, cell_width, cell_height) = size;
        if fit_at.is_some_and(|at| Instant::now() >= at) {
            fit_at = None;
            display.fit(f64::from(columns) * cell_width, f64::from(rows) * cell_height)?;
        }
        let png = match frames.recv_timeout(QUIT_CHECK) {
            Ok(png) => png?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => unreachable!("the capture thread sends why it stopped"),
        };

        let (width, height) = png_size(&png)?;
        // The guest's first frames in a new mode are the previous picture
        // stretched or a cleared screen. Keep the drawn frame until it has
        // drawn again, and then show the newest.
        if drawn_size.is_some_and(|drawn| drawn != (width, height)) {
            settle_at.get_or_insert(Instant::now() + RESIZE_SETTLE);
        }
        if settle_at.is_none_or(|at| Instant::now() >= at) {
            settle_at = None;
            if redraw || last_png.as_deref() != Some(png.as_slice()) {
                let fit = (f64::from(columns) * cell_width / f64::from(width))
                    .min(f64::from(rows) * cell_height / f64::from(height));
                let image_columns = ((f64::from(width) * fit / cell_width) as u32).max(1);
                let image_rows = ((f64::from(height) * fit / cell_height) as u32).max(1);
                let image_id = if previous_id == Some(IMAGE_IDS[1]) {
                    IMAGE_IDS[0]
                } else {
                    IMAGE_IDS[1]
                };
                draw(image_id, previous_id, image_columns, image_rows, &png).map_err(|error| error.to_string())?;
                previous_id = Some(image_id);
                last_png = Some(png);
                drawn_size = Some((width, height));
                redraw = false;
                input.set_frame(Frame {
                    terminal_width: f64::from(image_columns) * cell_width,
                    terminal_height: f64::from(image_rows) * cell_height,
                    width,
                    height,
                });
            }
        }
    }
    Ok(())
}

/// The guest's display, which `vm screen` shapes like the terminal showing it,
/// as `vm ui` and the host's `vm screen` do with their windows.
struct Display {
    socket: PathBuf,
    name: String,
    refresh: f64,
    /// The pixel count the display keeps whatever its shape, the one it had
    /// when the viewer started.
    pixels: f64,
}

impl Display {
    fn open(environment: &BTreeMap<String, String>) -> Result<Self, String> {
        let socket = hyprland_socket(environment)?;
        let monitors: serde_json::Value = serde_json::from_str(&hyprland(&socket, "j/monitors")?)
            .map_err(|error| format!("Hyprland listed its monitors as invalid JSON: {error}"))?;
        let monitor = monitors.get(0).ok_or("Hyprland has no monitor")?;
        let field = |name: &str| monitor[name].as_f64().ok_or_else(|| format!("Hyprland's monitor has no {name}"));
        Ok(Self {
            name: monitor["name"].as_str().ok_or("Hyprland's monitor has no name")?.to_owned(),
            refresh: field("refreshRate")?,
            pixels: field("width")? * field("height")?,
            socket,
        })
    }

    /// Takes the shape of a terminal of `width` by `height` pixels. Both sides
    /// are even, since the host encodes chroma in 2x2 blocks.
    fn fit(&self, width: f64, height: f64) -> Result<(), String> {
        let scale = (self.pixels / (width * height)).sqrt();
        let side = |value: f64| ((value * scale) as u32).max(2) & !1;
        let command = format!(
            "keyword monitor {},{}x{}@{},0x0,1",
            self.name,
            side(width),
            side(height),
            self.refresh
        );
        match hyprland(&self.socket, &command)?.trim() {
            "ok" => Ok(()),
            reply => Err(format!("Hyprland did not resize the display: {reply}")),
        }
    }
}

/// Hyprland's control socket. Sessions from the host do not descend from
/// Hyprland, so they may lack its instance signature; the guest runs one.
fn hyprland_socket(environment: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    let runtime = Path::new(environment.get("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    if let Ok(signature) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let path = runtime.join("hypr").join(signature).join(".socket.sock");
        if path.exists() {
            return Ok(path);
        }
    }
    fs::read_dir(runtime.join("hypr"))
        .map_err(|error| format!("Hyprland is not running: {error}"))?
        .flatten()
        .map(|entry| entry.path().join(".socket.sock"))
        .find(|path| path.exists())
        .ok_or_else(|| "Hyprland is not running".to_owned())
}

/// Sends `command` to Hyprland and returns its reply.
fn hyprland(socket: &Path, command: &str) -> Result<String, String> {
    let fail = |error: io::Error| format!("Hyprland: {error}");
    let mut stream = UnixStream::connect(socket).map_err(fail)?;
    stream.write_all(command.as_bytes()).map_err(fail)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(fail)?;
    Ok(reply)
}

fn screenshot(args: &[String]) -> Result<(), String> {
    if args.len() > 1 {
        return Err("usage: vm screenshot [FILE]".into());
    }
    let path = args.first().map(String::as_str).unwrap_or("screen.png");
    let environment = wayland_environment();
    let status = if path == "-" {
        Command::new("grim")
            .args(["-t", "png", "-"])
            .envs(&environment)
            .status()
            .map_err(|error| error.to_string())?
    } else {
        let status = Command::new("grim")
            .arg(path)
            .envs(&environment)
            .status()
            .map_err(|error| error.to_string())?;
        if status.success() {
            println!("{path}");
        }
        status
    };
    if status.success() {
        Ok(())
    } else {
        Err(format!("grim exited with {status}"))
    }
}
