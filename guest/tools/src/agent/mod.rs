//! The guest agent: serves shells, commands and TCP tunnels to the host, and
//! relays the host's registries, package caches and object store to the
//! guest's loopback.
mod cache;
mod http;
mod registry;
mod setup;
mod store;
mod streams;
mod telemetry;

use crate::{
    Account, Link, account, pointer,
    protocol::{self, Frame, RegistryToken, RegistryTokenRequest, kind},
};
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Sender},
    },
    time::{Duration, Instant},
};

pub const PORT: &str = "/dev/virtio-ports/agent";
pub const REGISTRY_PORT: u16 = 5100;
pub const STORE_PORT: u16 = 5101;
pub const REGISTRIES_CONF: &str = "/etc/containers/registries.conf.d/50-varmint-mirrors.conf";

pub struct Agent {
    pub link: Arc<Link>,
    pub account: Account,
    pub started: Instant,
    pub streams: Mutex<HashMap<u32, streams::Handle>>,
    pub boot: Mutex<Option<Result<Duration, String>>>,
    pub booted: Condvar,
    pub tokens: Arc<Tokens>,
    pub store: Arc<store::Store>,
    pub caches: Arc<cache::Caches>,
    pub pointer: Sender<(f32, f32)>,
    pub registries: Mutex<Option<Arc<registry::Registry>>>,
}

impl Agent {
    fn handle(self: &Arc<Self>, frame: Frame) {
        match frame.kind {
            kind::SETUP => {
                let (errors, registries) = setup::apply(self, &frame.payload);
                if let Some(registries) = registries {
                    *self.registries.lock().unwrap() = Some(registries);
                }
                self.setup_done(&errors);
            }
            kind::TIME => {
                if let Ok(bytes) = <[u8; 8]>::try_from(frame.payload.as_slice()) {
                    let millis = u64::from_le_bytes(bytes);
                    set_time(millis);
                }
            }
            kind::REGISTRY_TOKEN => self.tokens.answer(&frame.payload),
            kind::STORE => self.store.receive_head(frame.stream, &frame.payload),
            kind::STORE_DATA => self.store.receive_chunk(frame.stream, &frame.payload),
            kind::CACHE_DATA => self.caches.receive(frame.stream, frame.payload),
            kind::PAN => {
                if let Ok([x, y]) = <[u8; 8]>::try_from(frame.payload.as_slice()).map(|bytes| {
                    [
                        f32::from_le_bytes(bytes[..4].try_into().unwrap()),
                        f32::from_le_bytes(bytes[4..].try_into().unwrap()),
                    ]
                }) {
                    let _ = self.pointer.send((x, y));
                }
            }
            kind::OPEN => self.open(frame.stream, &frame.payload),
            kind::DATA => self.input(frame.stream, streams::Input::Data(frame.payload)),
            kind::EOF => self.input(frame.stream, streams::Input::Eof),
            kind::CLOSE => {
                if let Some(handle) = self.streams.lock().unwrap().remove(&frame.stream) {
                    let _ = handle.input.send(streams::Input::Close);
                }
            }
            kind::RESIZE | kind::RESIZE_PIXELS => self.input(frame.stream, streams::Input::Resize(frame.payload)),
            _ => {}
        }
    }

