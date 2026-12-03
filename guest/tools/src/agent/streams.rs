//! One guest session: a pty, a command or a TCP tunnel to a guest port.
use crate::{
    agent::Agent,
    environment, exit_code,
    protocol::{Session, kind},
    switch_user, write_all,
};
use std::{
    ffi::CString,
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{process::CommandExt, process::ExitStatusExt},
    },
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

/// How long a tunnel waits for its guest port right after boot.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

pub enum Input {
    Data(Vec<u8>),
    Eof,
    Resize(Vec<u8>),
    Close,
}

pub struct Handle {
    pub input: mpsc::Sender<Input>,
}

pub fn start(agent: Arc<Agent>, id: u32, session: Session, input: mpsc::Receiver<Input>) {
    match session {
        Session::Pty {
            argv,
            cols,
            rows,
            pixel_width,
            pixel_height,
            terminal,
        } => spawn_pty(agent, id, argv, cols, rows, pixel_width, pixel_height, terminal, input),
        Session::Exec { argv } => spawn_exec(agent, id, argv, input),
        Session::Tcp { port } => spawn_tcp(agent, id, port, input),
    }
}

fn resize(fd: libc::c_int, payload: &[u8]) -> bool {
    let (cols, rows, xpixel, ypixel) = match payload.len() {
        4 => (
            u16::from_le_bytes(payload[..2].try_into().unwrap()),
            u16::from_le_bytes(payload[2..4].try_into().unwrap()),
            0,
            0,
        ),
        8 => (
            u16::from_le_bytes(payload[..2].try_into().unwrap()),
            u16::from_le_bytes(payload[2..4].try_into().unwrap()),
            u16::from_le_bytes(payload[4..6].try_into().unwrap()),
            u16::from_le_bytes(payload[6..8].try_into().unwrap()),
        ),
        _ => return false,
    };
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: xpixel,
        ws_ypixel: ypixel,
    };
    unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) == 0 }
}

