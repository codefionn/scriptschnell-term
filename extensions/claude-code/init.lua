-- Claude Code in devcontainers, VMs and remote machines.
--
-- When a devcontainer on this machine or a local VM comes up, this copies
-- your Claude Code setup into it (settings, CLAUDE.md, agents, commands,
-- skills, hooks, plugins) and installs Claude Code there if it is missing.
-- The palette command "Claude Code: set up this environment" does the same
-- on demand.
--
-- Remote machines and SSH hosts use their own ~/.claude. Nothing is copied
-- to them, nor into devcontainers on them; only a missing Claude Code is
-- installed. README.md says how to bring files over when you want to.
--
-- scriptschnell-term installs this extension and keeps it current. Grant its
-- permissions on the Extensions page of the settings (Ctrl+,).
--
-- Your login is NOT copied unless you turn on "Copy login credentials".
-- Copying it gives everything that runs in the environment your Claude
-- account. Without it, run `claude` once inside and log in there.

-- The settings come from manifest.toml; change them on the extension's
-- page of the settings.
local settings = term.settings()
local config = {
  kinds = {},
  copy = settings.copy,
  -- Never copied: caches, history and per-machine state.
  exclude = { "cache", "*.log", "*.lock" },
  credentials = settings.credentials,
  install = settings.install,
}
for _, kind in ipairs(settings.kinds) do
  config.kinds[kind] = true
end

local home = os.getenv("HOME") or os.getenv("USERPROFILE") or ""
local source = home .. "/.claude"

local function exists(path)
  local file, _, code = io.open(path, "r")
  if file then
    file:close()
    return true
  end
  -- Windows does not open directories: it denies access (EACCES) to one that
  -- is there.
  return term.os == "windows" and code == 13
end

local function copy_setup(worktree)
  if not exists(source) then
    term.notify("claude-code: no ~/.claude to copy", "warning")
    return 0
  end
  local copied = 0
  for _, name in ipairs(config.copy) do
    local path = source .. "/" .. name
    if exists(path) then
      term.copy{ from = path, to = "~/.claude", worktree = worktree, exclude = config.exclude }
      copied = copied + 1
    end
  end
  if config.credentials and exists(source .. "/.credentials.json") then
    term.copy{ from = source .. "/.credentials.json", to = "~/.claude", worktree = worktree }
  end
  return copied
end

local function install(worktree)
  if config.install then
    term.run{
      cmd = {
        "sh", "-c",
        "command -v claude >/dev/null 2>&1 || [ -x \"$HOME/.local/bin/claude\" ] "
          .. "|| curl -fsSL https://claude.ai/install.sh | bash",
      },
      worktree = worktree,
    }
  end
end

term.on("environment_ready", function(e)
  if not config.kinds[e.kind] then
    return
  end
  -- Only what runs on this machine gets this machine's files.
  if e.kind == "vm" or (e.kind == "devcontainer" and e.host == "local") then
    copy_setup(e.worktree)
  end
  install(e.worktree)
end)

term.command{
  name = "claude-code.setup",
  title = "Claude Code: set up this environment",
  run = function()
    local ctx = term.context()
    if not ctx.worktree then
      term.notify("claude-code: no worktree selected", "error")
      return
    end
    local container = ctx.runtime == "devcontainer"
    if ctx.kind == "local" and not container then
      term.notify("claude-code: terminals here already use your ~/.claude", "info")
      return
    end
    if ctx.runtime == "sandbox" then
      term.notify(
        "claude-code: a sandbox uses the ~/.claude and ~/.claude.json of its machine",
        "info"
      )
      return
    end
    if (container and ctx.kind == "local") or (not container and ctx.kind == "vm") then
      local copied = copy_setup(ctx.worktree)
      install(ctx.worktree)
      term.notify("claude-code: copying " .. copied .. " entries of ~/.claude")
      return
    end
    install(ctx.worktree)
    term.notify("claude-code: " .. ctx.env .. " uses its own ~/.claude, nothing is copied", "info")
  end,
}
