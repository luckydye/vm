//! Reports what runs and what gets installed in the guest.
//!
//! Kernel process accounting records every exiting process, the bash hook in
//! /etc/bash.bashrc appends interactive commands to shell.log, dpkg logs apt
//! installs and mise keeps one directory per installed tool version. inotify
//! wakes the agent whenever one of them changes.
use crate::{Account, Link, exit_code, protocol::kind};
use serde_json::json;
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

const DIR: &str = "/run/varmint";
const SHELL_LOG: &str = "/run/varmint/shell.log";
const DPKG_LOG: &str = "/var/log/dpkg.log";
const ACCT_ROTATE_SIZE: u64 = 1 << 20;
const IN_MODIFY: u32 = 0x2;
const IN_CREATE: u32 = 0x100;

struct Telemetry {
    link: Arc<Link>,
    shell_offset: u64,
    dpkg_offset: u64,
    known_tools: BTreeSet<(String, String)>,
    mise_installs: PathBuf,
    acct_generation: u32,
    acct_path: PathBuf,
    acct_offset: u64,
}

struct Record {
    ended_at: f64,
    command: String,
    elapsed_ms: f64,
    cpu_ms: f64,
    exit_code: i32,
    uid: u32,
}

pub fn start(link: Arc<Link>, account: &Account) {
    let mise_installs = Path::new(&account.home).join(".local/share/mise/installs");
    fs::create_dir_all(DIR).expect("failed to create /run/varmint");
    let _ = fs::set_permissions(DIR, std::os::unix::fs::PermissionsExt::from_mode(0o755));
    if !Path::new(SHELL_LOG).exists() {
        File::create(SHELL_LOG).expect("failed to create shell.log");
        let path = CString::new(SHELL_LOG).unwrap();
        unsafe {
            libc::chown(path.as_ptr(), account.uid, account.gid);
        }
    }

    let shell_offset = fs::metadata(SHELL_LOG).map(|metadata| metadata.len()).unwrap_or(0);
    let dpkg_offset = fs::metadata(DPKG_LOG).map(|metadata| metadata.len()).unwrap_or(0);
    let known_tools = mise_tools(&mise_installs);

    let mut telemetry = Telemetry {
        link,
        shell_offset,
        dpkg_offset,
        known_tools,
        mise_installs,
        acct_generation: 0,
        acct_path: PathBuf::new(),
        acct_offset: 0,
    };
    telemetry.start_accounting();

    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    assert!(fd >= 0, "inotify_init1 failed: {}", io::Error::last_os_error());
    for (path, mask) in [(DIR, IN_MODIFY), ("/var/log", IN_MODIFY | IN_CREATE)] {
        let path = CString::new(path).unwrap();
        let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
        assert!(watch >= 0, "inotify_add_watch failed: {}", io::Error::last_os_error());
    }

    thread::Builder::new()
        .name("varmint-telemetry".into())
        .spawn(move || {
            let mut buffer = [0u8; 65536];
            loop {
                let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
                if count <= 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                telemetry.collect();
            }
        })
        .unwrap();
}

impl Telemetry {
    fn start_accounting(&mut self) {
        self.acct_generation += 1;
        self.acct_path = PathBuf::from(format!("{DIR}/acct.{}", self.acct_generation));
        self.acct_offset = 0;
        if let Err(error) = File::create(&self.acct_path) {
            eprintln!("varmint-agent: failed to create {}: {error}", self.acct_path.display());
            return;
        }
        let path = CString::new(self.acct_path.as_os_str().as_encoded_bytes()).unwrap();
        if unsafe { libc::acct(path.as_ptr()) } != 0 {
            eprintln!(
                "varmint-agent: enabling process accounting failed: {}",
                io::Error::last_os_error()
            );
        }
    }

