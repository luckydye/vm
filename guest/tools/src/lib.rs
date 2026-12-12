//! Shared pieces of the guest tools: the agent link protocol and the guest user.
pub mod agent;
pub mod clipboard;
pub mod cursor;
pub mod input;
pub mod pointer;
pub mod vm;

use std::{
    collections::BTreeMap,
    ffi::CString,
    io,
    os::fd::RawFd,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub mod protocol {
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;

    /// How `vm screen` hands the screen to the host's `vm run`; a copy of the
    /// host's `protocol::screen_handoff`, which explains it.
    pub mod screen_handoff {
        pub const REQUEST: &[u8] = b"\x1b_vm-screen\x1b\\";
        pub const SHOWN: &[u8] = b"\x1b_vm-screen;shown\x1b\\";
        pub const DONE: &[u8] = b"\x1b_vm-screen;done\x1b\\";
    }

    pub mod kind {
        pub const OPEN: u8 = 1;
        pub const DATA: u8 = 2;
        pub const STDERR: u8 = 3;
        pub const EOF: u8 = 4;
        pub const EXIT: u8 = 5;
        pub const RESIZE: u8 = 6;
        pub const HELLO: u8 = 7;
        pub const SETUP: u8 = 8;
        pub const CLOSE: u8 = 9;
        pub const SETUP_DONE: u8 = 10;
        pub const TELEMETRY: u8 = 11;
        pub const REGISTRY_TOKEN: u8 = 12;
        pub const STORE: u8 = 13;
        pub const STORE_DATA: u8 = 14;
        pub const CLIPBOARD_IMAGE: u8 = 15;
        pub const CLIPBOARD_TEXT: u8 = 16;
        pub const CLIPBOARD_PASTED: u8 = 17;
        pub const TIME: u8 = 18;
        pub const RESIZE_PIXELS: u8 = 19;
        pub const PAN: u8 = 20;
        pub const CACHE_OPEN: u8 = 21;
        pub const CACHE_DATA: u8 = 22;
    }

    pub const HEADER_LEN: usize = 9;
    pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;

    #[derive(Debug)]
    pub struct Frame {
        pub stream: u32,
        pub kind: u8,
        pub payload: Vec<u8>,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Setup {
        pub time_ms: u64,
        #[serde(default)]
        pub timezone: Option<String>,
        pub authorized_keys: String,
        #[serde(default)]
        pub mounts: Vec<GuestMount>,
        #[serde(default)]
        pub environment: BTreeMap<String, String>,
        #[serde(default)]
        pub seeds: Option<GuestSeeds>,
        #[serde(default)]
        pub registries: Vec<String>,
        #[serde(default)]
        pub caches: Vec<Cache>,
    }

    #[derive(Serialize, Deserialize, Clone)]
    pub struct Cache {
        pub manager: String,
        pub url: String,
    }

    #[derive(Serialize, Deserialize, Clone)]
    pub struct GuestSeeds {
        pub mount: String,
        pub items: Vec<SeedItem>,
    }

    #[derive(Serialize, Deserialize, Clone)]
    pub struct SeedItem {
        pub source: String,
        pub target: String,
    }

    #[derive(Serialize, Deserialize, Clone)]
    pub struct GuestMount {
        pub tag: String,
        pub path: String,
        pub readonly: bool,
    }

    #[derive(Serialize, Deserialize)]
    pub struct RegistryTokenRequest {
        pub id: u64,
        pub registry: String,
        pub repository: String,
    }

    #[derive(Serialize, Deserialize, Default)]
    pub struct RegistryToken {
        pub id: u64,
        #[serde(default)]
        pub token: Option<String>,
        #[serde(default)]
        pub expires_in: Option<u64>,
        #[serde(default)]
        pub error: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    pub struct SetupDone {
        pub errors: Vec<String>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "lowercase")]
    pub enum Session {
        Pty {
            #[serde(default)]
            argv: Vec<String>,
            cols: u16,
            rows: u16,
            #[serde(default)]
            pixel_width: u16,
            #[serde(default)]
            pixel_height: u16,
            #[serde(default)]
            terminal: BTreeMap<String, String>,
        },
        Exec {
            argv: Vec<String>,
        },
        Tcp {
            port: u16,
        },
    }

    /// The store request the guest sends for one HTTP request.
    #[derive(Serialize)]
    pub struct StoreRequest {
        pub method: String,
        pub bucket: String,
        pub key: String,
        pub query: BTreeMap<String, String>,
        pub length: Option<u64>,
        pub content_type: Option<String>,
    }

    /// The status and headers the host answers a store request with.
    #[derive(Deserialize)]
    pub struct StoreHead {
        pub status: u16,
        pub headers: Vec<(String, String)>,
    }
}

/// The `agent` virtio-console port. Frames are `[u32 stream][u8 kind][u32 len][payload]`.
pub struct Link {
    fd: RawFd,
    buffer: Mutex<Vec<u8>>,
    write: Mutex<()>,
}

impl Link {
    pub fn open(path: &str) -> io::Result<Self> {
        let path = CString::new(path).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let fd = cvt(unsafe { libc::open(path.as_ptr(), libc::O_RDWR) })?;
        Ok(Self {
            fd,
            buffer: Mutex::new(Vec::new()),
            write: Mutex::new(()),
        })
    }

    pub fn send(&self, stream: u32, kind: u8, payload: &[u8]) -> io::Result<()> {
        let _guard = self.write.lock().unwrap();
        let mut header = [0u8; protocol::HEADER_LEN];
        header[..4].copy_from_slice(&stream.to_le_bytes());
        header[4] = kind;
        header[5..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        write_all(self.fd, &header)?;
        write_all(self.fd, payload)
    }

    /// Reads whatever has arrived and returns its complete frames.
    pub fn receive(&self) -> io::Result<Vec<protocol::Frame>> {
        let mut chunk = [0u8; 65536];
        let count = loop {
            let count = unsafe { libc::read(self.fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if count < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break cvt(count as i32)? as usize;
        };
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the host closed the agent port",
            ));
        }

        let mut buffer = self.buffer.lock().unwrap();
        buffer.extend_from_slice(&chunk[..count]);
        let mut frames = Vec::new();
        while buffer.len() >= protocol::HEADER_LEN {
            let stream = u32::from_le_bytes(buffer[..4].try_into().unwrap());
            let kind = buffer[4];
            let length = u32::from_le_bytes(buffer[5..9].try_into().unwrap()) as usize;
            if length > protocol::MAX_PAYLOAD {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("agent frame of {length} bytes exceeds the protocol limit"),
                ));
            }
            if buffer.len() < protocol::HEADER_LEN + length {
                break;
            }
            let payload = buffer[protocol::HEADER_LEN..protocol::HEADER_LEN + length].to_vec();
            buffer.drain(..protocol::HEADER_LEN + length);
            frames.push(protocol::Frame { stream, kind, payload });
        }
        Ok(frames)
    }
}

