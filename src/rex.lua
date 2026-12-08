local vm = assert(rex.args.vm, "vm rex needs the vm path")

local home = os.getenv("VM_HOME")
if not home or home == "" then
  home = os.getenv("HOME") .. "/.vm"
end
local state_path = home .. "/rex.json"
local interval = 3

-- Only one of these runs at a time, even when init.lua starts one on reload.
-- The lock names the rex process that holds it, so a killed one is replaced.
rex.call("client.set_label", { label = "vm-rex" })
local lock = home .. "/rex.lock"
local locked, lock_err = rex.exec({ "sh", "-c", [[
  if mkdir "$1" 2>/dev/null; then echo $PPID > "$1/pid"; exit 0; fi
  pid=$(cat "$1/pid" 2>/dev/null)
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then exit 1; fi
  rm -rf "$1"
  mkdir "$1" 2>/dev/null && echo $PPID > "$1/pid"
]], "sh", lock })
if locked == nil then error("vm rex: " .. lock_err, 0) end
if not locked.ok then
  print("vm rex: already running")
  return
end

local function fresh()
  return { sessions = {} }
end

local function load()
  local file = io.open(state_path, "r")
  if file == nil then return fresh() end
  local text = file:read("*a")
  file:close()
  local ok, state = pcall(rex.json.decode, text)
  if not ok or type(state) ~= "table" then return fresh() end
  state.sessions = state.sessions or {}
  state.closed = nil
  return state
end

local saved
local function save(state)
  local text = rex.json.encode(state, { indent = true })
  if text == saved then return end
  local partial = state_path .. ".tmp"
  local file, err = io.open(partial, "w")
  if file == nil then error("vm rex: " .. err, 0) end
  file:write(text)
  file:close()
  local ok, rename_err = os.rename(partial, state_path)
  if not ok then error("vm rex: " .. rename_err, 0) end
  saved = text
end

local function sync()
  local listing, run_err = rex.exec({ vm, "ls", "--json" }, { timeout = 15 })
  if listing == nil then error("vm ls: " .. run_err, 0) end
  if not listing.ok then error("vm ls: " .. listing.stderr, 0) end

  local present, running = {}, {}
  for _, item in ipairs(rex.json.decode(listing.stdout).vms or {}) do
    present[item.name] = item.state
    if item.state == "running" then running[item.name] = true end
  end

  local answer, list_err = rex.call("session.list")
  if answer == nil then error("session.list: " .. list_err, 0) end
  local live, by_label = {}, {}
  for _, session in ipairs(answer.sessions or {}) do
    live[session.session_id] = true
    if session.label then by_label[session.label] = session.session_id end
  end

  local state = load()
  local changed = false

  -- init.lua uses this to open panes in the same VM and to find the viewer.
  if state.vm ~= vm then
    state.vm = vm
    changed = true
  end

  -- Destroying a session needs a connection attached to it.
  local function destroy(id)
    if not live[id] then return true end
    rex.call("session.attach", { session_id = id })
    local _, err = rex.call("session.destroy", { session_id = id })
    return err == nil
  end

  -- `vm rex reopen` leaves names here for the next sync. It replaces the
  -- named session, which also switches an old one to the current command.
  local requests = io.open(home .. "/rex.reopen", "r")
  if requests then
    local text = requests:read("*a")
    requests:close()
    os.remove(home .. "/rex.reopen")
    for name in text:gmatch("[^\n]+") do
      local names = {}
      if name == "*" then
        for running_name in pairs(running) do
          names[#names + 1] = running_name
        end
      else
        names[1] = name
      end
      for _, target in ipairs(names) do
        local id = state.sessions[target] or by_label[target]
        if id ~= nil and destroy(id) then
          state.sessions[target] = nil
          changed = true
        end
      end
    end
  end

  -- Forget deleted VMs.
  for name, id in pairs(state.sessions) do
    if present[name] == nil and destroy(id) then
      state.sessions[name] = nil
      changed = true
    end
  end

  -- A VM that stops loses its session and gets a new one when it runs again.
  for name, id in pairs(state.sessions) do
    if present[name] ~= "running" then
      if destroy(id) then
        state.sessions[name] = nil
        changed = true
      end
    elseif not live[id] then
      -- Closed from a client; the create loop makes a new one below.
      state.sessions[name] = nil
      changed = true
    end
  end

  -- Adopt sessions made before this command last stopped.
  for name in pairs(running) do
    if state.sessions[name] == nil and by_label[name] then
      state.sessions[name] = by_label[name]
      changed = true
    end
  end

  -- One session per running VM. --no-create attaches through the guest agent
  -- but never creates or starts a VM.
  for name in pairs(running) do
    if state.sessions[name] == nil then
      local created, create_err = rex.call("session.create", {
        label = name,
        initial_windows = { {
          window_label = name,
          layout = {
            block = {
              flavor = "com.superlogical.terminal.shell",
              label = name,
              -- Exiting the shell starts a new one, so the session stays. A
              -- stopped VM fails the attach, which ends the loop so the sync
              -- below removes the session instead of booting the VM again.
              options = { command = {
                "sh", "-c",
                [[while :; do "$0" run "$1" --no-create -- || break; sleep 1; done]],
                vm, name,
              } },
            },
          },
        } },
      })
      if created == nil then error("session.create for " .. name .. ": " .. create_err, 0) end
      state.sessions[name] = created.session_id
      changed = true
    end
  end

  if changed then save(state) end
end

sync()
rex.every(interval, sync)
