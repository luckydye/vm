//! The machines of this host and of every node in `~/.vm/nodes`, polled one
//! listing at a time, and the actions on them. Actions run the vm CLI, like
//! `vm serve` does, so they behave exactly like the commands.

use super::report;
use crate::{
    cli,
    node::{Node, NodeConfig, Status},
    serve::{Host, Vm},
};
use gpui::{AppContext, AsyncApp, Context, Task, WeakEntity};
use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// How long the listing waits before asking again.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// A machine on this host or a node.
#[derive(Clone)]
pub struct Machine {
    /// The name the vm CLI takes: `NAME` here, `NODE/NAME` on a node.
    pub name: String,
    /// The node it runs on, `None` for this host.
    pub node: Option<String>,
    pub vm: Vm,
}

impl Machine {
    /// The name without the node.
    pub fn short_name(&self) -> &str {
        &self.vm.name
    }

    /// The host folders it was last started with, with the home as `~`.
    pub fn folders(&self) -> String {
        self.vm.mounts.iter().map(|mount| home_relative(&mount.host)).collect::<Vec<_>>().join(", ")
    }
}

/// `path` with the home directory written as `~`.
pub fn home_relative(path: &Path) -> String {
    let home = env::var_os("HOME").map(PathBuf::from).expect("HOME is not set");
    match path.strip_prefix(&home) {
        Ok(rest) => Path::new("~").join(rest).display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

/// The name of a folder, which names the machine opened on it and where it is mounted.
pub fn folder_name(folder: &Path) -> String {
    folder.file_name().expect("a chosen folder has a name").to_string_lossy().into_owned()
}

/// What a host offers, for the overview.
#[derive(Clone)]
pub struct HostUsage {
    /// `None` for this host.
    pub node: Option<String>,
    /// `None` while a configured node did not answer.
    pub host: Option<Host>,
    /// Why the node did not answer, if it did not.
    pub error: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Done,
    Error,
}

#[derive(Clone)]
pub struct Notice {
    pub text: String,
    pub tone: Tone,
    /// The machine the error is about, for its report.
    pub machine: Option<String>,
}

/// The size presets of a new machine.
#[derive(Clone, Copy, PartialEq)]
pub struct Preset {
    pub label: &'static str,
    pub cpus: usize,
    pub memory_mib: u64,
    pub disk_gib: u64,
}

pub const PRESETS: [Preset; 3] = [
    Preset { label: "Small", cpus: 2, memory_mib: 2048, disk_gib: 64 },
    Preset { label: "Standard", cpus: 4, memory_mib: 6144, disk_gib: 64 },
    Preset { label: "Large", cpus: 8, memory_mib: 16384, disk_gib: 128 },
];

/// A machine to create, or to start when it is already listed.
pub struct NewMachine {
    /// Random when empty, or the folder's name when there is one.
    pub name: String,
    /// A host folder mounted at `~/NAME` of the guest, NAME being the folder's name, as a project.
    pub folder: Option<PathBuf>,
    /// `None` for this host.
    pub node: Option<String>,
    pub preset: Preset,
    pub persist: bool,
}

pub struct Machines {
    /// Sorted by name, this host's first.
    pub machines: Vec<Machine>,
    pub hosts: Vec<HostUsage>,
    /// The nodes of `~/.vm/nodes`, for placing new machines.
    pub nodes: Vec<String>,
    /// Whether the first listing arrived.
    pub loaded: bool,
    /// Why the last listing, or a node in it, failed.
    pub errors: Vec<String>,
    /// Machines with an action under way, and `""` while one is created.
    pub pending: BTreeSet<String>,
    /// Whether an error report is on its way out.
    pub reporting: bool,
    pub notice: Option<Notice>,
    _poll: Task<()>,
}

struct Listing {
    machines: Vec<Machine>,
    hosts: Vec<HostUsage>,
    nodes: Vec<String>,
    errors: Vec<String>,
}

impl Machines {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            machines: Vec::new(),
            hosts: Vec::new(),
            nodes: Vec::new(),
            loaded: false,
            errors: Vec::new(),
            pending: BTreeSet::new(),
            reporting: false,
            notice: None,
            _poll: cx.spawn(async move |this, cx| poll(this, cx).await),
        }
    }

    pub fn find(&self, name: &str) -> Option<&Machine> {
        self.machines.iter().find(|machine| machine.name == name)
    }

    pub fn start(&mut self, name: &str, cx: &mut Context<Self>) {
        let machine = self.find(name).expect("starting a machine that is not listed");
        let mut args = vec!["run".to_owned(), machine.short_name().to_owned()];
        if let Some(node) = &machine.node {
            args.extend(["--node".to_owned(), node.clone()]);
        }
        self.act(name, args, format!("Started {name}"), cx);
    }

    pub fn stop(&mut self, name: &str, cx: &mut Context<Self>) {
        let args = vec!["stop".to_owned(), name.to_owned()];
        self.act(name, args, format!("Stopped {name}"), cx);
    }

    pub fn delete(&mut self, name: &str, cx: &mut Context<Self>) {
        let args = vec!["stop".to_owned(), "--delete".to_owned(), name.to_owned()];
        self.act(name, args, format!("Deleted {name}"), cx);
    }

    /// The name a new machine gets, `None` for a random one.
    pub fn new_name(new_name: &str, folder: Option<&Path>) -> Option<String> {
        match (new_name.is_empty(), folder) {
            (false, _) => Some(new_name.to_owned()),
            (true, Some(folder)) => Some(folder_name(folder)),
            (true, None) => None,
        }
    }

    pub fn create(&mut self, new: NewMachine, cx: &mut Context<Self>) {
        let name = Self::new_name(&new.name, new.folder.as_deref());
        // A folder's machine is started again rather than created twice, as `fp` does.
        let existing = name.as_deref().is_some_and(|name| self.find(name).is_some());
        let mut args = vec!["run".to_owned()];
        args.extend(name);
        if let Some(node) = new.node {
            args.extend(["--node".to_owned(), node]);
        }
        if let Some(folder) = &new.folder {
            args.extend(["--mount".to_owned(), format!("{}:{}", folder.display(), folder_name(folder))]);
        }
        if !existing {
            if new.persist {
                args.push("--persist".to_owned());
            }
            args.extend([
                "--cpus".to_owned(),
                new.preset.cpus.to_string(),
                "--memory".to_owned(),
                new.preset.memory_mib.to_string(),
                "--disk".to_owned(),
                new.preset.disk_gib.to_string(),
            ]);
        }
        let done = if existing { "Started {}" } else { "Created {}" };
        self.act("", args, done.to_owned(), cx);
    }

    pub fn fail(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(Notice { text, tone: Tone::Error, machine: None });
        cx.notify();
    }

    /// The saved details of host `name`, to edit in the ui.
    pub fn host_config(name: &str) -> Result<NodeConfig, String> {
        NodeConfig::find(name)
    }

    /// Adds a host, or replaces the one named `original`.
    pub fn save_host(
        &mut self,
        config: &NodeConfig,
        original: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        NodeConfig::save(config, original)?;
        self.notice = Some(Notice { text: format!("Saved host {}", config.name), tone: Tone::Done, machine: None });
        self.refresh(cx);
        Ok(())
    }

    /// Removes a host and its token from `~/.vm/nodes`.
    pub fn remove_host(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        NodeConfig::remove(name)?;
        self.notice = Some(Notice { text: format!("Removed host {name}"), tone: Tone::Done, machine: None });
        self.refresh(cx);
        Ok(())
    }

    /// Lists again without waiting for the next poll, after the hosts changed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let listing = cx.background_spawn(async { list() }).await;
            this.update(cx, |this, cx| {
                this.apply(listing);
                cx.notify();
            })
            .expect("the machines outlive their actions");
        })
        .detach();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }

    /// Runs `vm ARGS`, then tells how it went and lists the machines again.
    /// `{}` in `done` is replaced by what the command printed.
    fn act(&mut self, key: &str, args: Vec<String>, done: String, cx: &mut Context<Self>) {
        let key = key.to_owned();
        let machine = (!key.is_empty()).then(|| key.clone());
        self.pending.insert(key.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { vm(&args) }).await;
            let listing = cx.background_spawn(async { list() }).await;
            this.update(cx, |this, cx| {
                this.pending.remove(&key);
                this.notice = Some(match result {
                    Ok(output) => Notice {
                        text: done.replace("{}", output.trim()),
                        tone: Tone::Done,
                        machine: None,
                    },
                    Err(error) => Notice { text: error, tone: Tone::Error, machine },
                });
                this.apply(listing);
                cx.notify();
            })
            .expect("the machines outlive their actions");
        })
        .detach();
    }

    /// Files the shown error to `errors.log`, and to the reporter the
    /// environment names when `send` is set.
    pub fn report_notice(&mut self, send: bool, cx: &mut Context<Self>) {
        if self.reporting {
            return;
        }
        let Some(notice) = self.notice.as_ref().filter(|notice| notice.tone == Tone::Error) else {
            return;
        };
        let error = notice.text.clone();
        let machine = notice.machine.clone();
        let shown = error.clone();
        let about = machine.clone();
        self.reporting = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { report::record(&error, machine.as_deref(), send) }).await;
            this.update(cx, |this, cx| {
                this.reporting = false;
                this.notice = Some(match result {
                    Ok(filed) => {
                        let path = home_relative(&filed.path);
                        match filed.delivery {
                            report::Delivery::Local => Notice {
                                text: format!("Saved the error report to {path}"),
                                tone: Tone::Done,
                                machine: None,
                            },
                            report::Delivery::Sent => Notice {
                                text: "Saved and sent the error report".to_owned(),
                                tone: Tone::Done,
                                machine: None,
                            },
                            report::Delivery::Failed(failure) => Notice {
                                text: format!(
                                    "Saved the error report to {path}, but sending it failed: {failure}\n\n{shown}"
                                ),
                                tone: Tone::Error,
                                machine: about,
                            },
                        }
                    }
                    Err(failure) => Notice {
                        text: format!("Could not save the error report: {failure}\n\n{shown}"),
                        tone: Tone::Error,
                        machine: about,
                    },
                });
                cx.notify();
            })
            .expect("the machines outlive their reports");
        })
        .detach();
    }

    fn apply(&mut self, listing: Listing) {
        self.machines = listing.machines;
        self.hosts = listing.hosts;
        self.nodes = listing.nodes;
        self.errors = listing.errors;
        self.loaded = true;
    }
}

