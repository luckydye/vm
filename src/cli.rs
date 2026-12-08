use crate::{
    clipboard, help, node, screen, serve,
    config::{self, GUEST_ENVIRONMENT_VARIABLE, Hardware, Mount, Seed},
    instance::{self, Instance, Launch},
    keymap,
    machine::MAX_SHARES,
    node::{Status, Target, Wire},
    protocol::{self, Codec, Frame, InputEvent, Request, Session, kind, screen_handoff},
    store::{self, Grant},
    suspend,
    virtio::input::keys::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, KEY_LEFTSHIFT},
    vmm,
};
use crossterm::terminal;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    mem,
    net::TcpListener,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{fs::PermissionsExt, net::UnixListener, process::CommandExt},
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const DEFAULT_HARDWARE: Hardware = Hardware {
    persist: false,
    cpus: 4,
    memory_mib: 4096,
    disk_gib: 64,
    width: 1920,
    height: 1200,
};

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("vm: {message}");
    std::process::exit(1)
}

pub fn main() {
    write_default_commands();
    let args: Vec<String> = env::args().skip(1).collect();
    let Some((command, args)) = args.split_first() else {
        print!("{}", help::overview(&help::commands(&DEFAULT_HARDWARE), &user_command_summaries()));
        return;
    };

    if command == "help" || command == "--help" || command == "-h" {
        match args.first() {
            None => print!("{}", help::overview(&help::commands(&DEFAULT_HARDWARE), &user_command_summaries())),
            Some(name) => print!("{}", help::command(&command_help(name))),
        }
        return;
    }
    let builtin = help::commands(&DEFAULT_HARDWARE).iter().any(|known| known.name == command);
    let before_separator = args.iter().take_while(|arg| *arg != "--");
    if builtin && before_separator.into_iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{}", help::command(&command_help(command)));
        return;
    }

    match command.as_str() {
        "run" => run(args),
        "ls" => list(args),
        "stop" => stop_all(args),
        "save" => save(args),
        "ssh" => ssh(args),
        "proxy" => proxy(args),
        "screenshot" => screenshot(args),
        "screen" => screen_command(args),
        "stream" => stream(args),
        "input" => input(args),
        "move" => move_pointer(args),
        "click" => click(args),
        "type" => type_text(args),
        "key" => key(args),
        "scroll" => scroll(args),
        "nodes" => nodes_command(args),
        "serve" => serve_command(args),
        "rex" => rex(args),
        "ui" => ui_command(args),
        "store" => store_command(args),
        "mcp" => mcp_command(args),
        "__vmm" => vmm_process(args),
        _ => user_command(command, args),
    }
}

/// Keeps a session named after every running VM in the local Rex server.
fn rex(args: &[String]) {
    match args {
        [] => {}
        [command, names @ ..] if command == "reopen" => {
            rex_reopen(names);
            return;
        }
        _ => usage_error("rex"),
    }
    let vm = env::current_exe()
        .and_then(|path| path.canonicalize())
        .unwrap_or_else(|error| fail(error));
    let rex = rex_binary();
    let mut child = Command::new(&rex)
        .args(["--autostart=false", "do", "-"])
        .arg(format!("vm={}", vm.display()))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| fail(format!("failed to run {}: {error}", rex.display())));
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin
        .write_all(include_str!("rex.lua").as_bytes())
        .unwrap_or_else(|error| fail(format!("failed to send the script to rex: {error}")));
    drop(stdin);
    let status = child.wait().unwrap_or_else(|error| fail(format!("failed to wait for rex: {error}")));
    std::process::exit(status.code().unwrap_or(1));
}

/// Asks the running `vm rex` to reopen one or every closed VM session.
fn rex_reopen(names: &[String]) {
    let path = instance::home().join("rex.reopen");
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap_or_else(|error| fail(format!("failed to write {}: {error}", path.display())));
    let mut request = String::new();
    if names.is_empty() {
        request.push_str("*\n");
    } else {
        for name in names {
            request.push_str(name);
            request.push('\n');
        }
    }
    file.write_all(request.as_bytes())
        .unwrap_or_else(|error| fail(format!("failed to write {}: {error}", path.display())));
    match names {
        [] => println!("vm rex: will replace every running VM session"),
        [name] => println!("vm rex: will replace the session for {name}"),
        names => println!("vm rex: will replace sessions for {}", names.join(", ")),
    }
}

/// The Rex CLI, including the app bundle's copy, since init.lua starts this
/// with the server's small PATH.
fn rex_binary() -> PathBuf {
    if let Some(path) = env::var_os("REX") {
        return PathBuf::from(path);
    }
    if let Some(directory) = env::var_os("REX_BIN_DIR") {
        let path = PathBuf::from(directory).join("rex");
        if path.is_file() {
            return path;
        }
    }
    if let Some(home) = env::var_os("HOME") {
        for path in [
            PathBuf::from(&home).join(".local/bin/rex"),
            PathBuf::from(&home).join(
                "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
            ),
        ] {
            if path.is_file() {
                return path;
            }
        }
    }
    for path in ["/usr/bin/rex", "/usr/local/bin/rex"] {
        let path = PathBuf::from(path);
        if path.is_file() {
            return path;
        }
    }
    PathBuf::from("rex")
}

fn user_commands_dir() -> PathBuf {
    instance::home().join("commands")
}

/// Commands a new ~/.vm/commands starts with; they are the user's to change or delete.
const DEFAULT_COMMANDS: [(&str, &str); 1] = [("pull", include_str!("../commands/pull"))];

/// Creates ~/.vm/commands with the default commands unless it exists. The
/// directory is filled aside and renamed into place, so concurrent vm
/// processes never see it half written.
fn write_default_commands() {
    let dir = user_commands_dir();
    if dir.exists() {
        return;
    }
    let partial = instance::home().join(format!(".commands-{}", std::process::id()));
    fs::create_dir_all(&partial)
        .unwrap_or_else(|error| fail(format!("failed to create {}: {error}", partial.display())));
    for (name, script) in DEFAULT_COMMANDS {
        let path = partial.join(name);
        fs::write(&path, script).unwrap_or_else(|error| fail(format!("failed to write {}: {error}", path.display())));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|error| fail(format!("failed to make {} executable: {error}", path.display())));
    }
    if let Err(error) = fs::rename(&partial, &dir) {
        fs::remove_dir_all(&partial)
            .unwrap_or_else(|error| fail(format!("failed to remove {}: {error}", partial.display())));
        if !dir.exists() {
            fail(format!("failed to create {}: {error}", dir.display()));
        }
    }
}

/// Executables in ~/.vm/commands, the user's own vm commands.
fn user_commands() -> Vec<String> {
    let Ok(entries) = fs::read_dir(user_commands_dir()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| {
            entry
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Each user command with its summary: the first comment line after the
/// shebang, or nothing when the file has none.
fn user_command_summaries() -> Vec<(String, String)> {
    user_commands()
        .into_iter()
        .map(|name| {
            let file = File::open(user_commands_dir().join(&name))
                .unwrap_or_else(|error| fail(format!("failed to read command {name}: {error}")));
            let second_line = BufReader::new(file.take(4096)).lines().nth(1).and_then(Result::ok);
            let summary = second_line.and_then(|line| line.strip_prefix("# ").map(str::to_owned)).unwrap_or_default();
            (name, summary)
        })
        .collect()
}

/// Runs ~/.vm/commands/NAME with the remaining arguments.
fn user_command(name: &str, args: &[String]) -> ! {
    if !user_commands().iter().any(|command| command == name) {
        unknown_command(name);
    }
    let executable = env::current_exe()
        .and_then(|path| path.canonicalize())
        .unwrap_or_else(|error| fail(error));
    let error = Command::new(user_commands_dir().join(name))
        .args(args)
        .env("VM", executable)
        .exec();
    fail(format!("failed to run {}: {error}", user_commands_dir().join(name).display()))
}

fn command_help(name: &str) -> help::Command {
    help::commands(&DEFAULT_HARDWARE)
        .into_iter()
        .find(|command| command.name == name)
        .unwrap_or_else(|| unknown_command(name))
}

fn unknown_command(name: &str) -> ! {
    eprintln!("vm: unknown command {name:?}\nRun `vm help` to list the commands.");
    std::process::exit(2)
}

/// Wrong arguments: the command's usage and where to find more.
fn usage_error(command: &str) -> ! {
    eprintln!("vm: {}", help::usage_error(&command_help(command)));
    std::process::exit(2)
}

fn name_arg<'a>(command: &str, args: &'a [String]) -> &'a str {
    args.first().unwrap_or_else(|| usage_error(command))
}

fn open(name: &str) -> Instance {
    Instance::open(name).unwrap_or_else(|error| fail(error))
}

fn resolve(name: &str) -> Target {
    Target::resolve(name).unwrap_or_else(|error| fail(error))
}

fn parse<T: std::str::FromStr>(value: Option<&String>, what: &str) -> T {
    value
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| fail(format!("invalid {what}")))
}

