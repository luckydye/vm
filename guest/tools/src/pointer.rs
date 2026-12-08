//! A virtual pointer of the guest's compositor through zwlr_virtual_pointer_v1:
//! the agent scrolls by pixels with it, since evdev devices only know wheel
//! notches, and the in-guest `vm screen` moves and clicks with it. Every event
//! ends its pointer frame, as Xwayland holds back a move until the frame ends
//! and a button would otherwise land where the pointer was.
//!
//! Speaks the Wayland wire protocol: messages are a u32 object id, a u32 of
//! the size in bytes above the opcode and then the arguments, native endian.
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    sync::mpsc,
    time::{Duration, Instant},
};

const INTERFACE: &str = "zwlr_virtual_pointer_manager_v1";
const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const MANAGER: u32 = 4;
const POINTER: u32 = 5;
const VERTICAL: u32 = 0;
const HORIZONTAL: u32 = 1;
const WHEEL: u32 = 0;
const FINGER: u32 = 1;
/// The pixels clients scroll for one wheel notch.
const NOTCH: i32 = 15;
/// Clients apply a finger scroll once the gesture ends, so a pause in the
/// pans ends it, and pans after that start another.
const GESTURE_GAP: Duration = Duration::from_millis(50);

pub fn start(uid: u32) -> mpsc::Sender<(f32, f32)> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("varmint-pointer".into())
        .spawn(move || run(receiver, uid))
        .unwrap();
    sender
}