    fn open(self: &Arc<Self>, stream: u32, payload: &[u8]) {
        let session = match serde_json::from_slice::<protocol::Session>(payload) {
            Ok(session) => session,
            Err(error) => {
                let _ = self.link.send(
                    stream,
                    kind::STDERR,
                    format!("varmint-agent: unreadable session: {error}\n").as_bytes(),
                );
                let _ = self.link.send(stream, kind::EXIT, &127i32.to_le_bytes());
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        self.streams
            .lock()
            .unwrap()
            .insert(stream, streams::Handle { input: sender });
        streams::start(self.clone(), stream, session, receiver);
    }

    fn input(&self, stream: u32, input: streams::Input) {
        let sender = self
            .streams
            .lock()
            .unwrap()
            .get(&stream)
            .map(|handle| handle.input.clone());
        if let Some(sender) = sender {
            let _ = sender.send(input);
        }
    }

    fn setup_done(&self, errors: &[String]) {
        let done = protocol::SetupDone {
            errors: errors.to_vec(),
        };
        let payload = serde_json::to_vec(&done).unwrap();
        let _ = self.link.send(0, kind::SETUP_DONE, &payload);

        let mut boot = self.boot.lock().unwrap();
        if boot.is_none() {
            let result = if errors.is_empty() {
                Ok(self.started.elapsed())
            } else {
                Err(errors.join("; "))
            };
            *boot = Some(result);
            self.booted.notify_all();
        }
    }

    /// Blocks until the guest has finished setup and returns the boot time.
    pub fn wait_booted(&self) -> Result<Duration, String> {
        let boot = self
            .booted
            .wait_while(self.boot.lock().unwrap(), |boot| boot.is_none())
            .unwrap();
        boot.clone().unwrap()
    }

    pub fn finish(&self, stream: u32, status: i32) {
        let _ = self.link.send(stream, kind::EXIT, &status.to_le_bytes());
        self.streams.lock().unwrap().remove(&stream);
    }

    pub fn stderr(&self, stream: u32, message: &str) {
        let _ = self.link.send(stream, kind::STDERR, message.as_bytes());
    }
}

fn set_time(millis: u64) {
    let seconds = (millis / 1000) as libc::time_t;
    let nanos = ((millis % 1000) * 1_000_000) as libc::c_long;
    let time = libc::timespec {
        tv_sec: seconds,
        tv_nsec: nanos,
    };
    unsafe {
        libc::clock_settime(libc::CLOCK_REALTIME, &time);
    }
}

/// Bearer tokens the host makes for pulls, cached until shortly before they expire.
pub struct Tokens {
    cache: Mutex<HashMap<(String, String), (String, Instant)>>,
    waiting: Mutex<HashMap<u64, mpsc::Sender<RegistryToken>>>,
    next: AtomicU64,
}

impl Tokens {
    fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
        }
    }

    fn token(&self, link: &Link, registry: &str, repository: &str) -> Result<String, String> {
        let key = (registry.to_owned(), repository.to_owned());
        if let Some((token, expires)) = self.cache.lock().unwrap().get(&key)
            && Instant::now() < *expires
        {
            return Ok(token.clone());
        }

        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id, sender);
        let request = RegistryTokenRequest {
            id,
            registry: registry.to_owned(),
            repository: repository.to_owned(),
        };
        link.send(0, kind::REGISTRY_TOKEN, &serde_json::to_vec(&request).unwrap())
            .map_err(|error| error.to_string())?;

        let reply = match receiver.recv_timeout(Duration::from_secs(60)) {
            Ok(reply) => reply,
            Err(_) => {
                self.waiting.lock().unwrap().remove(&id);
                return Err("the host did not answer the token request".into());
            }
        };
        if let Some(error) = reply.error {
            return Err(error);
        }
        let token = reply.token.ok_or_else(|| "the host sent no token".to_owned())?;
        let expires = Instant::now() + Duration::from_secs(reply.expires_in.unwrap_or(0).saturating_sub(10));
        self.cache.lock().unwrap().insert(key, (token.clone(), expires));
        Ok(token)
    }

    fn answer(&self, payload: &[u8]) {
        let reply = match serde_json::from_slice::<RegistryToken>(payload) {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("varmint-agent: dropping malformed registry token reply: {error}");
                return;
            }
        };
        if let Some(sender) = self.waiting.lock().unwrap().remove(&reply.id) {
            let _ = sender.send(reply);
        }
    }
}

pub fn run() -> io::Result<()> {
    let link = Arc::new(Link::open(PORT)?);
    link.send(0, kind::HELLO, &[])?;

    let account = account()?;
    let store = store::Store::start(link.clone())?;
    let pointer = pointer::start(account.uid);
    let agent = Arc::new(Agent {
        link: link.clone(),
        account,
        started: Instant::now(),
        streams: Mutex::new(HashMap::new()),
        boot: Mutex::new(None),
        booted: Condvar::new(),
        tokens: Arc::new(Tokens::new()),
        store,
        caches: cache::Caches::new(link.clone()),
        pointer,
        registries: Mutex::new(None),
    });

    telemetry::start(link.clone(), &agent.account);

    loop {
        match link.receive() {
            Ok(frames) => frames.into_iter().for_each(|frame| agent.handle(frame)),
            Err(error) => {
                eprintln!("varmint-agent: {error}");
                std::process::exit(1);
            }
        }
    }
}
