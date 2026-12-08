//! `vm screen`: an interactive view of a VM's screen in the terminal.
//!
//! Frames are drawn with the Kitty graphics protocol. Input uses SGR mouse
//! reporting in pixel mode and the Kitty keyboard protocol, which reports
//! every key with press and release. Ghostty, Kitty and WezTerm implement
//! all three.

use crate::{
    keymap,
    protocol::{self, InputEvent},
    virtio::input::keys::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, KEY_LEFTALT, KEY_LEFTSHIFT, KEY_RIGHTALT, KEY_RIGHTSHIFT},
};
use crossterm::terminal;
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, Read, Write},
    os::{fd::FromRawFd, unix::ffi::OsStrExt},
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread,
    time::{Duration, Instant},
};

/// Frames alternate between two images, so the previous frame stays visible
/// until the next one is fully received and only then gets deleted.
const IMAGE_IDS: [u32; 2] = [1, 2];
const PLACEMENT_ID: u32 = 1;
/// How long to keep the drawn frame after the guest changed the display size,
/// whose first frames are the previous picture stretched or a cleared screen,
/// so the view does not flash before the guest has drawn again.
const RESIZE_SETTLE: Duration = Duration::from_millis(150);
/// Kitty keyboard flags: disambiguate keys, report releases, report all keys,
/// and report the text each key typed.
const KEYBOARD_FLAGS: u32 = 1 | 2 | 8 | 16;

/// Where the last frame is on screen, for mapping mouse positions.
#[derive(Clone, Copy)]
struct Geometry {
    image_width: u32,
    image_height: u32,
    /// Size of the drawn frame in terminal pixels.
    width: f64,
    height: f64,
}

/// A raw frame of the screen stream.
struct Frame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

enum Event {
    Frame(Frame),
    Resized,
    /// The user pressed Ctrl+].
    Quit,
    Closed,
}

/// Shows frames from `frames` until the user quits with Ctrl+], returning
/// `Ok`, or the VM stops. Keyboard and mouse input read from `keys` goes to
/// `input` as JSON lines, Ctrl+V first calls `paste`, and `resize` asks for a
/// display of the given size at the start and after each of `window_changes`.
/// The caller ends `frames` afterwards, whose reader waits for the next frame.
pub fn run(
    mut frames: impl Read + Send + 'static,
    mut input: impl Write + Send + 'static,
    mut paste: impl FnMut() -> io::Result<()> + Send + 'static,
    resize: impl FnMut(u32, u32) -> io::Result<()>,
    mut keys: impl Read + Send + 'static,
    window_changes: Receiver<()>,
) -> io::Result<()> {
    enter()?;
    let geometry = Arc::new(Mutex::new(None::<Geometry>));
    let (events, receiver) = channel();

    // Each thread ends once the viewer stopped listening.
    let frame_events = events.clone();
    thread::spawn(move || {
        loop {
            let event = match read_frame(&mut frames) {
                Ok(frame) => Event::Frame(frame),
                Err(_) => Event::Closed,
            };
            let closed = matches!(event, Event::Closed);
            if frame_events.send(event).is_err() || closed {
                return;
            }
        }
    });

    let resize_events = events.clone();
    thread::spawn(move || {
        for () in window_changes {
            if resize_events.send(Event::Resized).is_err() {
                return;
            }
        }
    });

    let input_geometry = geometry.clone();
    let quit_events = events;
    thread::spawn(move || {
        forward_input(&mut input, &mut paste, &input_geometry, &mut keys);
        let _ = quit_events.send(Event::Quit);
    });

    let result = show(&receiver, &geometry, resize);
    leave();
    result
}

