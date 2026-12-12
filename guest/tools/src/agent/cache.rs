//! Serves the host's package caches on the guest's loopback and points the
//! package managers there. The host relays each connection to its cache.
use crate::{
    Link,
    protocol::{Cache, kind},
};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
};

/// Lives on the disk, so a saved image keeps it; every setup rewrites or removes it.
pub const APT_CONF: &str = "/etc/apt/apt.conf.d/50-varmint-cache";

pub struct Caches {
    link: Arc<Link>,
    /// Where the host's bytes for each connection go, by stream.
    connections: Mutex<HashMap<u32, mpsc::Sender<Vec<u8>>>>,
    next: AtomicU32,
}

impl Caches {
    pub fn new(link: Arc<Link>) -> Arc<Self> {
        Arc::new(Self {
            link,
            connections: Mutex::new(HashMap::new()),
            next: AtomicU32::new(1),
        })
    }

    /// Serves `caches` and returns the variables that point npm, pip and uv at theirs.
    pub fn serve(self: &Arc<Self>, caches: &[Cache]) -> Result<BTreeMap<String, String>, String> {
        match fs::remove_file(APT_CONF) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("failed to remove {APT_CONF}: {error}")),
        }
        let mut environment = BTreeMap::new();
        for cache in caches {
            let (port, variables): (u16, &[&str]) = match cache.manager.as_str() {
                "apt" => (5102, &[]),
                "npm" => (5103, &["NPM_CONFIG_REGISTRY"]),
                "pip" => (5104, &["PIP_INDEX_URL", "UV_DEFAULT_INDEX"]),
                manager => {
                    return Err(format!(
                        "unknown package manager {manager:?} in ~/.vm/caches; expected apt, npm or pip"
                    ));
                }
            };
            let rest = cache.url.strip_prefix("http://").unwrap();
            let path = rest.find('/').map_or("/", |index| &rest[index..]);
            let url = format!("http://127.0.0.1:{port}{path}");
            for variable in variables {
                environment.insert((*variable).to_owned(), url.clone());
            }
            if cache.manager == "apt" {
                // apt would send https through the http proxy too, and a cache
                // cannot keep what it only tunnels.
                fs::write(
                    APT_CONF,
                    format!("Acquire::http::Proxy \"{url}\";\nAcquire::https::Proxy \"DIRECT\";\n"),
                )
                    .map_err(|error| format!("failed to write {APT_CONF}: {error}"))?;
            }

            let listener = TcpListener::bind(("127.0.0.1", port))
                .map_err(|error| format!("failed to listen on port {port}: {error}"))?;
            let caches = self.clone();
            let manager = cache.manager.clone();
            thread::Builder::new()
                .name("varmint-cache".into())
                .spawn(move || {
                    for connection in listener.incoming() {
                        let Ok(connection) = connection else {
                            continue;
                        };
                        if let Err(error) = caches.relay(&manager, connection) {
                            eprintln!("varmint-agent: cache: {error}");
                        }
                    }
                })
                .map_err(|error| format!("failed to start the {} cache: {error}", cache.manager))?;
        }
        Ok(environment)
    }

    fn relay(self: &Arc<Self>, manager: &str, connection: TcpStream) -> io::Result<()> {
        let mut writer = connection.try_clone()?;
        let stream = self.next.fetch_add(1, Ordering::Relaxed);
        let (data, input) = mpsc::channel::<Vec<u8>>();
        self.connections.lock().unwrap().insert(stream, data);
        self.link.send(stream, kind::CACHE_OPEN, manager.as_bytes())?;

        thread::Builder::new()
            .name(format!("varmint-cache-input-{stream}"))
            .spawn(move || {
                while let Ok(data) = input.recv() {
                    if writer.write_all(&data).is_err() {
                        break;
                    }
                }
                let _ = writer.shutdown(Shutdown::Write);
            })?;
        let link = self.link.clone();
        thread::Builder::new()
            .name(format!("varmint-cache-{stream}"))
            .spawn(move || {
                let mut reader = connection;
                let mut buffer = vec![0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if link.send(stream, kind::CACHE_DATA, &buffer[..count]).is_err() {
                                return;
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = link.send(stream, kind::CACHE_DATA, &[]);
            })?;
        Ok(())
    }

    /// Bytes from the cache; an empty frame ends them.
    pub fn receive(&self, stream: u32, payload: Vec<u8>) {
        let mut connections = self.connections.lock().unwrap();
        if payload.is_empty() {
            // Dropping the sender ends the connection's output.
            connections.remove(&stream);
        } else if let Some(data) = connections.get(&stream) {
            let _ = data.send(payload);
        }
    }
}
