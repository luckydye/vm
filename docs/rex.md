# Rex sessions for VMs

`vm rex` keeps one session per running VM in your local Rex server. A Rex
client connects to one host, your Mac, and every running VM is there as a
session named after it. Open one and you have a shell in that VM.

```sh
vm rex
```

Leave it running. It polls `vm ls --json` every few seconds:

- A VM that starts gets a session; `vm stop` removes it.
- A session's block runs `vm run NAME --no-create --` in a small loop, which
  attaches through the guest agent, never over SSH and never by creating or
  starting a VM. A stale listing therefore cannot boot a new one, and the
  loop cannot undo `vm stop`. Exiting the shell starts a new one, so the
  session stays; a VM that stops fails the attach and ends the loop, and the
  next sync removes the session.
- The sessions it made are remembered in `~/.vm/rex.json`. Closing a session
  or its last tab makes it create a new one within a few seconds, so it comes
  back. `vm rex reopen NAME` replaces one now, which also switches an old
  session to the current shell loop; without a NAME it replaces every running
  VM's session. On Rex 1.0.1 and later, Settings → Interface → Closing tabs
  can keep the session open with no tabs instead.
- A session keeps the VM attached, so the VM does not idle-suspend while its
  session exists.

Rex sessions run on the server, not in the client. That means the session and
its full history survive closing Rex or disconnecting a phone.

## Attaching

```sh
rex ls                 # a session for every running VM
rex send -s my-vm ...  # or open it in Rex for Mac, iOS or Windows
```

Remote VMs from `~/.vm/nodes` are included as `NODE/NAME`, since `vm ls` and
`vm run` reach them through the node. Nothing needs to be installed in the
guest, and the session does not use SSH.

## Panes and the desktop

The block `vm rex` creates is a shell in the VM, but new panes and tabs from
`pane.split` and `client.tab.new` are host shells. To keep them in the VM,
bind those keys to a Lua action that reads `~/.vm/rex.json` and creates the
block with `vm run NAME --no-create --`, as `vm rex` does. Non-VM sessions
can use the same action with a plain `com.superlogical.terminal.shell`.

`vm screen` inside the VM streams the desktop into the terminal and forwards
keys and the mouse, so it is interactive from the session itself. Keys go
through `wtype`, buttons and the wheel through `wlrctl`, and the pointer
through Hyprland. Ctrl+] detaches.

The viewer forwards typing, pointer moves, clicks and the wheel. It does not
drive Hyprland's global SUPER shortcuts or mouse dragging.

## Running it for good

Start it from `init.lua`, and the server keeps it running: no extra terminal.

```lua
rex.exec.start({ "sh", "-c", [[
  sleep 1
  i=0
  until "$1" rex; do
    i=$((i + 1))
    [ "$i" -ge 30 ] && exit 1
    sleep 1
  done
]], "sh", os.getenv("HOME") .. "/.local/bin/vm" }, { detach = true })
```

`rex.exec.start` with `detach` is allowed while the configuration loads. The
loop waits for the server to accept connections, and restarts `vm rex` if it
exits while the server is still coming up. A lock makes every later copy
exit at once, so reloading the configuration does not leave two.

`vm rex` finds the Rex CLI itself: `REX`, `REX_BIN_DIR`, `rex` on `PATH`, the
macOS app bundle, then `/usr/bin/rex`. That matters because the server's own
`PATH` does not include your shell's tools.

To restart it after replacing the binary, kill the `vm rex` process. The
`init.lua` loop starts a new one. To stop it for good, remove the block from
`init.lua` and reload, then kill the running `vm rex`.

## Notes

- Panes opened from the app's own split or new-tab buttons still start on
  the host, because they bypass `init.lua`. Run `vm run NAME --no-create --`
  in one to put it in the same VM.
- This is a view over one Rex server. It does not run a Rex server inside each
  VM, so the guest needs no `rex` and the client needs no SSH access to the
  VMs.
- `vm rex` is separate from the `vm-NAME` SSH hosts in `~/.ssh/config`; those
  remain for plain `ssh`, `scp` and editors. If `init.lua` turns them into
  Rex hosts, remove that block; `vm rex` replaces those hosts with sessions
  on this one.