fn show(
    receiver: &Receiver<Event>,
    geometry: &Mutex<Option<Geometry>>,
    mut resize: impl FnMut(u32, u32) -> io::Result<()>,
) -> io::Result<()> {
    let window = terminal_size()?;
    resize(u32::from(window.width), u32::from(window.height))?;
    let mut last = None;
    let mut drawn: Option<(u32, u32)> = None;
    let mut settle_at: Option<Instant> = None;
    let mut frames_drawn = 0usize;
    loop {
        // Wait for a frame, or for the guest to finish taking a new size.
        let event = match settle_at {
            Some(at) => match receiver.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("the VM stopped")),
            },
            None => Some(receiver.recv().map_err(|_| io::Error::other("the VM stopped"))?),
        };
        // Only the newest frame matters; older ones would just add latency.
        let mut resized = false;
        for event in event.into_iter().chain(receiver.try_iter()) {
            match event {
                Event::Frame(frame) => last = Some(frame),
                Event::Resized => resized = true,
                Event::Quit => return Ok(()),
                Event::Closed => return Err(io::Error::other("the VM stopped")),
            }
        }
        if resized {
            let window = terminal_size()?;
            resize(u32::from(window.width), u32::from(window.height))?;
        }
        let Some(frame) = &last else { continue };
        let size = (frame.width, frame.height);
        // The guest's first frames in a new mode are the previous picture
        // stretched or a cleared screen. Keep the drawn frame until it has
        // drawn again, and then show the newest.
        if settle_at.is_none() && drawn.is_some_and(|drawn| drawn != size) {
            settle_at = Some(Instant::now() + RESIZE_SETTLE);
        }
        if settle_at.is_some_and(|at| Instant::now() < at) {
            continue;
        }
        settle_at = None;
        drawn = Some(size);
        *geometry.lock().unwrap() = Some(draw(frame, frames_drawn)?);
        frames_drawn += 1;
    }
}

fn enter() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    // Alternate screen, hidden cursor, all mouse events in pixels, focus
    // changes, every key as an escape sequence with releases.
    write!(
        stdout,
        "\x1b[?1049h\x1b[?25l\x1b[?1003h\x1b[?1006h\x1b[?1016h\x1b[?1004h\x1b[>{KEYBOARD_FLAGS}u"
    )?;
    stdout.flush()
}

/// Gives the terminal back as it was.
pub fn leave() {
    let mut stdout = io::stdout();
    let _ = write!(
        stdout,
        "\x1b[<u\x1b[?1004l\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?25h\x1b[?1049l"
    );
    let _ = stdout.flush();
    let _ = terminal::disable_raw_mode();
}

/// Write end of the self-pipe the SIGWINCH handler signals through.
static WINDOW_CHANGE_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_sigwinch(_: libc::c_int) {
    let byte = 0u8;
    // Async-signal-safe; a full pipe already has a change pending.
    unsafe { libc::write(WINDOW_CHANGE_PIPE.load(Ordering::Relaxed), (&raw const byte).cast(), 1) };
}

/// Calls `changed` on a thread whenever the terminal window changes size.
pub fn on_window_change(changed: impl Fn() + Send + 'static) {
    let mut fds = [0; 2];
    assert!(unsafe { libc::pipe(fds.as_mut_ptr()) } == 0, "pipe failed: {}", io::Error::last_os_error());
    let [read_fd, write_fd] = fds;
    assert!(unsafe { libc::fcntl(write_fd, libc::F_SETFL, libc::O_NONBLOCK) } == 0);
    assert!(
        WINDOW_CHANGE_PIPE.swap(write_fd, Ordering::Relaxed) == -1,
        "on_window_change called twice"
    );
    let handler = on_sigwinch as extern "C" fn(libc::c_int);
    assert!(
        unsafe { libc::signal(libc::SIGWINCH, handler as libc::sighandler_t) } != libc::SIG_ERR,
        "failed to install the SIGWINCH handler"
    );

    thread::spawn(move || {
        let mut pipe = unsafe { File::from_raw_fd(read_fd) };
        let mut signals = [0u8; 64];
        while matches!(pipe.read(&mut signals), Ok(n) if n > 0) {
            changed();
        }
    });
}

/// The terminal size, which must include pixels.
fn terminal_size() -> io::Result<terminal::WindowSize> {
    let window = terminal::window_size()?;
    if window.width == 0 || window.height == 0 {
        return Err(io::Error::other(
            "the terminal does not report its size in pixels; use Ghostty, Kitty or WezTerm",
        ));
    }
    Ok(window)
}