fn run(receiver: mpsc::Receiver<(f32, f32)>, uid: u32) {
    let mut pointer = Pointer::new(uid);
    loop {
        let timeout = pointer.timeout();
        match receiver.recv_timeout(timeout) {
            Ok((x, y)) => pointer.pan(x, y),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        pointer.tick();
    }
}

pub struct Pointer {
    uid: u32,
    connection: Option<UnixStream>,
    axes: Vec<u32>,
    ends_at: Option<Instant>,
}

impl Pointer {
    pub fn new(uid: u32) -> Self {
        Self {
            uid,
            connection: None,
            axes: Vec::new(),
            ends_at: None,
        }
    }

    fn timeout(&self) -> Duration {
        match self.ends_at {
            Some(ends_at) => ends_at.saturating_duration_since(Instant::now()),
            None => Duration::from_secs(3600),
        }
    }

    fn tick(&mut self) {
        let Some(ends_at) = self.ends_at else {
            return;
        };
        if Instant::now() < ends_at {
            return;
        }
        self.ends_at = None;
        let stamp = timestamp();
        let mut messages = Vec::new();
        for axis in &self.axes {
            messages.extend(message(POINTER, 6, &[uint(stamp), uint(*axis)].concat()));
        }
        messages.extend(message(POINTER, 4, &[]));
        self.axes.clear();
        self.send(&messages);
    }

    fn pan(&mut self, x: f32, y: f32) {
        let axes = [(HORIZONTAL, x), (VERTICAL, y)]
            .into_iter()
            .filter(|(_, value)| *value != 0.0)
            .collect::<Vec<_>>();
        if axes.is_empty() {
            return;
        }
        let stamp = timestamp();
        let mut messages = Vec::new();
        for (axis, value) in axes {
            // The source comes after its axis, which is the one the compositor
            // applies it to, and clients scroll by pixels only from a finger.
            let arguments = [
                uint(stamp),
                uint(axis),
                i32::to_ne_bytes((value * 256.0).round() as i32),
            ]
            .concat();
            messages.extend(message(POINTER, 3, &arguments));
            messages.extend(message(POINTER, 5, &[uint(FINGER)].concat()));
            if !self.axes.contains(&axis) {
                self.axes.push(axis);
            }
        }
        messages.extend(message(POINTER, 4, &[]));
        self.ends_at = Some(Instant::now() + GESTURE_GAP);
        self.send(&messages);
    }

    /// Moves to `(x, y)` of a screen of `width` by `height` pixels.
    pub fn move_to(&mut self, x: u32, y: u32, width: u32, height: u32) {
        let arguments = [uint(timestamp()), uint(x), uint(y), uint(width), uint(height)].concat();
        let mut messages = message(POINTER, 1, &arguments);
        messages.extend(message(POINTER, 4, &[]));
        self.send(&messages);
    }

    /// Presses or releases an evdev button such as BTN_LEFT.
    pub fn button(&mut self, button: u32, pressed: bool) {
        let arguments = [uint(timestamp()), uint(button), uint(u32::from(pressed))].concat();
        let mut messages = message(POINTER, 2, &arguments);
        messages.extend(message(POINTER, 4, &[]));
        self.send(&messages);
    }

    /// Turns the wheel by `steps` notches, positive down or right.
    pub fn wheel(&mut self, horizontal: bool, steps: i32) {
        let axis = if horizontal { HORIZONTAL } else { VERTICAL };
        let value = i32::to_ne_bytes(steps * NOTCH * 256);
        let mut messages = message(POINTER, 5, &uint(WHEEL));
        messages.extend(message(
            POINTER,
            7,
            &[uint(timestamp()), uint(axis), value, i32::to_ne_bytes(steps)].concat(),
        ));
        messages.extend(message(POINTER, 4, &[]));
        self.send(&messages);
    }

    fn send(&mut self, messages: &[u8]) {
        if self.connection.is_none()
            && let Err(error) = self.connect()
        {
            let _ = error;
            return;
        }
        if let Some(connection) = self.connection.as_mut()
            && connection.write_all(messages).is_err()
        {
            self.connection = None;
        }
    }

    fn connect(&mut self) -> io::Result<()> {
        let mut connection = UnixStream::connect(format!("/run/user/{}/wayland-1", self.uid))?;
        connection.write_all(&message(DISPLAY, 1, &[uint(REGISTRY)].concat()))?;
        connection.write_all(&message(DISPLAY, 0, &[uint(SYNC)].concat()))?;
        let name = manager_name(&mut connection)?;
        let mut bind = uint(name).to_vec();
        bind.extend(string(INTERFACE));
        bind.extend(uint(1));
        bind.extend(uint(MANAGER));
        connection.write_all(&message(REGISTRY, 0, &bind))?;
        // A null seat is the compositor's default one.
        connection.write_all(&message(MANAGER, 0, &[uint(0), uint(POINTER)].concat()))?;
        self.connection = Some(connection);
        Ok(())
    }
}

fn manager_name(connection: &mut UnixStream) -> io::Result<u32> {
    let mut buffer = Vec::new();
    let mut name = None;
    loop {
        let mut chunk = [0u8; 4096];
        let count = connection.read(&mut chunk)?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the compositor closed the connection",
            ));
        }
        buffer.extend_from_slice(&chunk[..count]);
        while buffer.len() >= 8 {
            let object_id = u32::from_ne_bytes(buffer[..4].try_into().unwrap());
            let header = u32::from_ne_bytes(buffer[4..8].try_into().unwrap());
            let size = (header >> 16) as usize;
            let opcode = header & 0xFFFF;
            if buffer.len() < size {
                break;
            }
            let body = buffer[8..size].to_vec();
            buffer.drain(..size);
            if object_id == DISPLAY && opcode == 0 {
                let length = u32::from_ne_bytes(body[8..12].try_into().unwrap()) as usize;
                return Err(io::Error::other(format!(
                    "wayland error: {}",
                    String::from_utf8_lossy(&body[12..12 + length - 1])
                )));
            }
            if object_id == REGISTRY && opcode == 0 {
                let global = u32::from_ne_bytes(body[..4].try_into().unwrap());
                let length = u32::from_ne_bytes(body[4..8].try_into().unwrap()) as usize;
                if String::from_utf8_lossy(&body[8..8 + length - 1]) == INTERFACE {
                    name = Some(global);
                }
            }
            if object_id == SYNC {
                return name.ok_or_else(|| io::Error::other(format!("the compositor has no {INTERFACE}")));
            }
        }
    }
}

fn timestamp() -> u32 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

fn message(object_id: u32, opcode: u16, arguments: &[u8]) -> Vec<u8> {
    let size = 8 + arguments.len();
    let mut message = Vec::with_capacity(size);
    message.extend_from_slice(&object_id.to_ne_bytes());
    message.extend_from_slice(&(((size as u32) << 16) | u32::from(opcode)).to_ne_bytes());
    message.extend_from_slice(arguments);
    message
}

fn uint(value: u32) -> [u8; 4] {
    value.to_ne_bytes()
}

fn string(value: &str) -> Vec<u8> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
    let mut encoded = (bytes.len() as u32).to_ne_bytes().to_vec();
    encoded.extend_from_slice(&bytes);
    encoded
}