const ADJECTIVES: [&str; 64] = [
    "amber", "bold", "brave", "brisk", "calm", "clever", "cosmic", "crisp", "curly", "dapper", "eager", "fancy",
    "fluffy", "fuzzy", "gentle", "giddy", "glossy", "golden", "grumpy", "happy", "hasty", "humble", "icy", "jolly",
    "keen", "lazy", "lively", "lucky", "mellow", "merry", "mighty", "misty", "nimble", "noble", "odd", "plucky",
    "polite", "proud", "quick", "quiet", "rapid", "rusty", "shiny", "shy", "silly", "sleepy", "sly", "smooth",
    "snappy", "sneaky", "sparkly", "speedy", "spicy", "steady", "sunny", "swift", "tidy", "tiny", "witty",
    "wobbly", "zany", "zesty", "breezy", "dusty",
];

const ANIMALS: [&str; 64] = [
    "badger", "beaver", "bison", "bobcat", "camel", "cobra", "condor", "coyote", "crane", "cricket", "dingo",
    "dolphin", "donkey", "eagle", "falcon", "ferret", "finch", "gecko", "gopher", "heron", "hornet", "hyena",
    "ibis", "iguana", "jackal", "jaguar", "koala", "lemur", "lizard", "llama", "lynx", "magpie", "marmot", "mink",
    "moose", "newt", "ocelot", "orca", "osprey", "otter", "panda", "parrot", "pelican", "puffin", "python",
    "quail", "rabbit", "raven", "salmon", "seal", "shrew", "skunk", "sloth", "stoat", "tapir", "toad", "toucan",
    "turtle", "viper", "walrus", "weasel", "wombat", "yak", "zebra",
];

/// A random adjective-animal name such as `swift-otter`.
fn random_name() -> String {
    let random = uuid::Uuid::new_v4().as_u128();
    let adjective = ADJECTIVES[(random % 64) as usize];
    let animal = ANIMALS[(random / 64 % 64) as usize];
    format!("{adjective}-{animal}")
}

/// A VM that `run` brought up: either booting now or already running.
enum Vm {
    Booting(Launch),
    Running(Instance),
}

impl Vm {
    fn instance(&self) -> &Instance {
        match self {
            Vm::Booting(launch) => &launch.instance,
            Vm::Running(instance) => instance,
        }
    }
}

struct RunOptions {
    name: Option<String>,
    /// Attach to a VM that already exists instead of creating one.
    no_create: bool,
    /// Minutes without clients before the VM suspends, 0 for never.
    idle_suspend: Option<u64>,
    wait_network: bool,
    mounts: Vec<String>,
    environment: Vec<String>,
    seeds: Vec<String>,
    grants: Vec<Grant>,
    hardware: Hardware,
    hardware_flags: bool,
    start_flags: bool,
    image: Option<String>,
    command: Vec<String>,
    execute: bool,
    node: Option<String>,
    any: bool,
}

enum Placement {
    Local,
    Remote(node::Node),
}

fn run(args: &[String]) {
    let started = Instant::now();
    let mut options = RunOptions {
        name: None,
        no_create: false,
        idle_suspend: None,
        wait_network: false,
        mounts: Vec::new(),
        environment: Vec::new(),
        seeds: Vec::new(),
        grants: Vec::new(),
        hardware: DEFAULT_HARDWARE,
        hardware_flags: false,
        start_flags: false,
        image: None,
        command: Vec::new(),
        execute: false,
        node: None,
        any: false,
    };

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            options.command = args.by_ref().cloned().collect();
            options.execute = true;
            break;
        }
        match arg.as_str() {
            "--wait-network" => options.wait_network = true,
            "--no-create" => options.no_create = true,
            "--idle-suspend" => {
                options.idle_suspend = Some(parse(args.next(), "--idle-suspend"));
                options.start_flags = true;
            }
            "--env" => {
                options
                    .environment
                    .push(args.next().unwrap_or_else(|| usage_error("run")).clone());
                options.start_flags = true;
            }
            "--seed" => {
                options
                    .seeds
                    .push(args.next().unwrap_or_else(|| usage_error("run")).clone());
                options.start_flags = true;
            }
            "--store" => {
                let spec = args.next().unwrap_or_else(|| fail("--store needs BUCKET[:ro]"));
                options
                    .grants
                    .push(Grant::parse(spec).unwrap_or_else(|error| fail(error)));
                options.start_flags = true;
            }
            "--mount" => {
                let spec = args.next().unwrap_or_else(|| fail("--mount needs HOST:GUEST[:ro]"));
                options.mounts.push(spec.clone());
            }
            "--base" => {
                options.image = Some(args.next().unwrap_or_else(|| usage_error("run")).clone());
                options.hardware_flags = true;
            }
            "--persist" => {
                options.hardware.persist = true;
                options.hardware_flags = true;
            }
            "--cpus" => {
                options.hardware.cpus = parse(args.next(), "--cpus");
                options.hardware_flags = true;
            }
            "--memory" => {
                options.hardware.memory_mib = parse(args.next(), "--memory");
                options.hardware_flags = true;
            }
            "--disk" => {
                options.hardware.disk_gib = parse(args.next(), "--disk");
                options.hardware_flags = true;
            }
            "--size" => {
                let size = args.next().unwrap_or_else(|| fail("--size needs WxH"));
                let (width, height) = size.split_once('x').unwrap_or_else(|| fail("--size needs WxH"));
                options.hardware.width = parse(Some(&width.to_owned()), "--size width");
                options.hardware.height = parse(Some(&height.to_owned()), "--size height");
                options.hardware_flags = true;
            }
            "--node" => {
                options.node = Some(args.next().unwrap_or_else(|| usage_error("run")).clone());
            }
            "--any" => options.any = true,
            _ if options.name.is_none() && !arg.starts_with('-') => options.name = Some(arg.clone()),
            _ => usage_error("run"),
        }
    }

    if let Some(name) = options.name.clone() {
        if let Some((node_name, vm_name)) = name.split_once('/') {
            if options.any {
                fail("--any needs a bare NAME; use --node for a NODE/NAME");
            }
            if let Some(explicit) = &options.node {
                if explicit != node_name {
                    fail(format!("{name} is on node {node_name}, not {explicit}"));
                }
            }
            options.node = Some(node_name.to_owned());
            options.name = Some(vm_name.to_owned());
        }
    }
    if options.any && options.node.is_some() {
        fail("--any and --node cannot be combined");
    }
    if options.no_create && options.name.is_none() {
        fail("--no-create needs a VM name");
    }

    let placement = if options.any {
        place_any(&options)
    } else {
        match &options.node {
            Some(name) if name == "local" => Placement::Local,
            Some(name) => Placement::Remote(node::Node::find(name).unwrap_or_else(|error| fail(error))),
            None => Placement::Local,
        }
    };

    match placement {
        Placement::Local => run_local(options, started),
        Placement::Remote(node) => run_remote(node, options),
    }
}