/// Draws frame number `index` at the top left, scaled to fit the terminal,
/// into one of `IMAGE_IDS` and deletes the other one. The pixels go through a
/// temporary file, which the terminal reads and deletes, so frames need no
/// encoding or decoding.
fn draw(frame: &Frame, index: usize) -> io::Result<Geometry> {
    let window = terminal_size()?;
    let cell_width = f64::from(window.width) / f64::from(window.columns);
    let cell_height = f64::from(window.height) / f64::from(window.rows);
    let scale = (f64::from(window.width) / f64::from(frame.width))
        .min(f64::from(window.height) / f64::from(frame.height));
    let columns = ((f64::from(frame.width) * scale / cell_width).floor() as u32).max(1);
    let rows = ((f64::from(frame.height) * scale / cell_height).floor() as u32).max(1);
    let image_id = IMAGE_IDS[index % 2];
    let previous_id = IMAGE_IDS[1 - index % 2];

    // Terminals only read and delete temporary files with this in their name.
    let path = env::temp_dir().join(format!("tty-graphics-protocol-vm-{}-{index}", process::id()));
    fs::write(&path, &frame.rgb)?;

    let mut out = Vec::new();
    // Synchronized output, so the terminal shows the whole update at once.
    write!(
        out,
        "\x1b[?2026h\x1b[H\x1b_Ga=T,t=t,f=24,s={},v={},i={image_id},p={PLACEMENT_ID},c={columns},r={rows},C=1,q=2;{}\x1b\\",
        frame.width,
        frame.height,
        base64(path.as_os_str().as_bytes()),
    )?;
    write!(out, "\x1b_Ga=d,d=I,i={previous_id},q=2\x1b\\\x1b[?2026l")?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(&out)?;
    stdout.flush()?;

    // The terminal scales the image to exactly these cells.
    Ok(Geometry {
        image_width: frame.width,
        image_height: frame.height,
        width: f64::from(columns) * cell_width,
        height: f64::from(rows) * cell_height,
    })
}

/// Reads one frame of a screen stream.
fn read_frame(reader: &mut impl Read) -> io::Result<Frame> {
    let mut size = [0u8; 8];
    reader.read_exact(&mut size)?;
    let width = u32::from_le_bytes(size[..4].try_into().unwrap());
    let height = u32::from_le_bytes(size[4..].try_into().unwrap());
    let mut rgb = vec![0; width as usize * height as usize * 3];
    reader.read_exact(&mut rgb)?;
    Ok(Frame { width, height, rgb })
}

/// A control sequence from the terminal: `CSI params final`.
struct Sequence {
    params: String,
    final_byte: u8,
}

/// Splits raw terminal input into control sequences; other bytes are dropped,
/// since every key arrives as a sequence.
fn parse(buffer: &mut Vec<u8>) -> Vec<Sequence> {
    let mut sequences = Vec::new();
    loop {
        let Some(start) = buffer.iter().position(|&byte| byte == 0x1b) else {
            buffer.clear();
            return sequences;
        };
        buffer.drain(..start);
        if buffer.len() < 2 {
            return sequences;
        }
        if buffer[1] != b'[' {
            buffer.drain(..1);
            continue;
        }
        let Some(end) = buffer[2..].iter().position(|byte| (0x40..=0x7e).contains(byte)) else {
            return sequences;
        };
        let end = end + 2;
        sequences.push(Sequence {
            params: String::from_utf8_lossy(&buffer[2..end]).into_owned(),
            final_byte: buffer[end],
        });
        buffer.drain(..=end);
    }
}

