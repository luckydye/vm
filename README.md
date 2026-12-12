<p align="center">
  <img src="assets/icon.png" width="96" alt="vm">
</p>

<h1 align="center">vm</h1>

<p align="center">
  <strong>Disposable Linux VMs for coding agents.</strong><br>
  A clean Linux machine in a second.
</p>

<p align="center">
  <a href="https://github.com/luckydye/vm/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/luckydye/vm?style=flat-square&amp;label=release&amp;labelColor=2d333b&amp;color=444c56"></a>
  <a href="docs/getting-started.md#macos"><img alt="macOS 26+" src="https://img.shields.io/badge/macOS-26%2B-e6edf3?style=flat-square&amp;labelColor=2d333b"></a>
  <a href="docs/getting-started.md#linux"><img alt="Linux KVM" src="https://img.shields.io/badge/Linux-KVM-e6edf3?style=flat-square&amp;labelColor=2d333b"></a>
  <a href="docs/screen.md"><img alt="Wayland" src="https://img.shields.io/badge/Wayland-ui-d29922?style=flat-square&amp;labelColor=2d333b"></a>
  <img alt="100% local" src="https://img.shields.io/badge/100%25%20local-no%20cloud-2d333b?style=flat-square">
</p>

<p align="center">
  <img src="assets/ui.png" width="960" alt="vm ui with a VM screen, a terminal, open ports and hardware details">
</p>

`vm` starts a Debian desktop VM and deletes it when it stops. You drive it from the CLI: shells, commands, SSH, file sharing, screen and input. There is no network setup, no image management, and no cloud.

```sh
vm=$(vm run --seed .:work --wait-network)     # a copy of this repo at ~/work
vm run $vm -- sh -c 'cd work && exec claude'  # Claude Code inside
vm pull $vm                                   # its commits come back as $vm/BRANCH
vm stop $vm                                   # the VM and its disk are deleted
```

## Features

- **Starts in about a second.** `vm run` clones the base image with copy-on-write. The first run unpacks it; later runs take milliseconds.
- **Deleted when you stop.** `vm stop` deletes the VM and its disk. `--persist` keeps a named VM across restarts.
- **Choose how files enter.** `--seed` copies a directory into the VM one way. `--mount` shares a host directory live. Seeds suit agents, mounts suit working in the VM yourself.
- **The tools are preinstalled.** Debian, mise, Claude Code, OpenCode, passwordless `sudo` and podman are in the base image. Agent tokens come from your shell, never as arguments.
- **Commits come back as branches.** `vm pull $vm` fetches the VM's branches into your repo as `$vm/BRANCH`. You review and push from the host with your own git credentials.
- **A desktop when you need one.** `vm ui` opens a window with the screen, mouse, keyboard, sound and clipboard. `vm screenshot`, `vm click` and `vm type` drive it from scripts.
- **Every VM is a Rex session.** `vm rex` keeps one session per running VM in your Rex server, so one client reaches every VM from one host.

## Install