fn run_local(options: RunOptions, started: Instant) {
    let mounts: Vec<Mount> = options
        .mounts
        .iter()
        .map(|spec| Mount::parse(spec).unwrap_or_else(|error| fail(error)))
        .collect();
    if mounts.len() >= MAX_SHARES {
        fail(format!("at most {} mounts are supported", MAX_SHARES - 1));
    }
    let seeds = config::seeds(&options.seeds).unwrap_or_else(|error| fail(error));
    let environment = config::guest_environment(&options.environment).unwrap_or_else(|error| fail(error));
    if options.image.as_ref().is_some_and(|image| image.contains('/')) {
        fail("a local image name cannot contain a node; use --node or a bare image name");
    }
    instance::prune();

    let hardware = options.hardware;
    let (vm, created) = match options.name {
        Some(name) => match Instance::open(&name) {
            Ok(instance) => {
                if options.hardware_flags {
                    fail(format!("VM {name} already exists; its hardware and base cannot be changed"));
                }
                if options.no_create {
                    // --no-create only attaches, so it never boots a VM. A stale
                    // listing cannot undo `vm stop` by starting the VM again.
                    if !instance.is_running() {
                        fail(format!("VM {name} is not running"));
                    }
                    (Vm::Running(instance), false)
                } else {
                    match instance::start(&name).unwrap_or_else(|error| fail(error)) {
                        Some(launch) => (Vm::Booting(launch), false),
                        None => {
                            if options.start_flags {
                                fail(format!(
                                    "VM {name} is already running; stop it before changing its seeds, \
                                     stores, environment or idle suspend"
                                ));
                            }
                            // Naming the mounts it runs with is fine, so a project can be opened twice.
                            if !mounts.is_empty() && mounts != instance.mounts().unwrap_or_else(|error| fail(error)) {
                                fail(format!(
                                    "VM {name} is already running with other mounts; stop it before changing them"
                                ));
                            }
                            (Vm::Running(instance), false)
                        }
                    }
                }
            }
            Err(_) if options.no_create => fail(format!("VM {name} does not exist")),
            Err(_) => (
                Vm::Booting(
                    instance::create(&name, &hardware, options.image.as_deref()).unwrap_or_else(|error| fail(error)),
                ),
                true,
            ),
        },
        None => {
            let name = random_name();
            let launch =
                instance::create(&name, &hardware, options.image.as_deref()).unwrap_or_else(|error| fail(error));
            (Vm::Booting(launch), true)
        }
    };

    let booting = matches!(&vm, Vm::Booting(_));
    let persist = vm.instance().hardware().unwrap_or_else(|error| fail(error)).persist;
    // A persistent VM keeps the buckets it was last given.
    let mut grants = options.grants;
    if persist && booting {
        if grants.is_empty() {
            grants = vm.instance().stores().unwrap_or_else(|error| fail(error));
        } else {
            vm.instance().set_stores(&grants).unwrap_or_else(|error| fail(error));
        }
    }

    // A VM keeps the mounts it was last given, which `ls` reports and a persistent VM starts with again.
    let mut mounts = mounts;
    if booting {
        if mounts.is_empty() {
            mounts = vm
                .instance()
                .mounts()
                .unwrap_or_else(|error| fail(error))
                .iter()
                .map(|mount| Mount::parse(&mount.spec()).unwrap_or_else(|error| fail(error)))
                .collect();
        } else {
            vm.instance().set_mounts(&mounts).unwrap_or_else(|error| fail(error));
        }
    }

    let name = vm.instance().name.clone();
    if let Vm::Booting(launch) = vm {
        let idle_suspend = options.idle_suspend.unwrap_or(suspend::DEFAULT_IDLE_MINUTES);
        spawn_vmm(launch, idle_suspend, &mounts, &seeds, &grants, &environment);
    }

    let target = Target::Local(open(&name));
    let mut boot_ms = None;
    if booting {
        let control = node::request(&target, &Request::Wait).unwrap_or_else(|error| {
            let log = open(&name).log();
            let log = fs::read_to_string(&log).unwrap_or_default();
            let tail: Vec<&str> = log.lines().rev().take(20).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            fail(format!("VM {name} failed to boot: {error}\n{}", tail.join("\n")))
        });
        boot_ms = Some(control.reply.boot_ms.expect("wait reply without boot time") as f64 / 1000.0);
    }

    if options.wait_network {
        wait_for_network(&target);
    }

    if let Some(boot_ms) = boot_ms {
        eprintln!(
            "{name} ready in {:.2}s (guest boot {boot_ms:.2}s)",
            started.elapsed().as_secs_f64()
        );
    }

    if !options.execute {
        println!("{name}");
        // stdin, not stdout: `vm=$(vm run)` in a shell pipes stdout but still copies.
        if io::stdin().is_terminal() {
            clipboard::copy_text(name.as_bytes());
        }
        return;
    }

    // Run the command; a VM this run created and that is ephemeral is gone afterwards.
    let (session, interactive) = exec_session(options.command);
    let code = run_session(&target, session, interactive, true);
    if created && !persist {
        stop(&target);
    }
    std::process::exit(code);
}

fn run_remote(node: node::Node, options: RunOptions) {
    if !options.mounts.is_empty() {
        fail(
            "--mount shares a local directory, which a remote node cannot see; \
             use `vm ssh NAME -L` or copy files into the guest",
        );
    }
    if !options.seeds.is_empty() {
        fail("--seed copies local files, which a remote node cannot see; clone or copy files into the guest instead");
    }
    let environment = config::guest_environment(&options.environment).unwrap_or_else(|error| fail(error));
    let image = match options.image {
        Some(image) => match image.split_once('/') {
            Some((image_node, image)) => {
                if image_node != node.name {
                    fail(format!("image {image_node}/{image} is not on node {}", node.name));
                }
                Some(image.to_owned())
            }
            None => Some(image),
        },
        None => None,
    };
    let hardware = options.hardware;
    if options.no_create {
        let name = options.name.as_deref().unwrap_or_else(|| fail("--no-create needs a VM name"));
        let reply = node::rpc(&node, &serve::Request::Ls).unwrap_or_else(|error| fail(error));
        let exists = reply
            .vms
            .unwrap_or_default()
            .into_iter()
            .any(|vm| vm.name == name && !matches!(vm.state(), serve::State::Stopped));
        if !exists {
            fail(format!("VM {}/{name} does not exist or is stopped", node.name));
        }
    }
    let request = serve::Request::Run {
        name: options.name,
        base: image,
        persist: hardware.persist,
        cpus: options.hardware_flags.then_some(hardware.cpus),
        memory_mib: options.hardware_flags.then_some(hardware.memory_mib),
        disk_gib: options.hardware_flags.then_some(hardware.disk_gib),
        size: options.hardware_flags.then_some((hardware.width, hardware.height)),
        wait_network: options.wait_network,
        env: environment,
        stores: options.grants.iter().map(Grant::spec).collect(),
        idle_suspend: options.idle_suspend,
        no_create: options.no_create,
    };
    let reply = node::rpc(&node, &request).unwrap_or_else(|error| fail(error));
    let name = reply.name.unwrap_or_else(|| fail("the node did not return a VM name"));
    let created = reply.created.unwrap_or(false);
    let target = Target::Remote { node, name };
    let qualified = target.qualified_name();

    if !options.execute {
        println!("{qualified}");
        if io::stdin().is_terminal() {
            clipboard::copy_text(qualified.as_bytes());
        }
        return;
    }

    let (session, interactive) = exec_session(options.command);
    let code = run_session(&target, session, interactive, true);
    if created && !hardware.persist {
        stop(&target);
    }
    std::process::exit(code);
}

fn place_any(options: &RunOptions) -> Placement {
    if !options.mounts.is_empty() || !options.seeds.is_empty() {
        fail("--any cannot place local files; use --node local or --node NAME");
    }
    if options.image.is_some() || !options.grants.is_empty() {
        fail("--any cannot choose a node for --base or --store yet; use --node NAME");
    }
    let statuses = statuses();

    if let Some(name) = &options.name {
        let found: Vec<&Status> = statuses
            .iter()
            .filter(|status| status.vms.iter().any(|vm| &vm.name == name))
            .collect();
        match found.as_slice() {
            [status] => return placement_of(status),
            [] => {}
            _ => fail(format!(
                "VM {name} exists on {}; use NODE/NAME",
                found.iter().map(|status| status.label().to_owned()).collect::<Vec<_>>().join(", ")
            )),
        }
    }

    let mut candidates: Vec<&Status> = statuses
        .iter()
        .filter(|status| fits(status, &options.hardware))
        .collect();
    candidates.sort_by(|a, b| {
        let score = |status: &Status| {
            let memory = status.host.used_bytes as f64 / status.host.memory_bytes.max(1) as f64;
            let cpu = status.host.cpu_busy_ms as f64 / status.host.cpu_total_ms.max(1) as f64;
            memory * 4.0 + cpu
        };
        score(a)
            .total_cmp(&score(b))
            .then_with(|| a.label().cmp(b.label()))
    });
    match candidates.first() {
        Some(status) => placement_of(status),
        None => fail(format!(
            "no node has room for {} CPUs and {} MiB; configure nodes in {} or use --node",
            options.hardware.cpus,
            options.hardware.memory_mib,
            node::Node::config_path().display()
        )),
    }
}