/// Reads keyboard and mouse input until Ctrl+], then releases held keys.
/// Held keys are also released when the terminal loses focus, since their
/// releases then go elsewhere and would leave them stuck in the guest.
fn forward_input(
    input: &mut impl Write,
    paste: &mut impl FnMut() -> io::Result<()>,
    geometry: &Mutex<Option<Geometry>>,
    keys: &mut impl Read,
) {
    let mut held = BTreeSet::new();
    // Whether the guest's Caps Lock is on, to keep its Shift in step.
    let mut caps = false;
    let mut buffer = Vec::new();
    let mut bytes = [0u8; 4096];

    'reading: while let Ok(count @ 1..) = keys.read(&mut bytes) {
        buffer.extend_from_slice(&bytes[..count]);
        for sequence in parse(&mut buffer) {
            if sequence.params.is_empty() && sequence.final_byte == b'O' {
                for event in release(&mut held) {
                    if protocol::write_json(input, &event).is_err() {
                        return;
                    }
                }
                continue;
            }
            let events = match sequence.params.strip_prefix('<') {
                Some(mouse) => mouse_events(mouse, sequence.final_byte, *geometry.lock().unwrap()),
                None => match key_event(&sequence, &mut held, &mut caps) {
                    KeyAction::Quit => break 'reading,
                    KeyAction::Send(events) => events,
                    KeyAction::Paste(event) => {
                        if paste().is_err() {
                            break 'reading;
                        }
                        vec![event]
                    }
                    KeyAction::Ignore => Vec::new(),
                },
            };
            for event in events {
                if protocol::write_json(input, &event).is_err() {
                    return;
                }
            }
        }
    }

    for event in release(&mut held) {
        let _ = protocol::write_json(input, &event);
    }
}

fn release(held: &mut BTreeSet<u16>) -> Vec<InputEvent> {
    std::mem::take(held)
        .into_iter()
        .map(|code| InputEvent::Key { code, down: false })
        .collect()
}

enum KeyAction {
    Send(Vec<InputEvent>),
    /// Ctrl+V, which pastes the host clipboard before the key goes to the guest.
    Paste(InputEvent),
    Quit,
    Ignore,
}

/// `CSI number[:alternates] ; modifiers[:event] ; text final`, from the Kitty
/// keyboard protocol.
fn key_event(sequence: &Sequence, held: &mut BTreeSet<u16>, caps: &mut bool) -> KeyAction {
    let mut fields = sequence.params.split(';');
    let number = fields
        .next()
        .and_then(|field| field.split(':').next())
        .and_then(|number| number.parse().ok())
        .unwrap_or(1);
    let mut modifier_fields = fields.next().unwrap_or("1").split(':');
    let modifiers: u32 = modifier_fields.next().and_then(|value| value.parse().ok()).unwrap_or(1);
    let event: u32 = modifier_fields.next().and_then(|value| value.parse().ok()).unwrap_or(1);
    let text = if sequence.final_byte == b'u' {
        fields.next().and_then(text_character)
    } else {
        None
    };

    let ctrl = (modifiers - 1) & 4 != 0;
    if sequence.final_byte == b'u' && number == u32::from(b']') && ctrl && event == 1 {
        return KeyAction::Quit;
    }
    // Repeats come from the guest's own key repeat instead.
    if event == 2 {
        return KeyAction::Ignore;
    }
    let down = event != 3;
    // The Caps Lock key still goes to the guest; remember what it did there.
    if sequence.final_byte == b'u' && number == 57358 && down {
        *caps = !*caps;
    }

    // The typed text is the character of another host layout, unlike the
    // unshifted US code, so it maps to the guest's key for that character.
    let alt: Vec<u16> = held.iter().copied().filter(|&code| code == KEY_LEFTALT || code == KEY_RIGHTALT).collect();
    let shift = (modifiers - 1) & 1 != 0;
    let key_character = char::from_u32(number);
    let plain = match (shift, key_character) {
        (true, Some(character)) if character.is_ascii_alphabetic() => Some(character.to_ascii_uppercase()),
        _ => key_character,
    };
    let typed = text.filter(|&character| !ctrl && !character.is_control() && !character.is_whitespace());
    if let Some(character) = typed {
        // Alt that typed the character, as AltGr or Option does, must not
        // reach the guest; when the text matches the key, Alt is a shortcut.
        let shortcut = !alt.is_empty() && Some(character) == plain;
        if let Some((code, shift)) = keymap::char_key(character).filter(|_| !shortcut) {
            // Caps Lock inverts Shift for letters, both here and in the guest.
            let shift = shift ^ (*caps && character.is_ascii_alphabetic());
            if down {
                let mut events = character_events(code, shift, alt, held);
                // A pure text event, with key number 0, has no release of its own.
                match number {
                    0 => events.push(InputEvent::Key { code, down: false }),
                    _ => {
                        held.insert(code);
                    }
                }
                return KeyAction::Send(events);
            }
            held.remove(&code);
            return KeyAction::Send(vec![InputEvent::Key { code, down: false }]);
        }
        // Text outside the US layout would be a different key, so drop it.
        if !shortcut {
            return KeyAction::Ignore;
        }
    }

    let Some(code) = keymap::kitty_key(number, sequence.final_byte) else {
        return KeyAction::Ignore;
    };
    if down {
        held.insert(code);
    } else {
        held.remove(&code);
    }
    let key = InputEvent::Key { code, down };
    match sequence.final_byte == b'u' && number == u32::from(b'v') && ctrl && down {
        true => KeyAction::Paste(key),
        false => KeyAction::Send(vec![key]),
    }
}

