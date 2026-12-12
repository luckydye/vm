//! Applies the host's setup to the guest: clock, keys, mounts, seeds, mirrors and caches.
use crate::{
    HOST_ENVIRONMENT,
    agent::{Agent, registry},
    protocol::Setup,
};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

pub fn apply(agent: &Arc<Agent>, payload: &[u8]) -> (Vec<String>, Option<Arc<registry::Registry>>) {
    let setup = match serde_json::from_slice::<Setup>(payload) {
        Ok(setup) => setup,
        Err(error) => return (vec![format!("unreadable setup: {error}")], None),
    };

    set_clock(setup.time_ms);
    let mut errors = Vec::new();
    if let Some(timezone) = &setup.timezone {
        if let Err(error) = set_timezone(timezone) {
            errors.push(error);
        }
    }
    if let Err(error) = authorized_keys(&agent.account, &setup.authorized_keys) {
        errors.push(error);
    }
    // A variable from `vm run --env` wins over the cache's.
    let mut variables = agent.caches.serve(&setup.caches).unwrap_or_else(|error| {
        errors.push(error);
        BTreeMap::new()
    });
    variables.extend(setup.environment.clone());
    if let Err(error) = environment(&variables, agent.account.gid) {
        errors.push(error);
    }

    let mut mount_errors = Vec::new();
    for share in &setup.mounts {
        if let Err(error) = mount(share, agent.account.uid, agent.account.gid) {
            mount_errors.push(error);
        }
    }
    errors.extend(mount_errors.iter().cloned());
    if let Some(seeds) = &setup.seeds
        && mount_errors.is_empty()
    {
        errors.extend(copy_seeds(seeds, &agent.account));
    }
    if let Err(error) = compose_instructions(&agent.account) {
        errors.push(error);
    }

    let registries = if setup.registries.is_empty() {
        None
    } else {
        match registry::Registry::start(agent.link.clone(), agent.tokens.clone(), setup.registries.clone()) {
            Ok(registry) => Some(registry),
            Err(error) => {
                errors.push(error);
                None
            }
        }
    };
    (errors, registries)
}

fn set_clock(millis: u64) {
    let time = libc::timespec {
        tv_sec: (millis / 1000) as libc::time_t,
        tv_nsec: ((millis % 1000) * 1_000_000) as libc::c_long,
    };
    unsafe {
        libc::clock_settime(libc::CLOCK_REALTIME, &time);
    }
}

fn set_timezone(timezone: &str) -> Result<(), String> {
    let zone = fs::canonicalize(Path::new("/usr/share/zoneinfo").join(timezone))
        .map_err(|error| format!("unknown timezone {timezone}: {error}"))?;
    if !zone.starts_with("/usr/share/zoneinfo") || !zone.is_file() {
        return Err(format!("unknown timezone {timezone}"));
    }
    match fs::remove_file("/etc/localtime") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("failed to replace /etc/localtime: {error}")),
    }
    std::os::unix::fs::symlink(&zone, "/etc/localtime")
        .map_err(|error| format!("failed to set /etc/localtime: {error}"))?;
    fs::write("/etc/timezone", format!("{timezone}\n"))
        .map_err(|error| format!("failed to write /etc/timezone: {error}"))
}

fn authorized_keys(account: &crate::Account, keys: &str) -> Result<(), String> {
    let directory = Path::new(&account.home).join(".ssh");
    fs::create_dir_all(&directory).map_err(|error| format!("failed to create {}: {error}", directory.display()))?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("failed to set the mode of {}: {error}", directory.display()))?;
    let path = directory.join("authorized_keys");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    file.write_all(keys.as_bytes())
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("failed to set the mode of {}: {error}", path.display()))?;
    for path in [&directory, &path] {
        chown(path, account.uid, account.gid)?;
    }
    Ok(())
}

fn environment(variables: &BTreeMap<String, String>, gid: u32) -> Result<(), String> {
    HOST_ENVIRONMENT.lock().unwrap().clear();
    HOST_ENVIRONMENT
        .lock()
        .unwrap()
        .extend(variables.iter().map(|(key, value)| (key.clone(), value.clone())));

    let directory = Path::new("/run/varmint");
    fs::create_dir_all(directory).map_err(|error| format!("failed to create /run/varmint: {error}"))?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("failed to set the mode of /run/varmint: {error}"))?;
    let path = directory.join("environment");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o640)
        .open(&path)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    for (key, value) in variables {
        writeln!(file, "{key}={value}").map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640))
        .map_err(|error| format!("failed to set the mode of {}: {error}", path.display()))?;
    chown(&path, 0, gid)?;
    Ok(())
}