fn placement_of(status: &Status) -> Placement {
    match &status.node {
        Some(node) => Placement::Remote(node.clone()),
        None => Placement::Local,
    }
}

fn fits(status: &Status, hardware: &Hardware) -> bool {
    let requested = hardware.memory_mib * 1024 * 1024;
    let free = status.host.memory_bytes.saturating_sub(status.host.used_bytes);
    let cpus = status.host.cpus == 0 || status.host.cpus >= hardware.cpus;
    cpus && free >= requested + requested / 10
}

/// How long `ls` and placement wait for all configured nodes together.
const NODE_TIMEOUT: Duration = Duration::from_secs(15);

/// Asks every node in parallel and returns the answers that arrived in time.
pub(crate) fn remote_statuses(nodes: Vec<node::Node>) -> Vec<(String, Result<Status, String>)> {
    let names: Vec<String> = nodes.iter().map(|node| node.name.clone()).collect();
    let (sender, receiver) = std::sync::mpsc::channel();
    for node in nodes {
        let sender = sender.clone();
        thread::spawn(move || {
            let result = Status::remote(&node);
            let _ = sender.send((node.name.clone(), result));
        });
    }
    drop(sender);

    let deadline = Instant::now() + NODE_TIMEOUT;
    let mut results = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining) {
            Ok(result) => results.push(result),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    for name in names {
        if !results.iter().any(|(answered, _)| answered == &name) {
            results.push((name, Err("did not answer within 15s".to_owned())));
        }
    }
    results.sort_by(|a, b| a.0.cmp(&b.0));
    results
}

/// The local status plus every configured node.
fn statuses() -> Vec<Status> {
    let mut statuses = vec![Status::local().unwrap_or_else(|error| fail(error))];
    let nodes = node::Node::load().unwrap_or_else(|error| fail(error));
    for (name, result) in remote_statuses(nodes) {
        match result {
            Ok(status) => statuses.push(status),
            Err(error) => eprintln!("vm: node {name}: {error}"),
        }
    }
    statuses
}

/// Blocks until the guest has a configured link and a running DNS resolver.
/// Both waits are systemd's own, so nothing here polls.
fn wait_for_network(target: &Target) {
    let argv = [
        "sudo",
        "sh",
        "-c",
        "/usr/lib/systemd/systemd-networkd-wait-online --any --timeout=30 && systemctl start systemd-resolved.service",
    ];
    let session = Session::Exec {
        argv: argv.map(str::to_owned).to_vec(),
    };
    let code = run_session(target, session, false, false);
    if code != 0 {
        fail(format!(
            "network in VM {} did not come up (exit code {code})",
            target.qualified_name()
        ));
    }
}

fn spawn_vmm(
    launch: Launch,
    idle_suspend: u64,
    mounts: &[Mount],
    seeds: &[Seed],
    grants: &[Grant],
    environment: &BTreeMap<String, String>,
) {
    let lock_fd = launch.lock.as_raw_fd();
    let listen_fd = launch.listener.as_raw_fd();
    set_inheritable(lock_fd, true);
    set_inheritable(listen_fd, true);

    let log = File::create(launch.instance.log()).unwrap_or_else(|error| fail(format!("failed to create log: {error}")));
    // Resolve symlinks: the VM process finds its helpers next to the real binary.
    let executable = env::current_exe()
        .and_then(|path| path.canonicalize())
        .unwrap_or_else(|error| fail(error));
    let mut command = Command::new(executable);
    command
        .arg("__vmm")
        .arg(&launch.instance.name)
        .arg(lock_fd.to_string())
        .arg(listen_fd.to_string())
        .arg("--idle-suspend")
        .arg(idle_suspend.to_string())
        .env(GUEST_ENVIRONMENT_VARIABLE, serde_json::to_string(environment).unwrap())
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap_or_else(|error| fail(error)))
        .stderr(log)
        .process_group(0);
    for mount in mounts {
        command.arg("--mount").arg(mount.spec());
    }
    for seed in seeds {
        command.arg("--seed").arg(seed.spec());
    }
    for grant in grants {
        command.arg("--store").arg(grant.spec());
    }
    command
        .spawn()
        .unwrap_or_else(|error| fail(format!("failed to start VM process: {error}")));
}

fn set_inheritable(fd: RawFd, inheritable: bool) {
    let flags = if inheritable { 0 } else { libc::FD_CLOEXEC };
    assert!(unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } == 0, "fcntl failed: {}", io::Error::last_os_error());
}

/// The virtio-fs server pins every directory the guest has cached with an open
/// fd, so the default soft limit runs out on any real project.
fn raise_open_file_limit() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    assert!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0, "getrlimit failed: {}", io::Error::last_os_error());
    limit.rlim_cur = limit.rlim_max.min(max_files_per_process());
    assert!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } == 0, "setrlimit failed: {}", io::Error::last_os_error());
}

/// macOS caps the soft limit below an unlimited hard limit.
#[cfg(target_os = "macos")]
fn max_files_per_process() -> libc::rlim_t {
    let mut per_process: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>();
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.maxfilesperproc".as_ptr(),
            (&raw mut per_process).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    assert!(result == 0, "sysctl kern.maxfilesperproc failed: {}", io::Error::last_os_error());
    per_process as libc::rlim_t
}

/// Linux caps every limit at `fs.nr_open`.
#[cfg(target_os = "linux")]
fn max_files_per_process() -> libc::rlim_t {
    fs::read_to_string("/proc/sys/fs/nr_open")
        .expect("failed to read /proc/sys/fs/nr_open")
        .trim()
        .parse()
        .expect("malformed /proc/sys/fs/nr_open")
}

/// Entry point of the detached VM process started by `vm run`.
fn vmm_process(args: &[String]) {
    let [name, lock_fd, listen_fd, rest @ ..] = args else {
        fail("internal: __vmm NAME LOCK_FD LISTEN_FD --idle-suspend MIN [--mount SPEC]...");
    };
    raise_open_file_limit();
    let mut idle_suspend = None;
    let mut mounts = Vec::new();
    let mut seeds = Vec::new();
    let mut grants = Vec::new();
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--idle-suspend" => idle_suspend = Some(parse::<u64>(rest.next(), "--idle-suspend")),
            "--mount" => {
                let spec = rest.next().unwrap_or_else(|| fail("internal: --mount needs a spec"));
                mounts.push(Mount::parse(spec).unwrap_or_else(|error| fail(error)));
            }
            "--seed" => {
                let spec = rest.next().unwrap_or_else(|| fail("internal: --seed needs a spec"));
                seeds.push(Seed::parse(spec).unwrap_or_else(|error| fail(error)));
            }
            "--store" => {
                let spec = rest.next().unwrap_or_else(|| fail("internal: --store needs a spec"));
                grants.push(Grant::parse(spec).unwrap_or_else(|error| fail(error)));
            }
            _ => fail(format!("internal: unexpected argument {arg}")),
        }
    }
    let idle_suspend = idle_suspend.unwrap_or_else(|| fail("internal: missing --idle-suspend"));
    let idle_suspend = (idle_suspend > 0).then(|| Duration::from_secs(idle_suspend * 60));
    let lock_fd: RawFd = parse(Some(lock_fd), "lock fd");
    let listen_fd: RawFd = parse(Some(listen_fd), "listen fd");

    // Helpers spawned by the VM must not keep the lock or the socket alive.
    set_inheritable(lock_fd, false);
    set_inheritable(listen_fd, false);
    let launch = Launch {
        instance: open(name),
        lock: unsafe { File::from_raw_fd(lock_fd) },
        listener: unsafe { UnixListener::from_raw_fd(listen_fd) },
    };

    let environment = env::var(GUEST_ENVIRONMENT_VARIABLE)
        .ok()
        .and_then(|json| serde_json::from_str::<BTreeMap<String, String>>(&json).ok())
        .unwrap_or_else(|| fail("internal: missing guest environment"));
    // Helpers started by the VM must not see the guest's secrets.
    unsafe { env::remove_var(GUEST_ENVIRONMENT_VARIABLE) };

    vmm::run(launch, idle_suspend, &mounts, &seeds, grants, environment).unwrap_or_else(|error| panic!("VM failed: {error:?}"));
}

