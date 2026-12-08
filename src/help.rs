//! Text of `vm help`, kept apart from the commands it documents.

use crate::config::Hardware;

pub struct Command {
    pub name: &'static str,
    group: &'static str,
    usage: &'static str,
    summary: &'static str,
    description: String,
    options: Vec<(&'static str, String)>,
    examples: &'static [(&'static str, &'static str)],
}

const GROUPS: &[&str] = &["VMs", "Access", "Screen and input", "Remote"];

const OVERVIEW_EXAMPLES: &[(&str, &str)] = &[
    ("vm=$(vm run --mount .:work)", "start a VM with the current directory at ~/work"),
    ("vm run $vm -- ls work", "run a command in it"),
    ("vm screenshot $vm screen.png", "look at its screen"),
    ("vm stop $vm", "stop and delete it"),
];

pub fn commands(defaults: &Hardware) -> Vec<Command> {
    vec![
        Command {
            name: "run",
            group: "VMs",
            usage: "vm run [NAME] [OPTIONS] [-- COMMAND...]",
            summary: "Start a VM, creating it if needed, and optionally run a command",
            description: "\
Creates a VM from the base image and boots it in the background, starts a
stopped persistent VM, or attaches to one that already runs. Once the guest is
ready, about a second later, the VM name is printed on stdout, so
`vm=$(vm run)` works in scripts. NAME defaults to a random
adjective-animal pair like swift-otter.

With COMMAND, vm runs it in the VM and exits with its exit code. Like
ssh, a command from a terminal gets a terminal in the VM too, so shells,
editors and other interactive programs work and follow your window size; in
scripts and pipes it gets none, and stdin, stdout and stderr are passed
through separately. `vm run NAME --` opens a login shell. A VM that this
run created and that is ephemeral is stopped afterwards and deleted;
persistent VMs and VMs that were already running stay up.

Without --persist the VM is ephemeral and deleted when it stops. Running
`vm run NAME` for a stopped persistent VM starts it again with its disk
intact; hardware options only apply when a VM is created. With --no-create,
vm attaches only to a VM that is already running, for scripts that must not
create or start one.

A persistent VM starts with the buckets it was last given with --store, and
the directories it was last given with --mount, unless new ones are named.
Seeds, stores and environment apply when a VM starts, so they cannot be
changed on one that is already running; --mount on a running VM is accepted
only with the mounts it runs with.

NAME may be NODE/NAME to use a node from ~/.vm/nodes. --node NAME picks a
node explicitly and --any picks the least loaded node with room. A remote
VM keeps its name qualified, such as mini/swift-otter, which every command
accepts. Mounts and seeds name files on this machine and are not
available remotely; use --node with --base or --store, which are
node-local.

CLAUDE_CODE_OAUTH_TOKEN and ANTHROPIC_API_KEY, and variables named with
--env, are copied from your environment into the VM's shells, commands and
ssh sessions. Values are never passed as arguments, so `ps` and shell history
do not show them. Programs in the VM can read them.

Seeds copy host files or directories into the VM at every start, for
example an agent's skills, settings or ssh key. The contents of the
~/.vm/seeds directory go into the guest home of every VM; symlinks in it
are followed. Changes in the VM never reach the host. Commands in the guest's
~/bin are on PATH, so a script in ~/.vm/seeds/bin runs by name.

Text copied in the guest goes to the host clipboard while an interactive
session, `vm screen` or `vm ui` is open. Ctrl+V in any of them first puts the
host clipboard into the guest clipboard, its image if it has one and its text
otherwise, so programs like Claude Code can paste screenshots.

A VM suspends when no client has been attached to it for the idle timeout:
no command, shell, ssh session, tunnel, screen or stream. Its vCPUs stop, so
it takes no CPU but keeps its memory, and the next command resumes it at
once; the guest clock jumps ahead by the time it slept. Work in the guest
that no client is attached to pauses with it. `vm ls` shows suspended VMs."
                .into(),
            options: vec![
                ("--persist", "Keep the VM and its disk after it stops".into()),
                (
                    "--idle-suspend MIN",
                    format!(
                        "Suspend after MIN minutes without clients, 0 for never\n\
                         (default {})",
                        crate::suspend::DEFAULT_IDLE_MINUTES
                    ),
                ),
                ("--node NAME", "Run on a node from ~/.vm/nodes".into()),
                ("--any", "Pick the least loaded node with room".into()),
                (
                    "--wait-network",
                    "Return only once the guest has network and DNS (about a second more)".into(),
                ),
                (
                    "--no-create",
                    "Attach to a running VM; never create or start one".into(),
                ),
                (
                    "--mount HOST:GUEST[:ro]",
                    "Share a host directory at GUEST; relative GUEST paths are under\n\
                     /home/varmint and :ro makes the share read-only. Repeatable, up to 7"
                        .into(),
                ),
                (
                    "--store BUCKET[:ro]",
                    "Let the VM use BUCKET of the shared store, see `vm store`;\n\
                     :ro makes it read-only. Repeatable"
                        .into(),
                ),
                (
                    "--env NAME",
                    "Copy a variable from your environment into the VM. Repeatable"
                        .into(),
                ),
                (
                    "--seed HOST:GUEST",
                    "Copy a host file or directory to GUEST at start; ~/ in HOST is your\n\
                     home, relative GUEST paths are under /home/varmint. Repeatable"
                        .into(),
                ),
                (
                    "--base IMAGE",
                    "Create the VM from an image made with `vm save` instead of\n\
                     the stock Debian image"
                        .into(),
                ),
                ("--cpus N", format!("Virtual CPUs (default {})", defaults.cpus)),
                ("--memory MIB", format!("Memory in MiB (default {})", defaults.memory_mib)),
                ("--disk GIB", format!("Disk size in GiB (default {})", defaults.disk_gib)),
                (
                    "--size WxH",
                    format!("Screen size in pixels (default {}x{})", defaults.width, defaults.height),
                ),
            ],
            examples: &[
                ("vm=$(vm run)", "ephemeral VM"),
                ("vm run sandbox --persist", "persistent VM named sandbox"),
                ("vm run sandbox", "start sandbox again after it stopped"),
                ("vm run sandbox -- htop", "interactive program in sandbox"),
                ("vm run sandbox --", "interactive shell in sandbox"),
                ("vm run --mount .:work --wait-network", "current directory at ~/work, network ready"),
                ("vm run --size 1920x1080", "VM with a larger screen, see it with vm ui"),
                ("vm run sandbox --idle-suspend 0", "keep sandbox running when idle"),
                ("vm run --env GITHUB_TOKEN", "pass a variable from your shell"),
                ("vm run --mount .:work -- make -C work test", "one-off VM for a single command"),
                (
                    "echo hello | vm run $vm -- cat",
                    "stdin is forwarded",
                ),
                ("vm run --seed ~/.gitconfig:.gitconfig", "copy a config file into the VM"),
                ("vm run --node mini --wait-network", "start a VM on the node mini"),
                ("vm=$(vm run --any)", "start it on the least loaded node"),
            ],
        },
        Command {
            name: "ls",
            group: "VMs",
            usage: "vm ls [--node NAME | --local] [--json]",
            summary: "List VMs",
            description: "\
Lists all VMs with their state, whether they persist, and their hardware.
VMs on configured nodes are included and named NODE/NAME. In a pipe it
prints only the names, one per line, so `vm ls | vm stop` works across the
pool. --node lists one node and --local skips the configured nodes.
--json prints each VM's name, state, persistence, hardware and mounts, for
scripts such as `vm rex`."
                .into(),
            options: vec![
                ("--node NAME", "List only this node".into()),
                ("--local", "List only this machine".into()),
                ("--json", "Print VMs as JSON".into()),
            ],
            examples: &[
                ("vm ls", ""),
                ("vm ls --node mini", "VMs on one node"),
                ("vm ls | vm stop --delete", "delete all VMs in the pool"),
                ("vm ls --json | jq -r '.vms[].name'", "names for a script"),
            ],
        },
        Command {
            name: "stop",
            group: "VMs",
            usage: "vm stop NAME... [--delete]",
            summary: "Stop VMs; ephemeral VMs are deleted",
            description: "\
Stops running VMs; stopped ones are left alone. With --delete, deletes the
VMs and their disks, stopping them first if they run. Persistent VMs flush
their disk before stopping and can be started again with `vm run NAME`;
ephemeral VMs are deleted when they stop either way. The host log of a
deleted VM is kept in ~/.vm/logs (the newest 20). NAME may be NODE/NAME
for a VM on a configured node. Without NAME the names are read from stdin,
one per line."
                .into(),
            options: vec![("--delete", "Delete the VMs and their disks after stopping them".into())],
            examples: &[
                ("vm stop $vm", ""),
                ("vm stop sandbox --delete", "stop sandbox and delete its disk"),
                ("vm ls | vm stop", "stop all VMs"),
                ("vm ls | vm stop --delete", "delete all VMs"),
            ],
        },
        Command {
            name: "save",
            group: "VMs",
            usage: "vm save NAME IMAGE",
            summary: "Save a persistent VM as an image to create VMs from",
            description: "\
Stops the running persistent VM NAME and saves its disk, with everything
installed in it, as IMAGE in ~/.vm/images. `vm run --base IMAGE`
creates VMs from it like from the stock image.

The VM's machine id and SSH host keys are cleared first, so VMs from the
image do not share them; NAME gets new ones too when it starts again.
For NODE/NAME the image stays on that node; start VMs from it there with
`vm run --node NODE --base IMAGE`. Delete an image by removing its
directory."
                .into(),
            options: vec![],
            examples: &[
                ("vm run sandbox --persist", "make a VM to customize"),
                ("vm run sandbox -- sudo apt-get install -y ripgrep", "install what you need"),
                ("vm save sandbox tools", "save it as the image tools"),
                ("vm=$(vm run --base tools)", "start a VM from it"),
            ],
        },
        Command {
            name: "ssh",
            group: "Access",
            usage: "vm ssh NAME [SSH ARGS...]",
            summary: "Connect with ssh, tunneled through the guest agent",
            description: "\
Runs your ssh client as varmint@NAME through `vm proxy`, so it needs no
network setup. Your ~/.ssh/*.pub keys and a key in ~/.vm/ssh are
authorized in every VM; for a remote VM they are installed through the
guest agent first. Remaining arguments are passed to ssh.

While a local VM runs, it is also host vm-NAME in ~/.ssh/config, so plain
ssh, scp, rsync and editors or agent apps that list your ssh hosts, such as
OpenCode Desktop and VS Code Remote-SSH, reach it without `vm`. The hosts
sit between markers at the top of ~/.ssh/config; a VM leaves the file when
it stops."
                .into(),
            options: vec![],
            examples: &[
                ("vm ssh $vm", "interactive session"),
                ("ssh vm-$vm", "the same with plain ssh"),
                ("vm ssh $vm uptime", "run a command"),
                ("vm ssh $vm -L 8080:localhost:8080", "forward a port"),
            ],
        },
        Command {
            name: "rex",
            group: "Access",
            usage: "vm rex [reopen [NAME...]]",
            summary: "Show every running VM as a session in Rex",
            description: "\
Keeps one session per running VM in the local Rex server, named after the
VM, so every VM is reachable from one Rex host. A VM that starts gets a
session, and a VM that stops loses it. Exiting the shell starts a new one,
and closing a session or its last tab makes a new one within a few seconds,
so the session stays. `reopen` replaces a VM's session now, to restart it or
switch an old session to the current shell; without a NAME it replaces every
running VM's session. See docs/rex.md."
                .into(),
            options: vec![],
            examples: &[
                ("vm rex", ""),
                ("vm rex reopen hasty-quail", "replace one session now"),
                ("vm rex reopen", "replace every running VM's session"),
            ],
        },
        Command {
            name: "store",
            group: "Access",
            usage: "vm store ls|get|put|rm|log|gc [ARGS]",
            summary: "Read, write and audit the object store shared by VMs",
            description: "\
The store keeps buckets of versioned objects in ~/.vm/store. A VM may
use only the buckets it was started with (`vm run --store BUCKET[:ro]`),
through an S3-like HTTP API on http://127.0.0.1:5101 in the guest:

  GET    /                               buckets this VM may use
  GET    /BUCKET?prefix=P[&versions]     objects, or all their versions
  GET    /BUCKET/KEY[?versionId=N]       an object, or one of its versions
  HEAD   /BUCKET/KEY                     its headers
  PUT    /BUCKET/KEY                     a new version, with Content-Length
  DELETE /BUCKET/KEY                     a delete marker as the new version

Replies carry the version in x-amz-version-id; lists and errors are JSON.
Nothing is overwritten or removed until gc runs, and every request, allowed
or not, is logged with the VM that made it. From the host, these commands
may use every bucket and are logged as host:

  ls [BUCKET [PREFIX]] [--versions]   buckets, objects or versions as JSON
  get BUCKET KEY [--version N]        an object on stdout
  put BUCKET KEY                      stdin as a new version
  rm BUCKET KEY                       add a delete marker
  log [BUCKET]                        time, caller, method, status, key, version, error
  gc --keep N                         remove all but the newest N versions of each key"
                .into(),
            options: vec![],
            examples: &[
                ("vm run --store shared --store specs:ro", "a VM with two buckets"),
                ("curl -T notes.md localhost:5101/shared/notes.md", "in the VM: store a file"),
                ("curl localhost:5101/shared/notes.md", "in the VM: read it"),
                ("vm store get shared notes.md --version 3", "an earlier version on the host"),
                ("vm store log shared", "who did what"),
            ],
        },
        Command {
            name: "mcp",
            group: "Access",
            usage: "vm mcp",
            summary: "Let agents manage VMs over the Model Context Protocol",
            description: "\
Serves the Model Context Protocol on stdin and stdout, for agents such as
Claude Code or OpenCode to start VMs, run commands in them, look at their
screens and stop them. Register it as a stdio server with the command
`vm mcp`. It speaks the 2026-07-28 revision and, for clients that open with
initialize, 2025-11-25 and the revisions before it.

The tools are list, run, exec, stop, save, screenshot, click, move, type,
key and scroll. Each works like the command of the same name and reaches
nodes from ~/.vm/nodes; exec runs a bash command in an existing VM and returns
its exit code, stdout and stderr. run waits for the network unless told not
to, and relative mount paths are under the directory the agent started vm
mcp in. A cancelled call kills its command; a VM that `run` already created
keeps running."
                .into(),
            options: vec![],
            examples: &[
                ("claude mcp add vm -- vm mcp", "add it to Claude Code"),
            ],
        },
        Command {
            name: "proxy",
            group: "Access",
            usage: "vm proxy NAME PORT",
            summary: "Connect stdin and stdout to a TCP port in a VM",
            description: "\
Pipes stdin and stdout to PORT on the guest's localhost, for use as an ssh
ProxyCommand or to talk to a guest service. A service that is still starting
gets up to 30 seconds to accept the connection."
                .into(),
            options: vec![],
            examples: &[
                (
                    "scp -o ProxyCommand=\"vm proxy $vm 22\" file varmint@$vm:",
                    "copy a file with scp",
                ),
                (
                    "printf 'GET / HTTP/1.0\\r\\n\\r\\n' | vm proxy $vm 8080",
                    "talk to a guest web server",
                ),
            ],
        },
        Command {
            name: "screenshot",
            group: "Screen and input",
            usage: "vm screenshot NAME [FILE]",
            summary: "Save the screen as a PNG",
            description: "\
Writes the VM's screen to FILE, NAME.png by default, or to stdout when FILE
is -. Pixel positions in the image are the coordinates move and click take."
                .into(),
            options: vec![],
            examples: &[
                ("vm screenshot $vm", "writes $vm.png"),
                ("vm screenshot $vm - > screen.png", "PNG on stdout"),
            ],
        },
        Command {
            name: "screen",
            group: "Screen and input",
            usage: "vm screen [NAME] [--fps N]",
            summary: "Use the screen live in the terminal, with mouse and keyboard",
            description: "\
Shows the VM's screen in the terminal and updates it as the screen changes.
The VM's display takes the terminal's aspect ratio and follows it when the
window is resized, keeping at most the VM's configured pixel count. The mouse
and keyboard control the VM: every key, including Ctrl and the other
modifiers, goes to the VM. Press Ctrl+] to quit. Without NAME, the name is
read from stdin, so `vm run | vm screen` works.

Needs a terminal with the Kitty graphics and keyboard protocols and pixel
mouse reporting, such as Ghostty, Kitty or WezTerm."
                .into(),
            options: vec![("--fps N", "Most frames per second (default 30, at most 60)".into())],
            examples: &[
                ("vm screen $vm", ""),
                ("vm screen $vm --fps 60", "smoother, more CPU"),
                ("vm run | vm screen", "new VM straight onto the screen"),
            ],
        },
        Command {
            name: "ui",
            group: "Screen and input",
            usage: "vm ui",
            summary: "Open a window with all VMs and their screens",
            description: "\
Opens a window listing the VMs of this machine and of every node in
~/.vm/nodes. It starts, stops, creates and deletes them like the CLI does,
and shows the screen of the selected VM with mouse and keyboard. Each host
leads its machines with its CPUs, memory use and free storage. The sidebar
shows the selected VM's kind, CPU, memory, disk and display, plus a running
VM's addresses and listening ports; click a port to open it in the browser
or forward it to this computer's localhost, also for a VM on a node. Ctrl+B
(Cmd+B) hides the sidebar."
                .into(),
            options: vec![],
            examples: &[("vm ui", "")],
        },
        Command {
            name: "stream",
            group: "Screen and input",
            usage: "vm stream NAME [--fps N]",
            summary: "Write the screen as H.264 and the sound as Opus to stdout",
            description: "\
Streams the screen and the sound until the VM stops or the reader goes
away, for programs that show the screen elsewhere. Each message starts
with a u8 kind; numbers are little-endian:

  video  0, width u32, height u32, keyframe u8 (1 or 0), length u32,
         then an H.264 access unit in Annex B form
  audio  1, length u32, then an Opus packet of 20 ms, 48 kHz stereo

The first video message is a keyframe with its parameter sets. Video is sent
only when the screen changes, so a still screen sends nothing."
                .into(),
            options: vec![("--fps N", "Most frames per second (default 30, at most 60)".into())],
            examples: &[
                ("vm stream $vm > screen.bin", ""),
                ("vm stream $vm | my-viewer", ""),
            ],
        },
        Command {
            name: "input",
            group: "Screen and input",
            usage: "vm input NAME",
            summary: "Send mouse and keyboard events from stdin",
            description: "\
Reads one JSON event per line from stdin and sends each to the VM as it
arrives, until stdin closes. Positions are screenshot pixels; keys and
buttons are Linux evdev codes (BTN_LEFT 272, BTN_RIGHT 273, BTN_MIDDLE 274):

  {\"move\": {\"x\": 640, \"y\": 400}}
  {\"button\": {\"button\": 272, \"down\": true}}
  {\"key\": {\"code\": 30, \"down\": true}}
  {\"scroll\": {\"value\": -1, \"horizontal\": false}}
  {\"pan\": {\"x\": 0, \"y\": -120}}

Scroll turns a mouse wheel by notches. Pan scrolls like a trackpad, moving
the content by pixels, positive down and right.

A line that is not one of these stops it with an error."
                .into(),
            options: vec![],
            examples: &[(
                "echo '{\"move\": {\"x\": 640, \"y\": 400}}' | vm input $vm",
                "",
            )],
        },
        Command {
            name: "move",
            group: "Screen and input",
            usage: "vm move NAME X Y",
            summary: "Move the mouse pointer",
            description: "Moves the pointer to screenshot pixel X Y.".into(),
            options: vec![],
            examples: &[("vm move $vm 640 400", "")],
        },
        Command {
            name: "click",
            group: "Screen and input",
            usage: "vm click NAME [X Y] [--right | --middle] [--double]",
            summary: "Click a mouse button",
            description: "Clicks at screenshot pixel X Y, or where the pointer is without X Y.".into(),
            options: vec![
                ("--right", "Click the right button".into()),
                ("--middle", "Click the middle button".into()),
                ("--double", "Double-click".into()),
            ],
            examples: &[
                ("vm click $vm 568 775", "left click"),
                ("vm click $vm 300 200 --right", "open a context menu"),
                ("vm click $vm 60 80 --double", "select a word"),
            ],
        },
        Command {
            name: "type",
            group: "Screen and input",
            usage: "vm type NAME TEXT",
            summary: "Type text",
            description: "\
Types TEXT with a US keyboard layout. Printable ASCII, newlines and tabs are
supported; use `vm key` for other keys and shortcuts."
                .into(),
            options: vec![],
            examples: &[
                ("vm type $vm 'hello world'", ""),
                ("vm type $vm $'ls -la\\n'", "type a command and press enter"),
            ],
        },
        Command {
            name: "key",
            group: "Screen and input",
            usage: "vm key NAME COMBO...",
            summary: "Press keys and shortcuts",
            description: "\
Presses each COMBO in turn. A combo is one or more keys joined with +, held
down together. Keys are ctrl, shift, alt, super, enter, esc, tab, space,
backspace, delete, insert, home, end, pageup, pagedown, up, down, left,
right, f1 to f12, or a single character."
                .into(),
            options: vec![],
            examples: &[
                ("vm key $vm enter", ""),
                ("vm key $vm ctrl+alt+t", "shortcut"),
                ("vm key $vm ctrl+a ctrl+c", "several combos in a row"),
            ],
        },
        Command {
            name: "scroll",
            group: "Screen and input",
            usage: "vm scroll NAME AMOUNT [--horizontal]",
            summary: "Scroll the mouse wheel",
            description: "\
Scrolls AMOUNT wheel steps at the pointer. Positive scrolls up, negative
scrolls down."
                .into(),
            options: vec![("--horizontal", "Scroll sideways; positive scrolls right".into())],
            examples: &[
                ("vm scroll $vm -5", "scroll down"),
                ("vm scroll $vm 3 --horizontal", "scroll right"),
            ],
        },
        Command {
            name: "nodes",
            group: "Remote",
            usage: "vm nodes [--check]",
            summary: "List configured remote nodes",
            description: "\
Reads ~/.vm/nodes, one node per line:

  # name address token [ca]
  mini 192.168.1.20:7420 3f2a... ~/.vm/tls/mini-ca.pem

The token is the file ~/.vm/serve-token of that node. With a CA, the
connection uses TLS and verifies the node's certificate against it.
The file must be readable only by you (chmod 600). VMs on a node are named
NODE/NAME; `vm ls` includes them and every command accepts that name.
--check asks each node for its VMs."
                .into(),
            options: vec![("--check", "Connect to each node and report its VMs".into())],
            examples: &[
                ("vm nodes", "list configured nodes"),
                ("vm nodes --check", "check that every node answers"),
                ("vm run --node mini", "start a VM on mini"),
            ],
        },
        Command {
            name: "serve",
            group: "Remote",
            usage: "vm serve [ADDRESS] [--cert FILE --key FILE]",
            summary: "Provision VMs over the network",
            description: "\
Listens on ADDRESS (default 127.0.0.1:7420) for provisioning requests. Each
connection sends one JSON line and gets one JSON line back, then closes.
Every request carries the token from ~/.vm/serve-token, which is
created on first use:

  {\"token\": \"...\", \"op\": \"run\", \"persist\": false, \"cpus\": 4, \"memory_mib\": 4096,
   \"disk_gib\": 64, \"size\": [1920, 1080], \"wait_network\": true}
                                               -> {\"name\": \"swift-otter\", \"created\": true}
  {\"token\": \"...\", \"op\": \"ls\"}           -> {\"vms\": [{\"name\", \"running\", \"hardware\", \"memory_bytes\", \"cpu_ms\", \"suspended\",
                                                   \"mounts\": [{\"host\", \"guest\", \"readonly\"}]}],
                                                   \"host\": {\"memory_bytes\", \"used_bytes\", \"cpu_busy_ms\", \"cpu_total_ms\", \"cpus\",
                                                            \"storage_free_bytes\", \"storage_bytes\"}}
  {\"token\": \"...\", \"op\": \"stop\", \"name\": \"swift-otter\"} -> {}
  {\"token\": \"...\", \"op\": \"rm\", \"name\": \"swift-otter\"}   -> {}
  {\"token\": \"...\", \"op\": \"save\", \"name\": \"swift-otter\", \"image\": \"tools\"} -> {}
  {\"token\": \"...\", \"op\": \"network\", \"name\": \"swift-otter\"}
                                               -> {\"network\": {\"addresses\": [\"192.168.64.5\"],
                                                   \"ports\": [{\"port\": 22, \"loopback\": false, \"forwarded\": null}]}}
  {\"token\": \"...\", \"op\": \"forward\", \"name\": \"swift-otter\", \"port\": 3000}
                                               -> {\"local_port\": 3000}, a listener on the host's 127.0.0.1
                                                  (this port if free) that relays to the guest's port
  {\"token\": \"...\", \"op\": \"unforward\", \"name\": \"swift-otter\", \"port\": 3000} -> {}
  {\"token\": \"...\", \"op\": \"attach\", \"name\": \"swift-otter\",
   \"request\": {\"op\": \"stream\", \"fps\": 30, \"codec\": \"h264\", \"audio\": true}}
                                               -> {} and then the VM's stream

A failed request answers {\"error\": \"...\"}. All fields of run are
optional, plus name and base as in `vm run`, and env, an object of
guest variables. CLAUDE_CODE_OAUTH_TOKEN and ANTHROPIC_API_KEY come from
the server's environment when set, unless env names them. stores is a
list of buckets the VM may use, as in --store, like [\"shared\", \"specs:ro\"].
idle_suspend is --idle-suspend in minutes.
Mounts and seeds are not available remotely, since they name host files.

While it serves, the Mac does not sleep when idle, also with the screen
locked or off. Closing the lid still sleeps it.

attach hands the connection to the VM's control socket after its reply,
with request as the first line there: stream for the screen as H.264
(codec h264) or raw pixels (codec rgb), with \"audio\": true for the
sound as Opus in H.264 streams, inputstream for mouse and keyboard
events, or open for a shell.

stderr is an event log of CloudEvents 1.0 as JSON lines, with the types
dev.vm.serve.request (with only the names of env), .exec (args,
exit_code, duration_ms), .reply and .error (a client that left before
the reply, or a failed accept). The extension attributes peer and requestid name the client and
tie the events of one request together. Tokens are never logged.

With --cert and --key, a PEM certificate chain and its private key, every
connection is TLS. Without them the connection is not encrypted: keep ADDRESS on the loopback
or a private network and reach it through a relay or tunnel."
                .into(),
            options: vec![
                ("--cert FILE", "Serve TLS with this PEM certificate chain".into()),
                ("--key FILE", "The PEM private key of --cert".into()),
            ],
            examples: &[
                ("vm serve", "listen on 127.0.0.1:7420"),
                ("vm serve 0.0.0.0:7420", "listen on all interfaces"),
                (
                    "vm serve 0.0.0.0:7420 --cert mac.pem --key mac-key.pem",
                    "over TLS for the local network",
                ),
            ],
        },
    ]
}

fn render_examples(out: &mut String, examples: &[(&str, &str)]) {
    let width = examples.iter().map(|(command, _)| command.len()).max().unwrap_or(0);
    for (command, comment) in examples {
        match comment.is_empty() {
            true => out.push_str(&format!("  {command}\n")),
            false => out.push_str(&format!("  {command:<width$}  # {comment}\n")),
        }
    }
}

/// `user_commands` are names with their summaries.
pub fn overview(commands: &[Command], user_commands: &[(String, String)]) -> String {
    let mut out = format!("vm {} - quick, disposable Linux VMs on macOS and Linux\n", env!("VM_VERSION"));
    out.push_str(
        "
Every VM is a copy-on-write clone of a Debian desktop image and starts in
about a second. VMs are ephemeral unless created with --persist. State and
usage telemetry live in ~/.vm (set VM_HOME to move it).

Usage: vm COMMAND [ARGS]
",
    );
    let width = commands
        .iter()
        .map(|command| command.name.len())
        .chain(user_commands.iter().map(|(name, _)| name.len()))
        .max()
        .unwrap_or(0);
    for group in GROUPS {
        out.push_str(&format!("\n{group}:\n"));
        for command in commands.iter().filter(|command| command.group == *group) {
            out.push_str(&format!("  {:<width$}  {}\n", command.name, command.summary));
        }
    }
    if !user_commands.is_empty() {
        out.push_str("\nYour commands (~/.vm/commands):\n");
        for (name, summary) in user_commands {
            out.push_str(format!("  {name:<width$}  {summary}").trim_end());
            out.push('\n');
        }
    }
    out.push_str(
        "\nRun `vm help COMMAND` or `vm COMMAND --help` for options and examples.\n\
         Add your own commands as executables in ~/.vm/commands; `vm NAME`\n\
         runs ~/.vm/commands/NAME with the remaining arguments. A comment on\n\
         the line after the shebang is its summary here.\n\nExamples:\n",
    );
    render_examples(&mut out, OVERVIEW_EXAMPLES);
    out
}

pub fn command(command: &Command) -> String {
    let mut out = format!("{}\n\nUsage: {}\n\n{}\n", command.summary, command.usage, command.description);
    if !command.options.is_empty() {
        out.push_str("\nOptions:\n");
        let width = command.options.iter().map(|(flag, _)| flag.len()).max().unwrap_or(0);
        for (flag, text) in &command.options {
            let indent = " ".repeat(width + 4);
            let text = text.replace('\n', &format!("\n{indent}"));
            out.push_str(&format!("  {flag:<width$}  {text}\n"));
        }
    }
    out.push_str("\nExamples:\n");
    render_examples(&mut out, command.examples);
    out
}

/// Short message for wrong arguments to a command.
pub fn usage_error(command: &Command) -> String {
    format!(
        "usage: {}\nRun `vm {} --help` for options and examples.",
        command.usage, command.name
    )
}