Every [release](https://github.com/luckydye/vm/releases/latest) ships `vm.pkg` for macOS and a tarball for Linux.

**macOS 26+ on Apple Silicon**

```sh
curl -LO https://github.com/luckydye/vm/releases/latest/download/vm.pkg
sudo installer -pkg vm.pkg -target /
```

The package is unsigned. Install it from a terminal.

**Linux with KVM on arm64 or x86-64**

```sh
curl -LO https://github.com/luckydye/vm/releases/latest/download/vm-linux-$(uname -m).tar.gz
sudo tar -xzf vm-linux-$(uname -m).tar.gz -C /usr/local --strip-components=1
sudo apt install libvirglrenderer1 virgl-server libx264-164 libopus0 libpulse0 libsqlite3-0 passt \
  libavcodec61 libfontconfig1 libwayland-client0 libxkbcommon-x11-0 libvulkan1   # libavcodec60 on Ubuntu 24.04
sudo usermod -aG kvm $USER
```

VMs are reflink clones, so `~/.vm` must be on APFS, Btrfs or XFS.

`vm help` lists every command. `vm COMMAND --help` shows one with its options and examples.

## Set up Claude Code

Claude Code is preinstalled in every VM, but a fresh VM has no login. Create a long-lived token once on the host and export it from your shell profile:

```sh
claude setup-token                                          # log in, prints a token valid for a year
echo 'export CLAUDE_CODE_OAUTH_TOKEN=...' >> ~/.zshrc       # or ~/.bashrc
```

Every `vm run` and `vm ssh` copies `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY` into the VM when they are set, so `claude` starts logged in without permission prompts. Copy other variables from your shell with `--env NAME`. Values are never passed as arguments, so `ps` and shell history do not show them:

```sh
vm run --env GITHUB_TOKEN
```

## Files

### Mounts

Mounts share host directories over virtio-fs, optionally read-only. Files appear owned by the guest user, changes happen as your host user, and the guest cannot follow symlinks out of a share. Relative guest paths are under `/home/varmint`:

```sh
vm run --mount ~/project:/work --mount ~/datasets:data:ro
```

### Seeds

Seeds copy host files or directories into the VM at start, one way: changes in the VM never reach the host. A directory is copied as it is. The contents of the `~/.vm/seeds` directory go into the guest home of every VM, with symlinks followed and file modes kept; pass `--seed HOST:GUEST` for one run. Commands in the guest's `~/bin` are on `PATH`, so a script in `~/.vm/seeds/bin` runs by name:

```sh
mkdir -p ~/.vm/seeds/.claude ~/.vm/seeds/.ssh ~/.vm/seeds/bin
ln -s ~/.claude/skills ~/.vm/seeds/.claude/skills
ln -s ~/.gitconfig ~/.vm/seeds/.gitconfig
ssh-keygen -t ed25519 -N "" -f ~/.vm/seeds/.ssh/id_ed25519   # a key just for the VMs
cp ~/bin/lg ~/.vm/seeds/bin/                                 # a host command, available in every VM
```

### Dropping files

Files dragged from the host onto a terminal or the screen in `vm ui` are uploaded to `/tmp/files` in the guest. A terminal gets their paths inserted at the prompt, shell-quoted; the screen puts them on the guest clipboard and pastes them into the focused program. Directories are not copied this way; mount them instead.

### Error reports

The **Send Error** button on an error notice in `vm ui` appends the report to `errors.log` in the vm home, one JSON line each:

```json
{"error": "VM herdr failed to boot: ...\n[ 0.000000] Booting Linux ...", "machine": "herdr", "version": "0.1.0", "os": "macos", "arch": "aarch64", "reported_at": 1765180800.0}
```

The same report is also posted to `http://metrics.lkydy.dev/report` in the query string of a `POST`, as `error`, `machine`, `version`, `os`, `arch` and `reported_at`, with spaces as `+` and everything else percent-encoded, so the endpoint's access log already holds it. A build made with `VM_ERROR_REPORT_TOKEN` sends that as a bearer token. The **Send reports** switch under Settings turns the POST off; `errors.log` is written either way, so the whole report survives a failed send or a missing endpoint:

```nginx
server {
    location = /report { return 204; }
}
```

```sh
grep -a 'failed+to+boot' /var/log/nginx/access.log
grep -a '"machine":"herdr"' ~/.vm/errors.log
```

nginx caps a request line at 8 KB (`large_client_header_buffers`); a report too long for that fails to send, while its line in `errors.log` is complete. To count reports for Prometheus, a collector in front of the log can expose a `vm_ui_error_reports_total` counter, with low-cardinality labels only.

### Private container registries

Private container registries listed in `~/.vm/registries`, one host per line, can be pulled from in every VM without logging in there. Podman in the VM, which is also its `docker`, pulls them through a mirror on its loopback, which gets a short-lived token for each repository from the host, made with the credentials `docker login` or `podman login` saved on the host. The VM can pull but never push, and the credentials stay on the host:

```sh
docker login registry.example.com   # or podman login
echo registry.example.com >> ~/.vm/registries
vm run "$vm" -- podman pull registry.example.com/team/app
```

### Package caches

Package caches listed in `~/.vm/caches`, one `MANAGER URL` per line, serve every VM, so a package downloads once per host instead of once per VM. The guest agent listens for each on the VM's loopback and points the package manager there, and the host relays the connections to the URL. The cache only has to be reachable from the host, for example on its own loopback, and VMs need no setup:

```sh
sudo apt install apt-cacher-ng        # listens on 127.0.0.1:3142
cat >> ~/.vm/caches <<'EOF'
apt http://127.0.0.1:3142
npm http://127.0.0.1:4873/
pip http://127.0.0.1:3141/root/pypi/+simple/
EOF
vm run "$vm" -- sudo apt-get install -y blender
```

`apt` is used as apt's http proxy (127.0.0.1:5102 in the VM), `npm` as the registry of npm and bun (`NPM_CONFIG_REGISTRY`, 5103), and `pip` as the index of pip and uv (`PIP_INDEX_URL`, `UV_DEFAULT_INDEX`, 5104); `vm run --env` overrides the variables. URLs are plain http, since the VM speaks to the cache through the relay. Package signatures and lockfile hashes still apply. The image fetches Debian over http so that apt's downloads are cacheable.

## Platform support

| Platform | Status | Notes |
| --- | --- | --- |
| macOS 26+ on Apple Silicon | Supported | `vm.pkg`, Hypervisor.framework |
| Linux on arm64 or x86-64 | Supported | KVM through `/dev/kvm` |
| Linux Wayland | Supported | `vm ui` runs on Wayland |
| Linux X11 | Not supported for `vm ui` | The CLI works; `vm ui` needs Wayland |
| Windows | Not supported | No Windows build |
| Intel Macs | Not supported | Apple Silicon only |

## Shortcuts

| Keys | Where | Action |
| --- | --- | --- |
| `⌘B` / `Ctrl+B` | `vm ui` | Hide or show the sidebar |
| `Ctrl+V` | `vm ui`, `vm screen`, shells | Paste the host clipboard into the guest |
| `Ctrl+]` | `vm screen` | Detach |

## Docs

* [Getting started](docs/getting-started.md): install, first VM, seeds, mounts, getting work back.
* [VMs](docs/vms.md), [shells](docs/shells.md)
* [Shared store](docs/store.md), [your own commands](docs/commands.md), [agents over MCP](docs/mcp.md)
* [Rex sessions](docs/rex.md): every running VM as a session in Rex
* [Screen and input](docs/screen.md)
* [Nodes](docs/nodes.md) and [remote provisioning](docs/serve.md)
* [Telemetry](docs/telemetry.md)
* [Building from source](docs/building.md)
* [Credits](docs/credits.md)

## License

GPL-3.0-only. See [LICENSE](LICENSE).