    fn collect(&mut self) {
        let processes = self.processes();
        let commands = self.commands();
        let packages = self.packages();
        if processes.is_empty() && commands.is_empty() && packages.is_empty() {
            return;
        }
        let report = json!({
            "processes": processes.iter().map(|record| json!({
                "ended_at": record.ended_at,
                "command": &record.command,
                "elapsed_ms": record.elapsed_ms,
                "cpu_ms": record.cpu_ms,
                "exit_code": record.exit_code,
                "uid": record.uid,
            })).collect::<Vec<_>>(),
            "commands": commands,
            "packages": packages,
        });
        let _ = self
            .link
            .send(0, kind::TELEMETRY, &serde_json::to_vec(&report).unwrap());
    }

    fn processes(&mut self) -> Vec<Record> {
        let path = self.acct_path.clone();
        let mut offset = self.acct_offset;
        let mut records = self.read_accounting(&path, &mut offset);
        self.acct_offset = offset;
        if self.acct_offset >= ACCT_ROTATE_SIZE {
            let old = self.acct_path.clone();
            let mut offset = self.acct_offset;
            self.start_accounting();
            records.extend(self.read_accounting(&old, &mut offset));
            let _ = fs::remove_file(old);
        }
        records
    }

    fn read_accounting(&self, path: &Path, offset: &mut u64) -> Vec<Record> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(_) => return Vec::new(),
        };
        if file.seek(SeekFrom::Start(*offset)).is_err() {
            return Vec::new();
        }
        let mut data = Vec::new();
        if file.read_to_end(&mut data).is_err() {
            return Vec::new();
        }
        let complete = data.len() - data.len() % ACCT_SIZE;
        *offset += complete as u64;
        data[..complete]
            .chunks_exact(ACCT_SIZE)
            .map(|record| {
                let record = AcctV3::parse(record);
                Record {
                    ended_at: f64::from(record.btime) + f64::from(record.etime),
                    command: record.command(),
                    elapsed_ms: f64::from(record.etime) * 1000.0,
                    cpu_ms: (f64::from(compress(record.utime)) + f64::from(compress(record.stime))) * 10.0,
                    exit_code: exit_code(record.exitcode as i32),
                    uid: record.uid,
                }
            })
            .collect()
    }

    fn commands(&mut self) -> Vec<serde_json::Value> {
        let Ok(mut file) = File::open(SHELL_LOG) else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(self.shell_offset)).is_err() {
            return Vec::new();
        }
        let mut data = Vec::new();
        if file.read_to_end(&mut data).is_err() {
            return Vec::new();
        }
        let complete = data
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |index| index + 1);
        self.shell_offset += complete as u64;
        data[..complete]
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .filter_map(|line| {
                let line = String::from_utf8_lossy(line);
                let mut fields = line.splitn(4, '\t');
                let started = fields.next()?.parse::<u64>().ok()?;
                let ended = fields.next()?.parse::<u64>().ok()?;
                let status = fields.next()?.parse::<i32>().ok()?;
                let command = fields.next()?.to_owned();
                Some(json!({
                    "started_at": started as f64 / 1e6,
                    "duration_ms": (ended as f64 - started as f64) / 1e3,
                    "exit_code": status,
                    "command": command,
                }))
            })
            .collect()
    }

    fn packages(&mut self) -> Vec<serde_json::Value> {
        let mut packages = Vec::new();
        if let Ok(mut file) = File::open(DPKG_LOG) {
            if file.seek(SeekFrom::Start(self.dpkg_offset)).is_ok() {
                let mut data = Vec::new();
                if file.read_to_end(&mut data).is_ok() {
                    let complete = data
                        .iter()
                        .rposition(|&byte| byte == b'\n')
                        .map_or(0, |index| index + 1);
                    self.dpkg_offset += complete as u64;
                    for line in data[..complete].split(|&byte| byte == b'\n') {
                        let line = String::from_utf8_lossy(line);
                        let fields: Vec<&str> = line.split_whitespace().collect();
                        // 2026-10-11 16:20:01 install curl:arm64 <none> 8.14.1-2
                        if fields.len() == 6 && fields[2] == "install" {
                            if let Some(at) = timestamp(fields[0], fields[1]) {
                                let name = fields[3].split(':').next().unwrap_or(fields[3]);
                                packages.push(json!({
                                    "installed_at": at,
                                    "manager": "apt",
                                    "name": name,
                                    "version": fields[5],
                                }));
                            }
                        }
                    }
                }
            }
        }

        let tools = mise_tools(&self.mise_installs);
        let now = crate::now_ms() as f64 / 1000.0;
        for (tool, version) in &tools {
            if !self.known_tools.contains(&(tool.clone(), version.clone())) {
                packages.push(json!({
                    "installed_at": now,
                    "manager": "mise",
                    "name": tool,
                    "version": version,
                }));
            }
        }
        self.known_tools = tools;
        packages
    }
}