/// `vm store`: the shared object store from the host, through the same
/// requests VMs make, but with every bucket.
fn store_command(args: &[String]) {
    let Some((subcommand, args)) = args.split_first() else {
        usage_error("store");
    };
    let (method, mut positional, mut query) = (subcommand.as_str(), Vec::new(), BTreeMap::new());
    let mut keep = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--versions" if method == "ls" => {
                query.insert("versions".to_owned(), String::new());
            }
            "--version" if method == "get" => {
                query.insert("versionId".to_owned(), args.next().unwrap_or_else(|| usage_error("store")).clone());
            }
            "--keep" if method == "gc" => keep = Some(parse::<u32>(args.next(), "--keep")),
            _ if !arg.starts_with('-') => positional.push(arg.clone()),
            _ => usage_error("store"),
        }
    }
    let request = |method: &str, bucket: &str, key: &str, query| store::Request {
        method: method.into(),
        bucket: bucket.into(),
        key: key.into(),
        query,
        length: None,
        content_type: None,
    };
    let request = match (method, positional.as_slice()) {
        ("ls", []) => request("GET", "", "", query),
        ("ls", [bucket]) => request("GET", bucket, "", query),
        ("ls", [bucket, prefix]) => {
            query.insert("prefix".to_owned(), prefix.clone());
            request("GET", bucket, "", query)
        }
        ("get", [bucket, key]) => request("GET", bucket, key, query),
        ("put", [bucket, key]) => request("PUT", bucket, key, query),
        ("rm", [bucket, key]) => request("DELETE", bucket, key, query),
        ("log", []) | ("log", [_]) => {
            for line in store::log(positional.first().map(String::as_str)).unwrap_or_else(|error| fail(error)) {
                println!("{line}");
            }
            return;
        }
        ("gc", []) => {
            let keep = keep.unwrap_or_else(|| fail("gc needs --keep N, the versions to keep of every key"));
            if keep == 0 {
                fail("--keep must be at least 1, the current version");
            }
            let (count, bytes) = store::gc(keep).unwrap_or_else(|error| fail(error));
            eprintln!("removed {count} versions, {bytes} bytes");
            return;
        }
        _ => usage_error("store"),
    };
    let response = store::handle(&store::Caller::Host, &request, &mut io::stdin().lock());
    let status = response.head.status;
    let mut stdout = io::stdout().lock();
    let mut body = Vec::new();
    response
        .send_body(|chunk| match status {
            200 => stdout.write_all(&chunk).unwrap_or_else(|error| fail(error)),
            _ => body.extend(chunk),
        })
        .unwrap_or_else(|error| fail(error));
    if status != 200 {
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap_or_else(|error| fail(error));
        fail(error["message"].as_str().expect("store errors have a message"));
    }
}

fn list(args: &[String]) {
    let mut node_name = None;
    let mut local_only = false;
    let mut as_json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--local" => local_only = true,
            "--node" => node_name = Some(args.next().unwrap_or_else(|| usage_error("ls")).clone()),
            "--json" => as_json = true,
            _ => usage_error("ls"),
        }
    }
    if local_only && node_name.is_some() {
        fail("--local and --node cannot be combined");
    }
    let statuses = match node_name {
        Some(name) => {
            let node = node::Node::find(&name).unwrap_or_else(|error| fail(error));
            let (_, result) = remote_statuses(vec![node])
                .pop()
                .expect("remote_statuses answers every node");
            vec![result.unwrap_or_else(|error| fail(error))]
        }
        None if local_only => vec![Status::local().unwrap_or_else(|error| fail(error))],
        None => statuses(),
    };

    let mut entries: Vec<(String, serve::Vm)> = Vec::new();
    for status in &statuses {
        for vm in &status.vms {
            let name = match status.node.is_some() {
                true => format!("{}/{}", status.label(), vm.name),
                false => vm.name.clone(),
            };
            entries.push((name, vm.clone()));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    if as_json {
        let vms: Vec<serde_json::Value> = entries
            .iter()
            .map(|(name, vm)| {
                serde_json::json!({
                    "name": name,
                    "state": state_name(vm.state()),
                    "persist": vm.hardware.persist,
                    "cpus": vm.hardware.cpus,
                    "memory_mib": vm.hardware.memory_mib,
                    "disk_gib": vm.hardware.disk_gib,
                    "size": format!("{}x{}", vm.hardware.width, vm.hardware.height),
                    "mounts": vm.mounts.iter().map(|mount| mount.spec()).collect::<Vec<_>>(),
                })
            })
            .collect();
        println!("{}", serde_json::json!({ "vms": vms }));
        return;
    }

    // In pipes only the names, one per line, as in `vm ls | vm stop`.
    if !io::stdout().is_terminal() {
        for (name, _) in entries {
            println!("{name}");
        }
        return;
    }
    if entries.is_empty() {
        println!("No VMs. Start one with: vm run");
        return;
    }
    println!("{:<30} {:<9} {:<8} {:>4} {:>8} {:>8}", "NAME", "STATE", "PERSIST", "CPUS", "MEMORY", "DISK");
    for (name, vm) in entries {
        println!(
            "{:<30} {:<9} {:<8} {:>4} {:>6}Mi {:>6}Gi",
            name,
            state_name(vm.state()),
            if vm.hardware.persist { "yes" } else { "no" },
            vm.hardware.cpus,
            vm.hardware.memory_mib,
            vm.hardware.disk_gib,
        );
    }
}

fn state_name(state: serve::State) -> &'static str {
    match state {
        serve::State::Stopped => "stopped",
        serve::State::Running => "running",
        serve::State::Suspended => "suspended",
    }
}

fn stop(target: &Target) {
    match target {
        Target::Local(instance) => {
            let persist = instance.hardware().unwrap_or_else(|error| fail(error)).persist;
            let lock = instance.lock_file();
            if persist {
                let code = run_session(target, Session::Exec { argv: vec!["sync".into()] }, false, false);
                if code != 0 {
                    fail(format!(
                        "sync in VM {} failed with exit code {code}",
                        target.qualified_name()
                    ));
                }
            }
            node::request(target, &Request::Stop).unwrap_or_else(|error| fail(error));
            // Blocks until the VM process has exited and released its lock.
            lock.lock().unwrap_or_else(|error| fail(error));
        }
        Target::Remote { node, name } => {
            node::rpc(
                node,
                &serve::Request::Stop {
                    name: name.clone(),
                },
            )
            .unwrap_or_else(|error| fail(error));
        }
    }
}

/// Stops a persistent VM and saves its disk as an image for `run --base`.
fn save(args: &[String]) {
    let [name, image] = args else {
        usage_error("save");
    };
    let target = resolve(name);
    match &target {
        Target::Local(instance) => {
            if !instance.hardware().unwrap_or_else(|error| fail(error)).persist {
                fail(format!(
                    "VM {name} is ephemeral and would be deleted when it stops; only persistent VMs can be saved"
                ));
            }
            if !instance.is_running() {
                fail(format!(
                    "VM {name} is stopped; start it with `vm run {name}` so its identity can be cleared"
                ));
            }
            instance::new_image(image).unwrap_or_else(|error| fail(error));

            // Like the published base image: VMs cloned from the image must not share
            // a machine id or SSH host keys. The guest generates new ones at boot.
            let argv = [
                "sudo",
                "sh",
                "-c",
                "truncate -s 0 /etc/machine-id && rm -f /var/lib/dbus/machine-id /etc/ssh/ssh_host_*",
            ];
            let session = Session::Exec {
                argv: argv.map(str::to_owned).to_vec(),
            };
            let code = run_session(&target, session, false, false);
            if code != 0 {
                fail(format!(
                    "clearing the identity of VM {name} failed with exit code {code}"
                ));
            }
            stop(&target);
            instance::save(instance, image).unwrap_or_else(|error| fail(error));
            eprintln!("saved {name} as image {image}; start VMs from it with `vm run --base {image}`");
        }
        Target::Remote { node, name } => {
            instance::validate_name(image, "image").unwrap_or_else(|error| fail(error));
            node::rpc(
                node,
                &serve::Request::Save {
                    name: name.clone(),
                    image: image.clone(),
                },
            )
            .unwrap_or_else(|error| fail(error));
            eprintln!(
                "saved {} as image {image} on node {}; start VMs from it with `vm run --node {} --base {image}`",
                target.qualified_name(),
                node.name,
                node.name
            );
        }
    }
}

/// The NAMEs, or without them the names on stdin, one per line, as in `vm ls | vm stop`.
fn names_or_stdin(command: &str, args: &[String]) -> Vec<String> {
    let names: Vec<String> = match args {
        [] if io::stdin().is_terminal() => usage_error(command),
        [] => io::stdin().lock().lines().map(|line| line.unwrap_or_else(|error| fail(error))).collect(),
        names => names.to_vec(),
    };
    names.iter().map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()).collect()
}