#[derive(Clone)]
pub struct Account {
    pub name: String,
    pub home: String,
    pub shell: String,
    pub uid: u32,
    pub gid: u32,
}

pub fn account() -> io::Result<Account> {
    let name = CString::new("varmint").unwrap();
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut passwd = unsafe { std::mem::zeroed::<libc::passwd>() };
    let mut result = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            &mut passwd,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return Err(io::Error::last_os_error());
    }
    let string =
        |pointer: *const libc::c_char| unsafe { std::ffi::CStr::from_ptr(pointer).to_string_lossy().into_owned() };
    Ok(Account {
        name: "varmint".into(),
        home: string(passwd.pw_dir),
        shell: string(passwd.pw_shell),
        uid: passwd.pw_uid,
        gid: passwd.pw_gid,
    })
}

/// Variables from `vm run --env`, `vm serve` and the package caches, for every guest session.
pub static HOST_ENVIRONMENT: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

pub fn environment(account: &Account, terminal: Option<&BTreeMap<String, String>>) -> BTreeMap<String, String> {
    let mut environment: BTreeMap<String, String> = [
        ("HOME", account.home.as_str()),
        ("USER", &account.name),
        ("LOGNAME", &account.name),
        ("SHELL", &account.shell),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ":0"),
        ("LANG", "C.UTF-8"),
        ("CLAUDE_CODE_SANDBOXED", "1"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    environment.insert(
        "PATH".into(),
        format!(
            "{}/bin:{}/.local/share/mise/shims:/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin",
            account.home, account.home
        ),
    );
    environment.insert("XDG_RUNTIME_DIR".into(), format!("/run/user/{}", account.uid));
    if let Some(terminal) = terminal {
        environment.extend(terminal.iter().map(|(key, value)| (key.clone(), value.clone())));
    }
    environment.extend(
        HOST_ENVIRONMENT
            .lock()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    environment
}

/// Becomes `account` in a forked child, then changes into its home.
///
/// Only async-signal-safe calls, so this also runs from `Command::pre_exec`.
pub fn switch_user(account: &Account) -> io::Result<()> {
    let name = CString::new(account.name.as_str()).unwrap();
    let home = CString::new(account.home.as_str()).unwrap();
    unsafe {
        cvt(libc::setgid(account.gid))?;
        cvt(libc::initgroups(name.as_ptr(), account.gid))?;
        cvt(libc::setuid(account.uid))?;
        cvt(libc::chdir(home.as_ptr()))?;
    }
    Ok(())
}

pub fn exit_code(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the host clock is before the unix epoch")
        .as_millis() as u64
}

pub fn sleep(duration: Duration) {
    std::thread::sleep(duration);
}

pub fn cvt(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// Writes every byte to a raw fd, retrying on EINTR and partial writes.
pub fn write_all(fd: RawFd, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let count = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if count < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => {
                    poll_fd(fd, libc::POLLOUT, -1)?;
                    continue;
                }
                _ => return Err(error),
            }
        }
        bytes = &bytes[count as usize..];
    }
    Ok(())
}

/// Waits until `fd` is ready for `events`, in milliseconds; -1 waits forever.
pub fn poll_fd(fd: RawFd, events: libc::c_short, timeout_ms: i32) -> io::Result<libc::c_short> {
    let mut poll = libc::pollfd { fd, events, revents: 0 };
    loop {
        let ready = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            return Ok(0);
        }
        return Ok(poll.revents);
    }
}