/// Lists the machines until the model goes away, one listing at a time, so
/// slow nodes never pile up requests.
async fn poll(this: WeakEntity<Machines>, cx: &mut AsyncApp) {
    loop {
        let listing = cx.background_spawn(async { list() }).await;
        let alive = this.update(cx, |this, cx| {
            this.apply(listing);
            cx.notify();
        });
        if alive.is_err() {
            return;
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
    }
}

fn list() -> Listing {
    let mut listing = Listing { machines: Vec::new(), hosts: Vec::new(), nodes: Vec::new(), errors: Vec::new() };
    let mut statuses = Vec::new();
    match Status::local() {
        Ok(status) => {
            listing.hosts.push(HostUsage {
                node: None,
                host: Some(status.host.clone()),
                error: None,
            });
            statuses.push((None, status));
        }
        Err(error) => listing.errors.push(error),
    }
    match Node::load() {
        Ok(nodes) => {
            listing.nodes = nodes.iter().map(|node| node.name.clone()).collect();
            for (name, result) in cli::remote_statuses(nodes) {
                match result {
                    Ok(status) => {
                        listing.hosts.push(HostUsage {
                            node: Some(name.clone()),
                            host: Some(status.host.clone()),
                            error: None,
                        });
                        statuses.push((Some(name), status));
                    }
                    Err(error) => {
                        listing.errors.push(format!("node {name}: {error}"));
                        // Keep a host that does not answer listed, so it can
                        // still be edited or removed in the ui.
                        listing.hosts.push(HostUsage {
                            node: Some(name),
                            host: None,
                            error: Some(error),
                        });
                    }
                }
            }
        }
        Err(error) => listing.errors.push(error),
    }
    for (node, status) in statuses {
        let mut machines: Vec<Machine> = status
            .vms
            .into_iter()
            .map(|vm| Machine {
                name: match &node {
                    Some(node) => format!("{node}/{}", vm.name),
                    None => vm.name.clone(),
                },
                node: node.clone(),
                vm,
            })
            .collect();
        machines.sort_by(|a, b| a.name.cmp(&b.name));
        listing.machines.extend(machines);
    }
    listing
}

/// Runs this vm binary with `args` and returns what it printed, or its error.
fn vm(args: &[String]) -> Result<String, String> {
    let exe = env::current_exe().map_err(|error| format!("failed to find the vm binary: {error}"))?;
    let output = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("failed to run vm: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    match output.status.success() {
        true => Ok(stdout),
        false => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr.trim().trim_start_matches("vm: ");
            Err(match message.is_empty() {
                true => format!("vm {} failed with {}", args.join(" "), output.status),
                false => message.to_owned(),
            })
        }
    }
}