fn stop_all(args: &[String]) {
    let mut delete = false;
    let mut names = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--delete" => delete = true,
            _ if arg.starts_with('-') => usage_error("stop"),
            _ => names.push(arg.clone()),
        }
    }
    for name in names_or_stdin("stop", &names) {
        let target = resolve(&name);
        match &target {
            Target::Local(instance) => {
                if instance.is_running() {
                    stop(&target);
                }
                if delete && instance.dir.exists() {
                    instance::remove(instance);
                }
            }
            Target::Remote { node, name } => {
                let request = match delete {
                    true => serve::Request::Rm { name: name.clone() },
                    false => serve::Request::Stop { name: name.clone() },
                };
                node::rpc(node, &request).unwrap_or_else(|error| fail(error));
            }
        }
    }
}

const DEFAULT_SERVE_ADDRESS: &str = "127.0.0.1:7420";

fn serve_command(args: &[String]) {
    let (mut cert, mut key, mut address) = (None, None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cert" => cert = Some(PathBuf::from(args.next().unwrap_or_else(|| usage_error("serve")))),
            "--key" => key = Some(PathBuf::from(args.next().unwrap_or_else(|| usage_error("serve")))),
            _ if address.is_none() => address = Some(arg.as_str()),
            _ => usage_error("serve"),
        }
    }
    let address = address.unwrap_or(DEFAULT_SERVE_ADDRESS);
    let tls = match (cert, key) {
        (Some(cert), Some(key)) => Some(serve::tls::config(&cert, &key).unwrap_or_else(|error| fail(error))),
        (None, None) => None,
        _ => fail("--cert and --key go together"),
    };
    let token = serve::token().unwrap_or_else(|error| fail(error));
    let listener =
        TcpListener::bind(address).unwrap_or_else(|error| fail(format!("failed to listen on {address}: {error}")));
    // stderr is the event log, so this goes to stdout.
    println!("serving on {address}; clients authenticate with the token in {}", serve::token_path().display());
    serve::serve(listener, &token, tls)
}

fn nodes_command(args: &[String]) {
    let mut check = false;
    for arg in args {
        match arg.as_str() {
            "--check" => check = true,
            _ => usage_error("nodes"),
        }
    }
    let nodes = node::Node::load().unwrap_or_else(|error| fail(error));
    if nodes.is_empty() {
        println!(
            "No remote nodes. Add lines to {}: NAME ADDRESS TOKEN [CA]",
            node::Node::config_path().display()
        );
        return;
    }
    if !check {
        println!("{:<20} {:<28} TLS", "NAME", "ADDRESS");
        for node in nodes {
            println!(
                "{:<20} {:<28} {}",
                node.name,
                node.address,
                if node.uses_tls() { "yes" } else { "no" }
            );
        }
        return;
    }
    let mut failed = false;
    for (name, result) in remote_statuses(nodes) {
        match result {
            Ok(status) => println!("{:<20} ok ({} VMs)", name, status.vms.len()),
            Err(error) => {
                println!("{:<20} {error}", name);
                failed = true;
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
}

fn pty_session(argv: Vec<String>, interactive: bool) -> Session {
    let (cols, rows, pixel_width, pixel_height) = match interactive {
        true => match terminal::window_size() {
            Ok(window) => (window.columns, window.rows, window.width, window.height),
            Err(error) => fail(error),
        },
        false => (80, 24, 0, 0),
    };
    Session::Pty {
        argv,
        cols,
        rows,
        pixel_width,
        pixel_height,
        terminal: terminal_environment(),
    }
}

/// Programs like Claude Code only enable features such as Shift+Enter in terminals they recognize.
fn terminal_environment() -> BTreeMap<String, String> {
    let mut environment: BTreeMap<String, String> = ["TERM_PROGRAM", "TERM_PROGRAM_VERSION", "COLORTERM"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), env::var(key).ok()?)))
        .collect();
    environment.insert("TERM".into(), env::var("TERM").unwrap_or_else(|_| "xterm-256color".into()));
    environment
}

/// Like ssh: a terminal at both ends gets one in the guest, so interactive
/// programs work; scripts and pipes keep separate stdout and stderr. Without
/// a command it is a login shell.
fn exec_session(argv: Vec<String>) -> (Session, bool) {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let session = match (interactive, argv.is_empty()) {
        (true, _) => pty_session(argv, true),
        (false, true) => Session::Exec {
            argv: vec!["bash".into(), "-l".into()],
        },
        (false, false) => Session::Exec { argv },
    };
    (session, interactive)
}

fn proxy(args: &[String]) {
    let [name, port] = args else { usage_error("proxy") };
    let target = resolve(name);
    let port = parse(Some(port), "port");
    std::process::exit(run_session(&target, Session::Tcp { port }, false, true));
}

fn ssh(args: &[String]) {
    let name = name_arg("ssh", args);
    let target = resolve(name);
    install_ssh_keys(&target);
    let key = instance::ssh_key();
    let executable = env::current_exe()
        .and_then(|path| path.canonicalize())
        .unwrap_or_else(|error| fail(error));
    let error = Command::new("ssh")
        .arg("-o")
        .arg(format!("ProxyCommand='{}' proxy {name} 22", executable.display()))
        .args(["-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR"])
        .arg("-i")
        .arg(key)
        .arg(format!("varmint@{}", target.name()))
        .args(&args[1..])
        .exec();
    fail(format!("failed to run ssh: {error}"))
}

/// Puts the client's public keys into a remote guest, so `vm ssh` and scp can
/// authenticate with the key they use locally.
fn install_ssh_keys(target: &Target) {
    if target.node().is_none() {
        return;
    }
    let keys = instance::authorized_keys();
    let session = Session::Exec {
        argv: vec![
            "sh".into(),
            "-c".into(),
            "umask 077; mkdir -p ~/.ssh; cat >> ~/.ssh/authorized_keys; \
             chmod 700 ~/.ssh; chmod 600 ~/.ssh/authorized_keys"
                .into(),
        ],
    };
    let mut control = node::request(target, &Request::Open { session }).unwrap_or_else(|error| fail(error));
    protocol::write_frame(&mut control.writer, &Frame::new(0, kind::DATA, keys.into_bytes()))
        .unwrap_or_else(|error| fail(error));
    protocol::write_frame(&mut control.writer, &Frame::new(0, kind::EOF, Vec::new()))
        .unwrap_or_else(|error| fail(error));
    loop {
        let frame = protocol::read_frame(&mut control.reader)
            .unwrap_or_else(|error| fail(format!("VM {}: {error}", target.qualified_name())))
            .unwrap_or_else(|| fail(format!("VM {} closed the connection", target.qualified_name())));
        match frame.kind {
            kind::EXIT => {
                let code = i32::from_le_bytes(frame.payload.try_into().expect("malformed exit frame"));
                if code != 0 {
                    fail(format!(
                        "installing ssh keys in VM {} failed with exit code {code}",
                        target.qualified_name()
                    ));
                }
                return;
            }
            kind::DATA | kind::STDERR => {}
            other => fail(format!("unexpected frame kind {other} from the VM")),
        }
    }
}

/// How many frames a second `vm screen` asks for.
const SCREEN_FPS: u32 = 30;

/// Where the terminal's keys and size changes go while a session shows the
/// guest's screen in place of its output, see [`screen_handoff`].
struct Viewer {
    keys: mpsc::Sender<Vec<u8>>,
    resized: mpsc::Sender<()>,
}

/// The keys of a [`Viewer`], as the screen reads them from a terminal.
struct ViewerKeys {
    receiver: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Read for ViewerKeys {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            match self.receiver.recv() {
                Ok(keys) => self.pending = keys,
                // The session took the terminal back.
                Err(_) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.pending.len());
        buffer[..count].copy_from_slice(&self.pending[..count]);
        self.pending.drain(..count);
        Ok(count)
    }
}

/// A clipboard link shared by the screens a session shows, so each does not
/// open another connection.
type SharedPaste = Arc<Mutex<Box<dyn FnMut(clipboard::Content) -> io::Result<()> + Send>>>;