fn mounted(path: &Path) -> bool {
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    mounts
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .any(|entry| Path::new(entry) == path)
}

fn mount(share: &crate::protocol::GuestMount, uid: u32, gid: u32) -> Result<(), String> {
    let path = Path::new(&share.path);
    if mounted(path) {
        return Ok(());
    }
    if !path.is_dir() {
        fs::create_dir_all(path).map_err(|error| format!("failed to create {}: {error}", path.display()))?;
        chown(path, uid, gid)?;
    }
    let mut command = Command::new("mount");
    command.args(["-t", "virtiofs"]);
    if share.readonly {
        command.args(["-o", "ro"]);
    }
    command.arg(&share.tag).arg(path);
    let output = command
        .output()
        .map_err(|error| format!("failed to run mount: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "mounting {} at {} failed: {}",
            share.tag,
            path.display(),
            String::from_utf8_lossy(&output.stdout).trim()
        ))
    }
}

fn copy_seeds(seeds: &crate::protocol::GuestSeeds, account: &crate::Account) -> Vec<String> {
    let mut errors = Vec::new();
    for item in &seeds.items {
        let source = Path::new(&seeds.mount).join(&item.source);
        let target = PathBuf::from(&item.target);
        let mut missing = Vec::new();
        let mut parent = target.parent();
        while let Some(path) = parent
            && !path.exists()
        {
            missing.push(path.to_path_buf());
            parent = path.parent();
        }
        if let Err(error) = copy_tree(&source, &target) {
            errors.push(format!(
                "copying {} to {} failed: {error}",
                source.display(),
                target.display()
            ));
            continue;
        }
        if target.starts_with(&account.home) {
            for path in missing.iter().rev() {
                if let Err(error) = chown(path, account.uid, account.gid) {
                    errors.push(error);
                }
            }
            if let Err(error) = chown_tree(&target, account.uid, account.gid) {
                errors.push(error);
            }
        }
    }

    let output = Command::new("umount").arg(&seeds.mount).output();
    match output {
        Ok(output) if !output.status.success() => errors.push(format!(
            "unmounting the seeds failed: {}",
            String::from_utf8_lossy(&output.stdout).trim()
        )),
        Ok(_) => {}
        Err(error) => errors.push(format!("unmounting the seeds failed: {error}")),
    }
    errors
}

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    let metadata = fs::metadata(source)?;
    if metadata.is_dir() {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(&entry.path(), &target.join(entry.file_name()))?;
        }
        fs::set_permissions(target, metadata.permissions())?;
    } else {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(source, target)?;
        fs::set_permissions(target, metadata.permissions())?;
    }
    Ok(())
}

fn chown(path: &Path, uid: u32, gid: u32) -> Result<(), String> {
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    let path = std::ffi::CString::new(bytes).map_err(|_| "path contains a NUL byte".to_owned())?;
    if unsafe { libc::chown(path.as_ptr(), uid, gid) } != 0 {
        return Err(format!(
            "failed to change the owner of the seed files: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn chown_tree(root: &Path, uid: u32, gid: u32) -> Result<(), String> {
    let metadata = fs::symlink_metadata(root).map_err(|error| format!("failed to read {}: {error}", root.display()))?;
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(root.as_os_str());
    let path = std::ffi::CString::new(bytes).map_err(|_| "path contains a NUL byte".to_owned())?;
    if unsafe { libc::lchown(path.as_ptr(), uid, gid) } != 0 {
        return Err(format!(
            "failed to change the owner of {}: {}",
            root.display(),
            io::Error::last_os_error()
        ));
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(root).map_err(|error| format!("failed to read {}: {error}", root.display()))? {
            let entry = entry.map_err(|error| error.to_string())?;
            chown_tree(&entry.path(), uid, gid)?;
        }
    }
    Ok(())
}

fn compose_instructions(account: &crate::Account) -> Result<(), String> {
    let output = Command::new("/usr/sbin/runuser")
        .args([
            "-u",
            "varmint",
            "--",
            "/usr/local/libexec/varmint-instructions",
            &account.home,
        ])
        .output()
        .map_err(|error| format!("failed to run varmint-instructions: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "composing the agent instructions failed: {}",
            String::from_utf8_lossy(&output.stdout).trim()
        ))
    }
}
