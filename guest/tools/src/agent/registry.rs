//! Mirrors the host's private registries on the guest's loopback for podman.
use super::{REGISTRIES_CONF, REGISTRY_PORT, Tokens, http};
use crate::Link;
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

const TOKEN_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Registry {
    link: Arc<Link>,
    tokens: Arc<Tokens>,
    hosts: Vec<String>,
    tls: Arc<ClientConfig>,
}

impl Registry {
    pub fn start(link: Arc<Link>, tokens: Arc<Tokens>, hosts: Vec<String>) -> Result<Arc<Self>, String> {
        let listener = TcpListener::bind(("127.0.0.1", REGISTRY_PORT))
            .map_err(|error| format!("failed to listen on port {REGISTRY_PORT}: {error}"))?;
        let tls = tls_config().map_err(|error| format!("failed to read the system certificates: {error}"))?;

        if let Some(parent) = std::path::Path::new(REGISTRIES_CONF).parent() {
            fs::create_dir_all(parent).map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(REGISTRIES_CONF)
            .map_err(|error| format!("failed to write {REGISTRIES_CONF}: {error}"))?;
        for host in &hosts {
            write!(
                file,
                "[[registry]]\nlocation = \"{host}\"\n[[registry.mirror]]\nlocation = \"127.0.0.1:{REGISTRY_PORT}/{host}\"\ninsecure = true\n\n"
            )
            .map_err(|error| format!("failed to write {REGISTRIES_CONF}: {error}"))?;
        }

        let registry = Arc::new(Self {
            link,
            tokens,
            hosts,
            tls,
        });
        let accepting = registry.clone();
        thread::Builder::new()
            .name("varmint-registry".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    let Ok(connection) = connection else {
                        continue;
                    };
                    let registry = accepting.clone();
                    thread::Builder::new()
                        .name("varmint-registry-client".into())
                        .spawn(move || {
                            if let Err(error) = registry.serve(connection) {
                                eprintln!("varmint-agent: registry: {error}");
                            }
                        })
                        .unwrap();
                }
            })
            .map_err(|error| format!("failed to start the registry mirror: {error}"))?;
        Ok(registry)
    }

    fn serve(&self, stream: TcpStream) -> io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut writer = stream;
        let request = match http::read_request(&mut reader) {
            Ok(request) => request,
            Err(error) => return http::send_error(&mut writer, 400, &error.to_string()),
        };
        if request.path == "/v2/" || request.path == "/v2" {
            return http::write_head(
                &mut writer,
                200,
                &[
                    ("Docker-Distribution-API-Version".into(), "registry/2.0".into()),
                    ("Content-Length".into(), "0".into()),
                ],
            );
        }
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return http::send_error(&mut writer, 405, "only GET and HEAD are mirrored");
        }

        let (path, query) = request.path.split_once('?').unwrap_or((request.path.as_str(), ""));
        let path = path.trim_start_matches("/v2/");
        let (registry, rest) = match path.split_once('/') {
            Some(parts) => parts,
            None => return http::send_error(&mut writer, 404, "not a registry path"),
        };
        if !self.hosts.iter().any(|host| host.as_str() == registry) {
            return http::send_error(&mut writer, 404, "unknown registry");
        }
        let (repository, kind, tail) = match split(rest) {
            Some(parts) => parts,
            None => return http::send_error(&mut writer, 404, "not a registry path"),
        };
        let token = match self.tokens.token(&self.link, registry, repository) {
            Ok(token) => token,
            Err(error) => return http::send_error(&mut writer, 502, &error),
        };
        let upstream = if query.is_empty() {
            format!("/v2/{repository}/{kind}/{tail}")
        } else {
            format!("/v2/{repository}/{kind}/{tail}?{query}")
        };
        if let Err(error) = self.forward(&mut writer, &request.method, registry, &upstream, &request, &token) {
            let _ = http::send_error(&mut writer, 502, &error.to_string());
        }
        Ok(())
    }

    fn forward(
        &self,
        writer: &mut TcpStream,
        method: &str,
        registry: &str,
        path: &str,
        request: &http::Request,
        token: &str,
    ) -> io::Result<()> {
        let (host, port) = match registry.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().unwrap_or(443)),
            None => (registry, 443),
        };
        let mut socket = TcpStream::connect((host, port))?;
        socket.set_read_timeout(Some(TOKEN_TIMEOUT))?;
        socket.set_write_timeout(Some(TOKEN_TIMEOUT))?;
        let name = ServerName::try_from(host.to_owned())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mut connection = ClientConnection::new(self.tls.clone(), name)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        while connection.is_handshaking() {
            connection.complete_io(&mut socket)?;
        }
        let mut stream = StreamOwned::new(connection, socket);

        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {registry}\r\nConnection: close\r\n"
        )?;
        write!(stream, "Authorization: Bearer {token}\r\n")?;
        if let Some(accept) = request.header("Accept") {
            write!(stream, "Accept: {accept}\r\n")?;
        }
        if let Some(range) = request.header("Range") {
            write!(stream, "Range: {range}\r\n")?;
        }
        stream.write_all(b"\r\n")?;
        stream.flush()?;

        let mut reader = http::Reader::new(stream);
        let status = reader.read_line()?;
        let mut fields = status.splitn(3, ' ');
        let _ = fields.next();
        let code = fields.next().unwrap_or("502");
        let reason = fields.next().unwrap_or("Bad Gateway");
        let status = code.parse::<u16>().unwrap_or(502);

        let mut headers = Vec::new();
        loop {
            let line = reader.read_line()?;
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
        let chunked = headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding") && value.to_ascii_lowercase().contains("chunked")
        });
        let length = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.parse::<u64>().ok());

        write!(writer, "HTTP/1.1 {status} {reason}\r\n")?;
        for (name, value) in &headers {
            if !http::hop_by_hop(name) && !name.eq_ignore_ascii_case("connection") {
                write!(writer, "{name}: {value}\r\n")?;
            }
        }
        writer.write_all(b"Connection: close\r\n\r\n")?;

        if method == "HEAD" {
            writer.flush()?;
            return Ok(());
        }
        // Once the status line is out, an error can only close the connection;
        // another error reply would land in the body.
        let body = (|| -> io::Result<()> {
            if chunked {
                loop {
                    let line = reader.read_line()?;
                    let size = line.split(';').next().unwrap_or("0").trim();
                    let size = usize::from_str_radix(size, 16).unwrap_or(0);
                    if size == 0 {
                        while !reader.read_line()?.is_empty() {}
                        break;
                    }
                    let mut left = size;
                    let mut chunk = vec![0u8; 64 * 1024];
                    while left > 0 {
                        let take = left.min(chunk.len());
                        reader.read_exact(&mut chunk[..take])?;
                        writer.write_all(&chunk[..take])?;
                        left -= take;
                    }
                    let _ = reader.read_line()?;
                }
            } else if let Some(length) = length {
                let mut left = length;
                let mut chunk = vec![0u8; 64 * 1024];
                while left > 0 {
                    let take = left.min(chunk.len() as u64) as usize;
                    reader.read_exact(&mut chunk[..take])?;
                    writer.write_all(&chunk[..take])?;
                    left -= take as u64;
                }
            } else {
                let mut chunk = vec![0u8; 64 * 1024];
                loop {
                    let count = reader.read_some(&mut chunk)?;
                    if count == 0 {
                        break;
                    }
                    writer.write_all(&chunk[..count])?;
                }
            }
            writer.flush()
        })();
        body.or(Ok(()))
    }
}

/// Splits `REPOSITORY/(manifests|blobs|tags)/TAIL` at the last such marker,
/// so repositories may contain slashes.
fn split(path: &str) -> Option<(&str, &str, &str)> {
    let mut best: Option<(usize, &str)> = None;
    for kind in ["manifests", "blobs", "tags"] {
        let marker = format!("/{kind}/");
        if let Some(index) = path.rfind(&marker)
            && index > 0
            && index + marker.len() < path.len()
            && best.is_none_or(|(best, _)| index > best)
        {
            best = Some((index, kind));
        }
    }
    best.map(|(index, kind)| (&path[..index], kind, &path[index + kind.len() + 2..]))
}

fn tls_config() -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    let certificates = CertificateDer::pem_file_iter("/etc/ssl/certs/ca-certificates.crt").map_err(io::Error::other)?;
    for certificate in certificates {
        let certificate = certificate.map_err(io::Error::other)?;
        roots.add(certificate).map_err(io::Error::other)?;
    }
    Ok(Arc::new(
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}
