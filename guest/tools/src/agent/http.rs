//! The small HTTP/1.1 pieces the guest's loopback servers need.
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
};

pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// All values of `name`, joined as Python's `get_all` does.
    pub fn header(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect();
        (!values.is_empty()).then(|| values.join(", "))
    }
}

pub fn read_request(reader: &mut impl BufRead) -> io::Result<Request> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed"));
    }
    let mut fields = line.trim_end().split_whitespace();
    let method = fields.next().unwrap_or("").to_owned();
    let path = fields.next().unwrap_or("").to_owned();

    let mut headers = Vec::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    Ok(Request { method, path, headers })
}

pub fn hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection" | "keep-alive" | "transfer-encoding"
    )
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

pub fn write_head(writer: &mut impl Write, status: u16, headers: &[(String, String)]) -> io::Result<()> {
    write!(writer, "HTTP/1.1 {status} {}\r\n", reason(status))?;
    for (name, value) in headers {
        if !hop_by_hop(name) {
            write!(writer, "{name}: {value}\r\n")?;
        }
    }
    writer.write_all(b"Connection: close\r\n\r\n")
}

pub fn send_error(writer: &mut impl Write, status: u16, explain: &str) -> io::Result<()> {
    let body = format!("{}\n", explain.trim());
    let headers = [
        ("Content-Type".to_owned(), "text/plain".to_owned()),
        ("Content-Length".to_owned(), body.len().to_string()),
    ];
    write_head(writer, status, &headers)?;
    writer.write_all(body.as_bytes())?;
    writer.flush()
}

/// Percent-decodes a path or query component, keeping invalid escapes as they are.
pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query(query: &str) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        values.insert(
            percent_decode(&key.replace('+', " ")),
            percent_decode(&value.replace('+', " ")),
        );
    }
    values
}

/// Reads HTTP headers from a stream and leaves the body readable after them.
pub struct Reader<S: Read> {
    inner: S,
    buffer: Vec<u8>,
}

impl<S: Read> Reader<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
        }
    }

    pub fn read_line(&mut self) -> io::Result<String> {
        loop {
            if let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let line = self.buffer[..=end].to_vec();
                self.buffer.drain(..=end);
                return Ok(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_owned());
            }
            let mut chunk = [0u8; 8192];
            let count = self.inner.read(&mut chunk)?;
            if count == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed"));
            }
            self.buffer.extend_from_slice(&chunk[..count]);
        }
    }

    pub fn read_exact(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        let mut filled = 0;
        while filled < bytes.len() {
            if !self.buffer.is_empty() {
                let take = (bytes.len() - filled).min(self.buffer.len());
                bytes[filled..filled + take].copy_from_slice(&self.buffer[..take]);
                self.buffer.drain(..take);
                filled += take;
                continue;
            }
            let count = self.inner.read(&mut bytes[filled..])?;
            if count == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed"));
            }
            filled += count;
        }
        Ok(())
    }

    pub fn read_some(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if !self.buffer.is_empty() {
            let take = bytes.len().min(self.buffer.len());
            bytes[..take].copy_from_slice(&self.buffer[..take]);
            self.buffer.drain(..take);
            return Ok(take);
        }
        self.inner.read(bytes)
    }
}