fn spawn_pty(
    agent: Arc<Agent>,
    id: u32,
    argv: Vec<String>,
    cols: u16,
    rows: u16,
    pixel_width: u16,
    pixel_height: u16,
    terminal: std::collections::BTreeMap<String, String>,
    input: mpsc::Receiver<Input>,
) {
    let argv = if argv.is_empty() {
        vec![agent.account.shell.clone(), "-l".into()]
    } else {
        argv
    };
    let environment = environment(&agent.account, Some(&terminal));
    let argv = match argv
        .into_iter()
        .map(|argument| CString::new(argument))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(argv) => argv,
        Err(_) => {
            agent.stderr(id, "varmint-agent: a session argument contains a NUL byte\n");
            agent.finish(id, 127);
            return;
        }
    };
    let environment: Vec<CString> = environment
        .into_iter()
        .map(|(key, value)| CString::new(format!("{key}={value}")).unwrap())
        .collect();
    let mut argv_pointers: Vec<*const libc::c_char> = argv.iter().map(|argument| argument.as_ptr()).collect();
    argv_pointers.push(std::ptr::null());
    let mut environment_pointers: Vec<*const libc::c_char> =
        environment.iter().map(|variable| variable.as_ptr()).collect();
    environment_pointers.push(std::ptr::null());
    let mut size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: pixel_width,
        ws_ypixel: pixel_height,
    };
    let mut master = -1;

    let pid = unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), &mut size) };
    if pid < 0 {
        agent.stderr(
            id,
            &format!(
                "varmint-agent: failed to open a terminal: {}\n",
                io::Error::last_os_error()
            ),
        );
        agent.finish(id, 127);
        return;
    }
    if pid == 0 {
        let failed = switch_user(&agent.account).is_err()
            || unsafe { libc::execvpe(argv[0].as_ptr(), argv_pointers.as_ptr(), environment_pointers.as_ptr()) } < 0;
        if failed {
            let _ = io::Error::last_os_error();
        }
        unsafe { libc::_exit(127) };
    }

    let writer = unsafe { libc::dup(master) };
    if writer < 0 {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        agent.stderr(
            id,
            &format!(
                "varmint-agent: failed to duplicate the terminal: {}\n",
                io::Error::last_os_error()
            ),
        );
        agent.finish(id, 127);
        return;
    }

    let reader_agent = agent.clone();
    thread::Builder::new()
        .name(format!("varmint-pty-{id}"))
        .spawn(move || {
            let master = unsafe { OwnedFd::from_raw_fd(master) };
            let mut buffer = [0u8; 65536];
            loop {
                let count = unsafe { libc::read(master.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
                if count > 0 {
                    if reader_agent
                        .link
                        .send(id, kind::DATA, &buffer[..count as usize])
                        .is_err()
                    {
                        break;
                    }
                } else if count == 0 {
                    break;
                } else {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        break;
                    }
                }
            }
            let mut status = 0;
            loop {
                let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
                if reaped >= 0 {
                    break;
                }
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
            reader_agent.finish(id, exit_code(status));
        })
        .unwrap();

    thread::Builder::new()
        .name(format!("varmint-pty-input-{id}"))
        .spawn(move || {
            let writer = unsafe { OwnedFd::from_raw_fd(writer) };
            while let Ok(input) = input.recv() {
                let done = match input {
                    Input::Data(data) => write_all(writer.as_raw_fd(), &data).is_err(),
                    Input::Eof => write_all(writer.as_raw_fd(), b"\x04").is_err(),
                    Input::Resize(payload) => {
                        resize(writer.as_raw_fd(), &payload);
                        false
                    }
                    Input::Close => {
                        unsafe { libc::kill(-pid, libc::SIGKILL) };
                        true
                    }
                };
                if done {
                    break;
                }
            }
        })
        .unwrap();
}

fn spawn_exec(agent: Arc<Agent>, id: u32, argv: Vec<String>, input: mpsc::Receiver<Input>) {
    let manager = agent.clone();
    thread::Builder::new()
        .name(format!("varmint-exec-{id}"))
        .spawn(move || exec(manager, id, argv, input))
        .unwrap();
}

fn exec(agent: Arc<Agent>, id: u32, argv: Vec<String>, input: mpsc::Receiver<Input>) {
    if argv.is_empty() {
        agent.stderr(id, "varmint-agent: a command needs an argument\n");
        agent.finish(id, 127);
        return;
    }

    let environment = environment(&agent.account, None);
    let account = agent.account.clone();
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .env_clear()
        .envs(environment)
        .current_dir(&account.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    unsafe {
        command.pre_exec(move || switch_user(&account));
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            agent.stderr(id, &format!("varmint-agent: {}: {error}\n", argv[0]));
            agent.finish(id, 127);
            return;
        }
    };
    let pid = child.id() as libc::pid_t;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    thread::Builder::new()
        .name(format!("varmint-exec-input-{id}"))
        .spawn(move || {
            let mut stdin = Some(stdin);
            while let Ok(input) = input.recv() {
                let done = match input {
                    Input::Data(data) => match stdin.as_mut() {
                        Some(pipe) => {
                            if pipe.write_all(&data).is_err() {
                                stdin = None;
                            }
                            false
                        }
                        None => false,
                    },
                    Input::Eof => {
                        stdin = None;
                        false
                    }
                    Input::Resize(_) => false,
                    Input::Close => {
                        unsafe { libc::kill(-pid, libc::SIGKILL) };
                        true
                    }
                };
                if done {
                    break;
                }
            }
        })
        .unwrap();

    let output_agent = agent.clone();
    let stdout_thread = thread::Builder::new()
        .name(format!("varmint-exec-stdout-{id}"))
        .spawn(move || pump(stdout, output_agent, id, kind::DATA))
        .unwrap();
    let error_agent = agent.clone();
    let stderr_thread = thread::Builder::new()
        .name(format!("varmint-exec-stderr-{id}"))
        .spawn(move || pump(stderr, error_agent, id, kind::STDERR))
        .unwrap();

    let status = child.wait().map(|status| exit_code(status.into_raw())).unwrap_or(1);
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    agent.finish(id, status);
}

fn pump(mut reader: impl Read, agent: Arc<Agent>, id: u32, kind: u8) {
    let mut buffer = [0u8; 65536];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if agent.link.send(id, kind, &buffer[..count]).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn spawn_tcp(agent: Arc<Agent>, id: u32, port: u16, input: mpsc::Receiver<Input>) {
    thread::Builder::new()
        .name(format!("varmint-tcp-{id}"))
        .spawn(move || tcp(agent, id, port, input))
        .unwrap();
}

fn connect(port: u16) -> io::Result<TcpStream> {
    TcpStream::connect(("127.0.0.1", port)).or_else(|_| TcpStream::connect(("::1", port)))
}

fn tcp(agent: Arc<Agent>, id: u32, port: u16, input: mpsc::Receiver<Input>) {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut early = Vec::new();
    let mut early_eof = false;
    let mut socket = loop {
        match connect(port) {
            Ok(socket) => break socket,
            Err(error) => {
                if Instant::now() >= deadline {
                    agent.stderr(id, &format!("varmint-agent: port {port}: {error}\n"));
                    agent.finish(id, 1);
                    return;
                }
                match input.recv_timeout(RETRY_INTERVAL) {
                    Ok(Input::Data(data)) => early.extend_from_slice(&data),
                    Ok(Input::Eof) => early_eof = true,
                    Ok(Input::Close) => {
                        agent.finish(id, 0);
                        return;
                    }
                    Ok(Input::Resize(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    };

    if !early.is_empty() && socket.write_all(&early).is_err() {
        agent.finish(id, 1);
        return;
    }
    if early_eof {
        let _ = socket.shutdown(Shutdown::Write);
    }

    let writer_socket = match socket.try_clone() {
        Ok(socket) => socket,
        Err(error) => {
            agent.stderr(id, &format!("varmint-agent: port {port}: {error}\n"));
            agent.finish(id, 1);
            return;
        }
    };
    thread::Builder::new()
        .name(format!("varmint-tcp-input-{id}"))
        .spawn(move || {
            let mut socket = writer_socket;
            while let Ok(input) = input.recv() {
                let done = match input {
                    Input::Data(data) => socket.write_all(&data).is_err(),
                    Input::Eof => socket.shutdown(Shutdown::Write).is_err(),
                    Input::Resize(_) => false,
                    Input::Close => {
                        let _ = socket.shutdown(Shutdown::Both);
                        true
                    }
                };
                if done {
                    break;
                }
            }
        })
        .unwrap();

    let mut buffer = [0u8; 65536];
    loop {
        match socket.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if agent.link.send(id, kind::DATA, &buffer[..count]).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let _ = socket.shutdown(Shutdown::Both);
    agent.finish(id, 0);
}
