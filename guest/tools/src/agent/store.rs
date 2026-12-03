//! Serves the host's shared object store on the guest's loopback.
use super::http;
use crate::{
    Link,
    agent::STORE_PORT,
    protocol::{StoreHead, StoreRequest, kind},
};
use std::{
    collections::HashMap,
    io::{self, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
};

const CHUNK: usize = 1024 * 1024;

pub enum Message {
    Head(Vec<u8>),
    Body(Vec<u8>),
    End,
}

pub struct Store {
    link: Arc<Link>,
    replies: Mutex<HashMap<u32, mpsc::Sender<Message>>>,
    next: AtomicU32,
}

impl Store {
    pub fn start(link: Arc<Link>) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", STORE_PORT))?;
        let store = Arc::new(Self {
            link,
            replies: Mutex::new(HashMap::new()),
            next: AtomicU32::new(1),
        });
        let accepting = store.clone();
        thread::Builder::new()
            .name("varmint-store".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    let Ok(connection) = connection else {
                        continue;
                    };
                    let store = accepting.clone();
                    thread::Builder::new()
                        .name("varmint-store-client".into())
                        .spawn(move || {
                            if let Err(error) = store.serve(connection) {
                                eprintln!("varmint-agent: store: {error}");
                            }
                        })
                        .unwrap();
                }
            })
            .unwrap();
        Ok(store)
    }

    pub fn receive_head(&self, stream: u32, payload: &[u8]) {
        self.receive(stream, Message::Head(payload.to_vec()));
    }

    pub fn receive_chunk(&self, stream: u32, payload: &[u8]) {
        if payload.is_empty() {
            self.receive(stream, Message::End);
            self.replies.lock().unwrap().remove(&stream);
        } else {
            self.receive(stream, Message::Body(payload.to_vec()));
        }
    }

    fn receive(&self, stream: u32, message: Message) {
        let sender = self.replies.lock().unwrap().get(&stream).cloned();
        if let Some(sender) = sender {
            let _ = sender.send(message);
        }
    }

    fn request(
        &self,
        header: &StoreRequest,
        body: &mut impl Read,
        length: u64,
    ) -> Result<(StoreHead, mpsc::Receiver<Message>), String> {
        let stream = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        self.replies.lock().unwrap().insert(stream, sender);
        let payload = serde_json::to_vec(header).map_err(|error| error.to_string())?;
        self.link
            .send(stream, kind::STORE, &payload)
            .map_err(|error| error.to_string())?;
        let mut body = body.take(length);
        let mut chunk = vec![0u8; CHUNK];
        loop {
            let count = body.read(&mut chunk).map_err(|error| error.to_string())?;
            if count == 0 {
                break;
            }
            self.link
                .send(stream, kind::STORE_DATA, &chunk[..count])
                .map_err(|error| error.to_string())?;
        }
        self.link
            .send(stream, kind::STORE_DATA, &[])
            .map_err(|error| error.to_string())?;

        let head = match receiver.recv() {
            Ok(Message::Head(payload)) => {
                serde_json::from_slice::<StoreHead>(&payload).map_err(|error| error.to_string())?
            }
            Ok(_) => return Err("the host sent a store body before its head".into()),
            Err(_) => return Err("the host closed the store request".into()),
        };
        Ok((head, receiver))
    }

    fn serve(&self, stream: TcpStream) -> io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut writer = stream;
        let request = match http::read_request(&mut reader) {
            Ok(request) => request,
            Err(error) => return http::send_error(&mut writer, 400, &error.to_string()),
        };
        let (path, query) = request.path.split_once('?').unwrap_or((request.path.as_str(), ""));
        let path = http::percent_decode(path);
        let (bucket, key) = path
            .trim_start_matches('/')
            .split_once('/')
            .unwrap_or((path.trim_start_matches('/'), ""));
        let length = match request.header("Content-Length") {
            Some(value) => value.parse::<u64>().unwrap_or(0),
            None if request.method == "PUT" => {
                return http::send_error(&mut writer, 411, "PUT needs a Content-Length");
            }
            None => 0,
        };
        if request
            .header("Expect")
            .is_some_and(|expect| expect.eq_ignore_ascii_case("100-continue"))
        {
            writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            writer.flush()?;
        }
        let content_type = request.header("Content-Type");
        let header = StoreRequest {
            method: request.method,
            bucket: bucket.to_owned(),
            key: key.to_owned(),
            query: http::parse_query(query),
            length: Some(length),
            content_type,
        };

        let (head, chunks) = match self.request(&header, &mut reader, length) {
            Ok(reply) => reply,
            Err(error) => return http::send_error(&mut writer, 502, &error),
        };
        http::write_head(&mut writer, head.status, &head.headers)?;
        while let Ok(message) = chunks.recv() {
            match message {
                Message::Body(body) => writer.write_all(&body)?,
                Message::End => break,
                Message::Head(_) => {}
            }
        }
        writer.flush()
    }
}