fn mise_tools(installs: &Path) -> BTreeSet<(String, String)> {
    let mut tools = BTreeSet::new();
    let Ok(entries) = fs::read_dir(installs) else {
        return tools;
    };
    for tool in entries.flatten() {
        if !tool.path().is_dir() {
            continue;
        }
        let Ok(versions) = fs::read_dir(tool.path()) else {
            continue;
        };
        for version in versions.flatten() {
            let name = version.file_name().to_string_lossy().into_owned();
            let metadata = match version.path().symlink_metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if name.starts_with('.') || !metadata.is_dir() || metadata.file_type().is_symlink() {
                continue;
            }
            tools.insert((tool.file_name().to_string_lossy().into_owned(), name));
        }
    }
    tools
}

fn compress(value: u16) -> u32 {
    (u32::from(value) & 0x1FFF) << (3 * (u32::from(value) >> 13))
}

fn timestamp(date: &str, time: &str) -> Option<f64> {
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let year = date.next().flatten()?;
    let month = date.next().flatten()?;
    let day = date.next().flatten()?;
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    let hour = time.next().flatten()?;
    let minute = time.next().flatten()?;
    let second = time.next().flatten()?;
    let days = days_from_civil(year, month, day);
    Some((days * 86400 + hour * 3600 + minute * 60 + second) as f64)
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

/// Bytes of `struct acct_v3` from linux/acct.h.
const ACCT_SIZE: usize = 64;

#[allow(dead_code)]
struct AcctV3 {
    flag: u8,
    version: u8,
    tty: u16,
    exitcode: u32,
    uid: u32,
    gid: u32,
    pid: u32,
    ppid: u32,
    btime: u32,
    etime: f32,
    utime: u16,
    stime: u16,
    mem: u16,
    io: u16,
    rw: u16,
    minflt: u16,
    majflt: u16,
    swaps: u16,
    comm: [u8; 16],
}

impl AcctV3 {
    fn parse(bytes: &[u8]) -> Self {
        let u16_at = |offset: usize| u16::from_ne_bytes(bytes[offset..offset + 2].try_into().unwrap());
        let u32_at = |offset: usize| u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
        Self {
            flag: bytes[0],
            version: bytes[1],
            tty: u16_at(2),
            exitcode: u32_at(4),
            uid: u32_at(8),
            gid: u32_at(12),
            pid: u32_at(16),
            ppid: u32_at(20),
            btime: u32_at(24),
            etime: f32::from_ne_bytes(bytes[28..32].try_into().unwrap()),
            utime: u16_at(32),
            stime: u16_at(34),
            mem: u16_at(36),
            io: u16_at(38),
            rw: u16_at(40),
            minflt: u16_at(42),
            majflt: u16_at(44),
            swaps: u16_at(46),
            comm: bytes[48..64].try_into().unwrap(),
        }
    }

    fn command(&self) -> String {
        let end = self.comm.iter().position(|&byte| byte == 0).unwrap_or(self.comm.len());
        String::from_utf8_lossy(&self.comm[..end]).into_owned()
    }
}

impl std::fmt::Debug for AcctV3 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("AcctV3").finish_non_exhaustive()
    }
}
