//! Inside a VM: look at the VM's own screen in the terminal.
//!
//! The host's `vm` drives VMs from the machine it runs on. This is the guest's
//! copy, so it needs no VM name: it always means the VM it runs in.
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    os::fd::AsRawFd,
    process::{Command, Stdio},
    time::Instant,
};

/// Ctrl+] detaches, as in the host's `vm screen`.
const QUIT: u8 = 0x1d;
const IMAGE_IDS: [u32; 2] = [1, 2];
/// Kitty graphics protocol payloads are at most 4096 bytes per escape.
const PAYLOAD: usize = 4096;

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
         with the kitty graphics protocol (Ghostty, Kitty, WezTerm); Ctrl+]\n\
         detaches. `vm screenshot` saves one frame as a PNG (screen.png unless\n\
         FILE is given, or stdout for -).\n"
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

fn capture(environment: &BTreeMap<String, String>) -> Result<Vec<u8>, String> {
    let output = Command::new("grim")
        .args(["-t", "png", "-"])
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

fn waiting(seconds: f64) -> bool {
    let stdin = io::stdin();
    if unsafe { libc::isatty(stdin.as_raw_fd()) } != 1 {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
        return false;
    }
    let timeout = (seconds * 1000.0).clamp(0.0, i32::MAX as f64) as i32;
    let mut poll = libc::pollfd {
        fd: stdin.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut poll, 1, timeout) } <= 0 {
        return false;
    }
    let mut bytes = [0u8; 64];
    match stdin.lock().read(&mut bytes) {
        // A closed terminal ends the stream too.
        Ok(0) => true,
        Ok(count) => bytes[..count].contains(&QUIT),
        Err(_) => true,
    }
}

fn screen(args: &[String]) -> Result<(), String> {
    if unsafe { libc::isatty(io::stdout().as_raw_fd()) } != 1 {
        return Err("vm screen draws into a terminal".into());
    }
    let mut fps = 10u32;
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

    let mut stdout = io::stdout();
    let _ = stdout.write_all(b"\x1b[?1049h\x1b[?25l\x1b[2J");
    let _ = stdout.flush();

    let result = stream(&environment, fps);

    let _ = stdout.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?25h\x1b[?1049l");
    let _ = stdout.flush();
    if let Some(termios) = original {
        unsafe {
            libc::tcsetattr(stdin.as_raw_fd(), libc::TCSADRAIN, &termios);
        }
    }
    result
}

fn stream(environment: &BTreeMap<String, String>, fps: u32) -> Result<(), String> {
    let mut previous_id: Option<u32> = None;
    let mut last_png: Option<Vec<u8>> = None;
    let mut last_size: Option<(u16, u16, f64, f64)> = None;
    loop {
        let started = Instant::now();
        let size = terminal_size().map_err(|error| error.to_string())?;
        if last_size.is_some() && last_size != Some(size) {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(b"\x1b[2J");
            let _ = stdout.flush();
            last_png = None;
        }
        last_size = Some(size);
        let (columns, rows, cell_width, cell_height) = size;

        let png = capture(environment)?;
        if last_png.as_deref() != Some(png.as_slice()) {
            let (width, height) = png_size(&png)?;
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
        }
        let elapsed = started.elapsed().as_secs_f64();
        if waiting((1.0 / f64::from(fps) - elapsed).max(0.0)) {
            break;
        }
    }
    Ok(())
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