/// Shows `target`'s screen for the guest's `vm screen`, which waits for it.
fn show_guest_screen(target: &Target, writer: &Mutex<Wire>, viewer: &Mutex<Option<Viewer>>, link: &mut Option<SharedPaste>) {
    let tell = |bytes: &[u8]| {
        let _ = protocol::write_frame(&mut *writer.lock().unwrap(), &Frame::new(0, kind::DATA, bytes.to_vec()));
    };
    tell(screen_handoff::SHOWN);
    let mut show = || -> io::Result<()> {
        let paste = match link {
            Some(paste) => paste.clone(),
            None => {
                let paste: SharedPaste = Arc::new(Mutex::new(Box::new(clipboard_link(target).map_err(io::Error::other)?)));
                link.insert(paste).clone()
            }
        };
        let (keys, receiver) = mpsc::channel();
        let (resized, window_changes) = mpsc::channel();
        *viewer.lock().unwrap() = Some(Viewer { keys, resized });
        let keys = ViewerKeys { receiver, pending: Vec::new() };
        let result = view_screen(target, SCREEN_FPS, keys, window_changes, move || {
            (paste.lock().unwrap())(paste_content())
        });
        *viewer.lock().unwrap() = None;
        result
    };
    let result = show();
    // The screen gives the terminal back as it found it, which was raw.
    let _ = terminal::enable_raw_mode();
    if let Err(error) = result {
        eprint!("vm: VM {}: {error}\r\n", target.qualified_name());
    }
    tell(screen_handoff::DONE);
}

/// How many bytes at the end of `data` could start a [`screen_handoff::REQUEST`].
fn partial_request(data: &[u8]) -> usize {
    (1..screen_handoff::REQUEST.len())
        .rev()
        .find(|&length| data.ends_with(&screen_handoff::REQUEST[..length]))
        .unwrap_or(0)
}

/// Streams stdin/stdout through a guest session and returns its exit code.
fn run_session(target: &Target, session: Session, raw: bool, forward_stdin: bool) -> i32 {
    let control = node::request(target, &Request::Open { session }).unwrap_or_else(|error| fail(error));
    let mut writer = control.writer;
    let mut reader = control.reader;

    if raw {
        terminal::enable_raw_mode().unwrap_or_else(|error| fail(error));
    }
    let restore = || {
        if raw {
            let _ = terminal::disable_raw_mode();
        }
    };

    if !forward_stdin {
        protocol::write_frame(&mut writer, &Frame::new(0, kind::EOF, Vec::new())).unwrap_or_else(|error| fail(error));
    }
    // Stdin and resize frames come from different threads; whole frames only.
    let writer = Arc::new(Mutex::new(writer));
    let viewer = Arc::new(Mutex::new(None::<Viewer>));
    if forward_stdin {
        let (writer, viewer) = (writer.clone(), viewer.clone());
        thread::spawn(move || pump_stdin(&writer, raw, &viewer));
    }
    if raw {
        forward_resizes(writer.clone(), viewer.clone());
    }
    // Output that may be the start of a screen request, held for the next frame.
    let mut pending = Vec::new();
    let mut link = None;

    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    loop {
        let frame = match protocol::read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                restore();
                fail("connection to the VM closed")
            }
            Err(error) => {
                restore();
                fail(error)
            }
        };
        match frame.kind {
            // Only a terminal can show the guest's screen.
            kind::DATA if raw => {
                let mut data = mem::take(&mut pending);
                data.extend_from_slice(&frame.payload);
                while let Some(at) = data.windows(screen_handoff::REQUEST.len()).position(|window| window == screen_handoff::REQUEST) {
                    let _ = stdout.write_all(&data[..at]);
                    let _ = stdout.flush();
                    show_guest_screen(target, &writer, &viewer, &mut link);
                    data.drain(..at + screen_handoff::REQUEST.len());
                }
                pending = data.split_off(data.len() - partial_request(&data));
                let _ = stdout.write_all(&data);
                let _ = stdout.flush();
            }
            kind::DATA => {
                let _ = stdout.write_all(&frame.payload);
                let _ = stdout.flush();
            }
            kind::STDERR => {
                let _ = stderr.write_all(&frame.payload);
            }
            kind::EXIT => {
                restore();
                return i32::from_le_bytes(frame.payload.try_into().expect("malformed exit frame"));
            }
            // Text copied in the guest goes to the host clipboard of interactive sessions.
            kind::CLIPBOARD_TEXT => {
                if raw {
                    clipboard::copy_text(&frame.payload);
                }
            }
            other => {
                restore();
                fail(format!("unexpected frame kind {other} from the VM"))
            }
        }
    }
}

/// Ctrl+V as a control byte, a CSI u key and an xterm modifyOtherKeys key.
pub(crate) const PASTE_KEYS: [&[u8]; 3] = [b"\x16", b"\x1b[118;5u", b"\x1b[27;5;118~"];

/// With `paste`, Ctrl+V first puts the host clipboard into the guest clipboard,
/// so programs like Claude Code can paste images. The terminal pastes text itself.
/// Keys go to the guest's screen instead while the session shows it.
fn pump_stdin(writer: &Mutex<Wire>, paste: bool, viewer: &Mutex<Option<Viewer>>) {
    let mut stdin = io::stdin();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let frame = match stdin.read(&mut buffer) {
            Ok(0) | Err(_) => Frame::new(0, kind::EOF, Vec::new()),
            Ok(n) => Frame::new(0, kind::DATA, buffer[..n].to_vec()),
        };
        if frame.kind == kind::DATA
            && let Some(viewer) = viewer.lock().unwrap().as_ref()
        {
            // The screen reads until the session takes its keys away.
            let _ = viewer.keys.send(frame.payload);
            continue;
        }
        let eof = frame.kind == kind::EOF;
        let mut writer = writer.lock().unwrap();
        if paste
            && PASTE_KEYS.iter().any(|key| frame.payload.windows(key.len()).any(|window| window == *key))
            && protocol::write_frame(&mut *writer, &paste_frame()).is_err()
        {
            return;
        }
        if protocol::write_frame(&mut *writer, &frame).is_err() || eof {
            return;
        }
    }
}

/// The host clipboard for the guest clipboard; empty, which clears it, when it is too large.
pub(crate) fn paste_frame() -> Frame {
    let mut frame = clipboard::read().into_frame(0);
    if frame.payload.len() > protocol::MAX_PAYLOAD {
        eprint!("vm: the clipboard is too large for the VM ({} bytes)\r\n", frame.payload.len());
        frame.payload.clear();
    }
    frame
}

/// The host clipboard as a paste, for a client with a clipboard link.
pub(crate) fn paste_content() -> clipboard::Content {
    clipboard::Content::from_frame(paste_frame()).expect("the host clipboard is a paste")
}

/// Puts the text copied in the guest on the host clipboard, and returns a paste
/// that puts its content into the guest clipboard and returns once it is there.
pub(crate) fn clipboard_link(
    target: &Target,
) -> Result<impl FnMut(clipboard::Content) -> io::Result<()> + Send + 'static, String> {
    let control = node::request(target, &Request::Clipboard)?;
    let mut reader = control.reader;
    let mut writer = control.writer;
    let (answers, answered) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(Some(frame)) = protocol::read_frame(&mut reader) {
            match frame.kind {
                kind::CLIPBOARD_TEXT => clipboard::copy_text(&frame.payload),
                kind::CLIPBOARD_PASTED => answers.send(frame.payload).expect("the paste stopped waiting"),
                other => panic!("unexpected frame kind {other} on the clipboard connection"),
            }
        }
    });
    Ok(move |content: clipboard::Content| {
        protocol::write_frame(&mut writer, &content.into_frame(0))?;
        let error = answered
            .recv()
            .map_err(|_| io::Error::other("the clipboard connection to the VM closed"))?;
        if !error.is_empty() {
            eprint!("vm: {}\r\n", String::from_utf8_lossy(&error));
        }
        Ok(())
    })
}

/// Sends the terminal size to the guest pty whenever the window changes, and
/// to the guest's screen while the session shows it.
fn forward_resizes(writer: Arc<Mutex<Wire>>, viewer: Arc<Mutex<Option<Viewer>>>) {
    screen::on_window_change(move || {
        if let Some(viewer) = viewer.lock().unwrap().as_ref() {
            let _ = viewer.resized.send(());
        }
        let Ok(window) = terminal::window_size() else {
            return;
        };
        let resize = [window.columns.to_le_bytes(), window.rows.to_le_bytes()].concat();
        let pixels = [
            window.columns.to_le_bytes(),
            window.rows.to_le_bytes(),
            window.width.to_le_bytes(),
            window.height.to_le_bytes(),
        ]
        .concat();
        let mut writer = writer.lock().unwrap();
        if protocol::write_frame(&mut *writer, &Frame::new(0, kind::RESIZE, resize)).is_ok() {
            let _ = protocol::write_frame(&mut *writer, &Frame::new(0, kind::RESIZE_PIXELS, pixels));
        }
    });
}