/// The character of a `text-as-codepoints` field, when it is one code point.
fn text_character(text: &str) -> Option<char> {
    let mut points = text.split(':');
    let character = char::from_u32(points.next()?.parse().ok()?)?;
    points.next().is_none().then_some(character)
}

/// Presses `code`, first putting Shift and Alt into the state its US key needs
/// and afterwards back, since a host layout may type the character with other
/// modifiers. The keys in `alt` are held but did not type the character.
fn character_events(code: u16, shift: bool, alt: Vec<u16>, held: &BTreeSet<u16>) -> Vec<InputEvent> {
    let shifted: Vec<u16> = [KEY_LEFTSHIFT, KEY_RIGHTSHIFT].into_iter().filter(|code| held.contains(code)).collect();
    let press_shift = shift && shifted.is_empty();
    let release_shift = !shift && !shifted.is_empty();
    let mut events = Vec::with_capacity(3 + alt.len() * 2 + shifted.len() * 2);
    for code in &alt {
        events.push(InputEvent::Key { code: *code, down: false });
    }
    if release_shift {
        for code in &shifted {
            events.push(InputEvent::Key { code: *code, down: false });
        }
    }
    if press_shift {
        events.push(InputEvent::Key { code: KEY_LEFTSHIFT, down: true });
    }
    events.push(InputEvent::Key { code, down: true });
    if press_shift {
        events.push(InputEvent::Key { code: KEY_LEFTSHIFT, down: false });
    }
    if release_shift {
        for code in &shifted {
            events.push(InputEvent::Key { code: *code, down: true });
        }
    }
    for code in &alt {
        events.push(InputEvent::Key { code: *code, down: true });
    }
    events
}

/// `CSI < button ; x ; y M|m` with x and y in terminal pixels.
fn mouse_events(params: &str, final_byte: u8, geometry: Option<Geometry>) -> Vec<InputEvent> {
    let fields: Vec<&str> = params.split(';').collect();
    let (Some(geometry), [button, x, y]) = (geometry, fields.as_slice()) else {
        return Vec::new();
    };
    let (Ok(button), Ok(x), Ok(y)) = (button.parse::<u32>(), x.parse::<f64>(), y.parse::<f64>()) else {
        return Vec::new();
    };
    // Pixel coordinates are 1-based and relative to the top left, where the frame is.
    let (x, y) = (x - 1.0, y - 1.0);
    if x >= geometry.width || y >= geometry.height {
        return Vec::new();
    }
    let position = InputEvent::Move {
        x: (x / geometry.width * f64::from(geometry.image_width)) as u32,
        y: (y / geometry.height * f64::from(geometry.image_height)) as u32,
    };

    let button_bits = button & 0b11;
    if button & 64 != 0 {
        let (value, horizontal) = match button_bits {
            0 => (1.0, false),
            1 => (-1.0, false),
            2 => (-1.0, true),
            _ => (1.0, true),
        };
        return vec![position, InputEvent::Scroll { value, horizontal }];
    }
    if button & 32 != 0 || button_bits == 3 {
        return vec![position];
    }
    let button = match button_bits {
        0 => BTN_LEFT,
        1 => BTN_MIDDLE,
        _ => BTN_RIGHT,
    };
    vec![
        position,
        InputEvent::Button {
            button,
            down: final_byte == b'M',
        },
    ]
}

pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> shift & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