fn send_input(target: &Target, events: Vec<InputEvent>) {
    node::request(target, &Request::Input { events }).unwrap_or_else(|error| fail(error));
}

fn screenshot(args: &[String]) {
    let name = name_arg("screenshot", args);
    let target = resolve(name);
    let path = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("{}.png", target.qualified_name().replace('/', "-"))));
    let mut control = node::request(&target, &Request::Screenshot).unwrap_or_else(|error| fail(error));
    let mut png = vec![0; control.reply.png_len.expect("screenshot reply without length")];
    control.reader.read_exact(&mut png).unwrap_or_else(|error| fail(error));

    if path.as_os_str() == "-" {
        io::stdout().write_all(&png).unwrap_or_else(|error| fail(error));
    } else {
        fs::write(&path, png).unwrap_or_else(|error| fail(format!("failed to write {}: {error}", path.display())));
        println!("{}", path.display());
    }
}

fn screen_command(args: &[String]) {
    if !io::stdout().is_terminal() {
        fail("vm screen draws into a terminal; use `vm screenshot` to save images");
    }
    // Without NAME it comes from stdin, as in `vm run | vm screen`.
    let (name, options) = match args.split_first() {
        Some((name, options)) if !name.starts_with("--") => (name.clone(), options),
        _ if io::stdin().is_terminal() => usage_error("screen"),
        _ => (name_from_stdin(), args),
    };
    let fps = match options {
        [] => SCREEN_FPS,
        [flag, value] if flag == "--fps" => parse(Some(value), "--fps"),
        _ => usage_error("screen"),
    };

    let target = resolve(&name);
    // The terminal, even when stdin is a pipe that carried the VM name.
    let keys = File::open("/dev/tty").unwrap_or_else(|error| fail(format!("failed to open /dev/tty: {error}")));
    let (changed, window_changes) = mpsc::channel();
    screen::on_window_change(move || {
        let _ = changed.send(());
    });
    let mut paste = clipboard_link(&target).unwrap_or_else(|error| fail(error));
    let paste = move || paste(paste_content());
    match view_screen(&target, fps, keys, window_changes, paste) {
        Ok(()) => std::process::exit(0),
        Err(error) => fail(format!("VM {}: {error}", target.qualified_name())),
    }
}

/// Shows `target`'s screen in this terminal until Ctrl+], as [`screen::run`].
fn view_screen(
    target: &Target,
    fps: u32,
    keys: impl Read + Send + 'static,
    window_changes: mpsc::Receiver<()>,
    paste: impl FnMut() -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    let stream = Request::Stream {
        fps,
        codec: Codec::Rgb,
        audio: false,
    };
    let frames = node::request(target, &stream).map_err(io::Error::other)?;
    let input = node::request(target, &Request::InputStream).map_err(io::Error::other)?;
    let resize = |width, height| {
        node::request(target, &Request::Resize { width, height })
            .map(drop)
            .map_err(io::Error::other)
    };
    let result = screen::run(frames.reader, input.writer, paste, resize, keys, window_changes);
    // Ends the stream, whose reader would otherwise wait for the next frame.
    let _ = frames.writer.shutdown(std::net::Shutdown::Both);
    result
}

fn stream(args: &[String]) {
    let name = name_arg("stream", args);
    let mut fps = 30;
    let mut options = args[1..].iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--fps" => fps = parse(options.next(), "--fps"),
            _ => usage_error("stream"),
        }
    }

    let target = resolve(name);
    let control = node::request(
        &target,
        &Request::Stream {
            fps,
            codec: Codec::H264,
            audio: true,
        },
    )
    .unwrap_or_else(|error| fail(error));
    let mut media = control.reader;
    // Unbuffered, since a frame held back until the next one is a frame late.
    let mut stdout = unsafe { File::from_raw_fd(io::stdout().as_raw_fd()) };
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = match media.read(&mut buffer) {
            Ok(0) => std::process::exit(0),
            Ok(read) => read,
            Err(error) => fail(format!("VM {}: {error}", target.qualified_name())),
        };
        match stdout.write_all(&buffer[..read]) {
            Ok(()) => {}
            // The reader went away, which is how a stream is meant to end.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => std::process::exit(0),
            Err(error) => fail(error),
        }
    }
}

fn input(args: &[String]) {
    let [name] = args else { usage_error("input") };
    let target = resolve(name);
    let mut control = node::request(&target, &Request::InputStream).unwrap_or_else(|error| fail(error));
    for line in io::stdin().lock().lines() {
        let line = line.unwrap_or_else(|error| fail(error));
        if line.trim().is_empty() {
            continue;
        }
        let event: InputEvent =
            serde_json::from_str(&line).unwrap_or_else(|error| fail(format!("not an input event: {line}: {error}")));
        protocol::write_json(&mut control.writer, &event)
            .unwrap_or_else(|error| fail(format!("VM {}: {error}", target.qualified_name())));
    }
}

/// The first line of stdin, which `vm run` writes once the VM is ready.
fn name_from_stdin() -> String {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).unwrap_or_else(|error| fail(error));
    let name = line.trim();
    if name.is_empty() {
        fail("no VM name on stdin");
    }
    name.to_owned()
}

fn move_pointer(args: &[String]) {
    let [name, x, y] = args else { usage_error("move") };
    send_input(
        &resolve(name),
        vec![InputEvent::Move {
            x: parse(Some(x), "x"),
            y: parse(Some(y), "y"),
        }],
    );
}

fn click(args: &[String]) {
    let name = name_arg("click", args);
    let mut button = BTN_LEFT;
    let mut clicks = 1;
    let mut position = Vec::new();
    for arg in &args[1..] {
        match arg.as_str() {
            "--right" => button = BTN_RIGHT,
            "--middle" => button = BTN_MIDDLE,
            "--double" => clicks = 2,
            _ => position.push(parse::<u32>(Some(arg), "coordinate")),
        }
    }

    let mut events = match position.as_slice() {
        [] => Vec::new(),
        [x, y] => vec![InputEvent::Move { x: *x, y: *y }],
        _ => usage_error("click"),
    };
    for _ in 0..clicks {
        events.push(InputEvent::Button { button, down: true });
        events.push(InputEvent::Button { button, down: false });
    }
    send_input(&resolve(name), events);
}

fn type_text(args: &[String]) {
    let [name, text] = args else { usage_error("type") };
    let mut events = Vec::new();
    for c in text.chars() {
        let (code, shift) = keymap::char_key(c).unwrap_or_else(|| fail(format!("cannot type {c:?}")));
        if shift {
            events.push(InputEvent::Key {
                code: KEY_LEFTSHIFT,
                down: true,
            });
        }
        events.push(InputEvent::Key { code, down: true });
        events.push(InputEvent::Key { code, down: false });
        if shift {
            events.push(InputEvent::Key {
                code: KEY_LEFTSHIFT,
                down: false,
            });
        }
    }
    send_input(&resolve(name), events);
}

fn key(args: &[String]) {
    let name = name_arg("key", args);
    if args.len() < 2 {
        usage_error("key");
    }

    let mut events = Vec::new();
    for combo in &args[1..] {
        let codes: Vec<u16> = combo
            .split('+')
            .map(|key| keymap::named_key(key).unwrap_or_else(|| fail(format!("unknown key {key:?}"))))
            .collect();
        events.extend(codes.iter().map(|&code| InputEvent::Key { code, down: true }));
        events.extend(codes.iter().rev().map(|&code| InputEvent::Key { code, down: false }));
    }
    send_input(&resolve(name), events);
}

fn scroll(args: &[String]) {
    let name = name_arg("scroll", args);
    let value = parse(args.get(1), "scroll amount");
    let horizontal = args[2..].iter().any(|arg| arg == "--horizontal");
    send_input(&resolve(name), vec![InputEvent::Scroll { value, horizontal }]);
}

fn mcp_command(args: &[String]) {
    if !args.is_empty() {
        usage_error("mcp");
    }
    crate::mcp::serve();
}

fn ui_command(args: &[String]) {
    if !args.is_empty() {
        usage_error("ui");
    }
    crate::ui::run();
}
