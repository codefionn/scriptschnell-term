# Configuring scriptschnell-term

scriptschnell-term keeps its files in the usual places of each platform, each in a
`scriptschnell-term` directory:

| Kind | Linux and BSD | macOS | Windows |
| --- | --- | --- | --- |
| Configuration | `$XDG_CONFIG_HOME`, else `~/.config` | `~/Library/Application Support` | `%APPDATA%` |
| Data | `$XDG_DATA_HOME`, else `~/.local/share` | `~/Library/Application Support` | `%LOCALAPPDATA%` |
| State | `$XDG_STATE_HOME`, else `~/.local/state` | `~/Library/Application Support` | `%LOCALAPPDATA%` |
| Cache | `$XDG_CACHE_HOME`, else `~/.cache` | `~/Library/Caches` | `cache\` in the data directory |
| Logs | `logs/` in the state directory | `~/Library/Logs` | `logs\` in the data directory |

`--config-dir DIR` on the command line, else `$SCRIPTSCHNELL_TERM_CONFIG_DIR` (the older
`$CMDTERM_CONFIG_DIR` still works), puts all of them into that one directory instead,
with the same file names. Use it for a scratch configuration.

| Path | What it is | Who writes it |
| --- | --- | --- |
| Configuration: `settings.json` | Preferences, described below | Settings overlay (Ctrl+,), or you |
| Configuration: `extensions/` | Your own Lua extensions | You |
| Configuration: `remote/` | Keys, trusted and allowed machines, the machine book `machines.json`, accounts `accounts.json`, pairing codes `pairing.json`, `server.json` for VMs and logins | Settings pages Remote machines and Virtual machines |
| Data: `CONFIGURATION.md` | This file | The app, on every start |
| Data: `extensions/` | The shipped extensions, `README.md` (the extension reference) and `types/` | The app, on every start |
| Data: `remote/` | VM images and disks | Settings page Virtual machines |
| Data: `bin/` | `scriptschnell-term-remote` and `scriptschnell-term-proxy-bridge`, copied out of the AppImage, which takes them along when it quits and which sandboxes do not see | The app, on every start from an AppImage |
| Data: `extension-data/` | What extensions keep with `term.store`, one directory per extension and one JSON file per key | Extensions |
| Data: `project-data/` | What extensions keep per project with `term.project_store`, as `<project id>/<extension>/` | Extensions |
| State: `state.json` | Projects, worktrees, panel layout per worktree | The app |
| State: `sandbox/` | Shell history, neovim state, the state directory and stand-in files of sandboxes | The app |
| Cache: `blocklists/` | Downloaded blocklists | The app |
| Logs: `scriptschnell-term.log` | The app's errors, warnings and notices, which Settings, Logs lists; `scriptschnell-term.log.1` holds the older ones once the file passes 1 MiB | The app |
| Logs | Devcontainer, job and VM image logs | The app |

The app loads the shipped extensions and your own; one of yours replaces a shipped one of
the same name. A build without the `third-party-extensions` Cargo feature, which is on by
default, loads only the shipped extensions, as shipped, and never reads your
`extensions/`. Its control socket refuses extension changes from agents with 403. The app also writes `.luarc.json` and `tlconfig.lua` into your
`extensions/`, pointing lua-language-server and Teal at the type files.

Older versions kept everything in `~/.config/scriptschnell-term` (before that
`~/.config/cmdterm`). The first start of this version moves each file to its place, unless
one is already there. A shipped extension you changed stays in your `extensions/` as
your own, and VM images and disks leave a symlink at their old path, because
`server.json` names them by absolute path.

The app reads `settings.json` at start and writes it whenever the settings overlay changes
something. Edit it by hand while the app is closed, or press Reload extensions afterwards
for extension-related keys. A missing key takes its default, so a trimmed file still
loads. A file that does not parse is reported and the defaults are used for this run.
Reset all settings, at the end of the Project page in the settings overlay, writes the defaults after a
second click, stops serving this machine and opens the first-start setup again.

Sandboxed terminals cannot read these directories, except `CONFIGURATION.md` and
`extensions/` of the data directory and your `extensions/`, which are mounted read-only.
A directory inside a path the sandbox may write, such as the cache inside `~/.cache`,
stays hidden there. Windows sandboxes cannot hide it, so there it is read-only.

## settings.json

```json
{
  "font_size": 14.0,
  "font_family": "Iosevka",
  "color_scheme": "system",
  "language": "system",
  "worktree_titles": "agent",
  "window_frame": "app",
  "jj": false,
  "keymap": "cmdterm",
  "keybindings": { "ctrl+b |": "split_side_by_side", "ctrl+b %": null },
  "disabled_extensions": ["dotfiles"],
  "enabled_extensions": ["aspnet-devcerts"],
  "extension_permissions": { "npm": ["env", "filesystem", "sandbox", "secrets", "guards"] },
  "extension_filter": "all",
  "extension_settings": { "dotfiles": { "files": [".gitconfig", ".tmux.conf"] } },
  "forge_hosts": { "forgejo.forgejo": ["codeberg.org", "git.example.org"] },
  "container_engine": "podman",
  "default_runtime": "sandbox",
  "sandbox": {
    "writable": ["~/.cache"],
    "hidden": ["~/.ssh", "~/.gnupg"],
    "pass_env": ["HF_TOKEN"],
    "network": true,
    "restrict_network": true,
    "host_network": false,
    "allowed_hosts": ["github.com", "*.github.com", "crates.io"],
    "intercept_tls": true,
    "hosts_chosen": true,
    "engines": "passthrough",
    "sidecar": { "engine": "podman" },
    "guards": { "cmdterm.git-push": "allow", "npm.publish": "block" },
    "change_requests": { "create": "ask", "comment": "allow", "merge": "block" }
  },
  "remote": { "serve": false, "listen": "0.0.0.0:7722", "fused": [] },
  "vpn": { "nebula_config": "/etc/nebula/config.yml" },
  "check_updates": true,
  "auto_update": true,
  "freeze_idle_agents": 15,
  "cpu_mode": { "local": "balanced", "remote": "off", "efficiency_cores": true },
  "agents_use_bash": true,
  "default_agent": "claude",
  "agent_control": "local",
  "estimates": { "enabled": true, "device": "auto" },
  "debug_browser": { "browser": "auto", "headless": true, "agents": "local" }
}
```

### Appearance

- `font_size`: terminal font size in logical pixels. `--font-size` overrides it for one run.
- `font_family`: an installed monospace family. Leave it out for the bundled face.
- `color_scheme`: `system` (follows the desktop's light or dark mode), `spruce`,
  `spruce-light`, `spruce-black` (Spruce on true black for OLED screens),
  `gruvbox-dark`, `solarized-light` or `nord`.
- `language`: `en`, `de`, or `system` for the system locale.
- `worktree_titles`: what the sidebar names a worktree after. `agent`, the default, shows
  the window title the last agent session in its terminals gave itself, such as Claude
  Code's name for the task, with the branch under it. A worktree where no agent ran yet
  shows its branch. `branch` always shows the branch. The palette switches between them.
  Titles count from the first state an agent's hooks report (Settings, Agents) or the
  agent reports itself (OSC 7501) until its session ends, so a shell's title never
  replaces the agent's. Each worktree keeps its last 8 titles in `state.json`.
- `window_frame`: who draws the window's title bar. `app`, the default, opens the window
  without the system's frame: the tab strip ends in Minimize, Maximize (Restore while
  maximized) and Close buttons, a press on its empty part moves the window, a double press
  there maximizes it, and a 4 px band along the window's edges resizes it. `system` lets
  the window system draw the title bar and the border. The palette switches between them,
  and the window follows at once.

### Jujutsu

- `jj`: off by default. On, the app reads a repository that has a Jujutsu workspace with
  `jj`, also when git shares the directory (a colocated repository). Worktrees are then
  jj workspaces and branches are bookmarks. A machine without `jj` falls back to git or
  Mercurial. A new clone also becomes a colocated jj repository (`jj git init
  --colocate`). One project can choose for itself with `jj` in `state.json`; the palette
  has Use jj for jj repositories and Use jj in this project, and their Stop using
  counterparts.
- With jj, a worktree's revision is the parent of its working-copy commit (`@-`), so a
  new worktree starts there and leaves the working copy's changes behind. A new branch is
  a bookmark on the new worktree's working-copy commit. The sidebar shows a bookmark at
  `@`, else one at `@-`, and the change id when there is none. The status poll snapshots
  the working copy like `jj status`, so it counts new files as changes; jj tracks them
  itself, so nothing shows as untracked. Removing a worktree runs `jj workspace forget`
  and deletes the directory; its last snapshot stays in the repository as a commit.
  Review compares against `trunk()`, and leaves out the working-copy commit unless W adds
  it.

### Sidebar search

The field at the top of the sidebar (`search_worktrees`, Ctrl+Shift+S in the `cmdterm`
keymap) searches the selected tab as you type. Switching tabs keeps the query.
**Projects** searches each worktree's agent session titles, branch, project, folder,
path, change request and what its agents wait for. **Agents** ranks individual
sessions across all groups, even collapsed ones. You can also search by agent name,
session ID or status. For example, try `codex billing` to find a Codex session
that worked on billing.

In titles and other text, words match when they are equal, share a stem ("fixing"
and "fixed"), one starts the other, they mean the same thing in a coding project ("bug"
and "fix", "login" and "auth", "Suche" and "search"), they are one or two typos apart,
or the word is a field's initials (`frs` for `feature/rail-search`). Filler words such
as "the" or "wo" are left out, and half of the remaining words have to match. Up and
Down move the highlight. Enter opens the worktree, focuses the running agent's pane
or resumes a saved session and clears the field. Escape clears the field. Press it
again to return to the panel.

### Keyboard

- `keymap`: the preset. `cmdterm` (Ctrl+Shift shortcuts that leave every control code to
  the shell), `tmux` (Ctrl+B prefix), `vscode`, `cursor`, `windows-terminal` or `konsole`.
- `keybindings`: your own bindings on top of the preset and of extension bindings. The key
  is a sequence such as `"ctrl+alt+g"` or `"ctrl+b g"` (two strokes). The value is an
  action, or `null` to remove a binding.

Actions: `palette`, `settings`, `search_worktrees`, `toggle_sidebar`, `focus_tabs`, `focus_back`, `new_terminal`, `new_agent`, `files`, `explore`, `review`, `monitor`,
`tasks`, `debug_browser`, `close_panel`, `close_pane`, `close_tab`, `move_pane_to_tab`, `split_side_by_side`,
`split_stacked`, `focus_next_pane`, `focus_previous_pane`, `grow_pane`, `shrink_pane`, `next_tab`, `previous_tab`,
`tab_1` to `tab_9`, `pane_1` to `pane_8`, `send_text:<text>` and
`command:<extension command name>`.

The Keyboard page of the settings lists every binding in effect and where it comes from.
Clicking a binding there records the next key as its new one, Escape cancels. The page
writes the key into `keybindings` and sets the action's old keys to `null`, or drops them
when they were your own.

### Extensions

- `disabled_extensions`: extensions that are listed but not loaded.
- `enabled_extensions`: extensions that are off until turned on, because their
  `manifest.toml` says `enabled = false`, and that you turned on. The shipped
  `aspnet-devcerts` is one of them. A name in `disabled_extensions` stays off.
- `extension_permissions`: what you granted each extension, the exact set of
  permissions its `manifest.toml` declares that are on. The extension runs with just
  those; while none of the declared ones are on it is listed as waiting and not
  loaded. Permissions are `terminal`, `browser`, `worktree`, `copy`, `run`, `trust`, `sandbox`, `secrets`, `guards`,
  `network`, `filesystem`, `process` and `env`; `extensions/README.md` says what each one unlocks.
  Shipped extensions have what their shipped manifest declares until you set an entry;
  changing one pins the set to exactly what you leave on.
- `extension_filter`: which extensions the Extensions page lists: `all` (the default),
  `active` (every extension not turned off) or `disabled`.
- `extension_settings`: values of the settings an extension declares under
  `[[settings]]` in its `manifest.toml`, per extension and key. A missing key takes the
  manifest's default. Each extension's page of the settings edits them, and each shipped
  extension's `README.md` lists its keys.
- `forge_hosts`: the accounts of each forge, per forge id (`<extension>.<forge>`), as
  the Accounts page of the settings (Ctrl+, then Accounts) edits them, such as
  `"forgejo.forgejo": ["codeberg.org", "git.example.org"]`. A forge without an entry has
  the accounts its extension names. Values that older versions kept under
  `extension_settings` (`hosts` of `github`, `gitlab`, `forgejo` and `gitea`, `accounts`
  of `bitbucket` and `azure-devops`) move here on load.
- `forge_accounts`: forge accounts signed in to on the Accounts page, from
  `<extension>.<forge>/<account>` to the user name the forge gave, such as
  `"github.github/github.com": "octocat"` or `"github.github/github.com/acme": "acme-bot"`
  for an account that holds only the repositories of one owner. The tokens are in the system's secret storage
  under the service `scriptschnell-term-forge` and that key, never in this file. Sign
  out on the Accounts page removes both.

The rail's Agents tab lists the worktrees where agent sessions ran: finished ones whose
branch is not merged on top, working and merged ones in collapsed groups. Forge
extensions (`github`, `gitlab`, `bitbucket`, `forgejo`, `gitea`, `azure-devops`) tell it which
branches are merged. The button beside a row with a change request opens its comments in
a read-only panel, with each code comment placed on the worktree's current head, also
after force pushes. A row's context menu marks its session done, which moves it into a
collapsed Done group until the agent works again, and fetches, pulls and pushes the
worktree's branch like the worktree's menu on the Projects tab.

### Sandboxes and containers

A worktree's terminals run on the host, in its devcontainer, or in a sandbox. Settings are
not per project except on the Project page: the Sandboxing page sets `default_runtime` for
every project, a project can choose for itself on its Project page (`runtime` in
`state.json`), and the palette switches one worktree. The worktree keeps the choice in
`state.json`.

- `default_runtime`: where a worktree the app opens for the first time runs: `sandbox`,
  `devcontainer` or `host`, unless its project chose another. The Sandboxing page
  picks it, and changing it moves only worktrees opened afterwards. The default is `sandbox`, except on Windows, where it is
  `host` (see "Why Windows runs on the host" below). With `devcontainer`, a worktree without a
  `devcontainer.json` uses that default. A project's choice moves the worktrees it
  knows when it is picked, each where it fits: a devcontainer only where the worktree
  has a `devcontainer.json`, the others take `default_runtime`. The first-start setup asks for it. A worktree
  keeps its runtime in `state.json` only when it differs from that default, so on
  Windows a worktree saved in a sandbox before this default changed now runs on the host;
  pick the sandbox for it again in its runtime menu to keep it there.

- `container_engine`: `docker`, `podman` or a path. Leave it out for docker when
  installed, else podman.
- `sandbox.writable`: extra paths sandboxes may write. The worktree is always writable,
  and so is the state of coding agents: `~/.claude`, `~/.claude.json`, `~/.codex`,
  `~/.local/share/opencode`, `~/.local/state/opencode`, `~/.pi/agent`, `~/.copilot`,
  `~/.cache/copilot`, `~/.qwen`, `~/.gemini` (with Antigravity CLI's
  `~/.gemini/antigravity-cli`), `~/.config/antigravity`, `~/.kimi-code` and `~/.vibe`. Their settings,
  hooks, plugins, skills and instruction files stay read-only, because the agents on the
  host run what those name. Windows sandboxes deny writes to these too. On Linux and
  Windows a sandbox can keep only an existing path read-only, so when one is missing in
  an agent's directory, the app creates it first: an empty directory, an empty Markdown or
  TOML file, or a JSON file with no settings (`{}`, or `{"mcpServers": {}}` for MCP
  configurations and `{"providers": {}}` for pi's `models.json`). Neovim's state
  directory is replaced by one per project. So is the state directory itself
  (`$XDG_STATE_HOME`, `~/.local/state`), which programs such as ble.sh must be able to
  write; the host's entries in it show through read-only, except ble.sh's `blesh`,
  which each project keeps its own of. Sandboxes on a scriptschnell-term server get one
  there too.
- The repository's metadata stays writable, so git and hg work in a sandbox, but not
  the parts that make git and hg run commands or lead them to other metadata, since the
  app runs them on this machine for the sidebar and the explore panel: `.git/config`, `.git/config.worktree`,
  `.git/hooks`, `.git/commondir`, the list of worktrees in `.git/worktrees` (the
  sandbox's own worktree keeps its entry, except `commondir`, `gitdir` and
  `config.worktree`), a linked worktree's `.git` file, and hg's `.hg/hgrc`,
  `.hg/hgrc-not-shared`, `.hg/requires`, `.hg/sharedpath` and `.hg/cmdterm-shares`. A git
  directory outside the worktree, such as one made with `--separate-git-dir` or a
  submodule's checkout opened as a project, gets the same, and so does the directory a
  `.git` symlink leads to. bubblewrap cannot mount over the link itself, so a sandbox can
  replace it, and a sandbox can rewrite the `.git` file of a linked worktree inside its
  own worktree. So the app's git commands never read a worktree's `.git`: they read the
  common git directory the app recorded when the project was added (`git_dir` in
  `state.json`; see below for projects added with an older version), and a
  linked worktree's directory from that directory's list of worktrees. Missing files are created empty first, except `commondir`, which
  git reads in every git directory and which is created holding `.`, the directory
  itself: without it a sandbox could point the app's git commands at metadata of its
  own. On macOS nothing is created, since the sandbox denies writes to missing paths
  too. In a project on another machine that machine creates them before the sandbox
  starts. The `.git` and `.hg` directories cannot be renamed or replaced. So in a sandbox
  `git config`, `git remote add`, `git branch --set-upstream-to`, `git submodule init`
  and `git worktree add` fail, `git push -u` pushes but cannot record the upstream, and
  `git branch -m` renames the branch but exits with 128 because it cannot update the
  configuration. Pass a setting for one command with `git -c key=value` or
  `GIT_CONFIG_COUNT`, push with `git push origin HEAD`, or run the command in a terminal
  on the host. A submodule's own configuration stays writable, so the app's git commands
  run no fsmonitor command and no hook, and do not look for uncommitted changes inside
  submodules: a submodule counts as changed in the sidebar when its commit changes, not
  when its files do. Removing a worktree from the app refuses one with changes or with a
  checked out submodule, as git does, but the app checks that itself with the recorded
  metadata, before git looks inside it. In a project on another machine the app does not
  read the `.git` file when a sandbox starts. It protects the recorded git directory
  instead, so a separate git directory is protected there too, and a linked worktree's
  entry in that directory's `worktrees` list as the last poll found it. Before the first
  poll it takes the entry to be named after the worktree, as `git worktree add` names
  it; if it is named otherwise, git in that sandbox cannot write it until the terminal
  starts again. A local project added with an older version gets its git directory
  recorded when the app starts, before any sandbox. One on another machine gets it at
  its first poll; until then its sandboxes keep the main worktree's `.git` in place and
  do not start when it is a file or a link.
  The app's own git commands are safe from a replaced `.git`, but git you run yourself
  in a terminal on the host, and shell prompts and editors that run git there, still
  follow it. When a poll finds a worktree's `.git` on this machine leading elsewhere
  than the recorded metadata, the app shows a notice naming the worktree. Do not run git
  there on the host until you have looked: `ls -la .git` shows what it is, `git
  rev-parse --git-dir` where it leads. Put the link or the `.git` file back, or run git
  with `GIT_DIR` set to the recorded directory (`git_dir` in `state.json`). jj keeps a
  repository's settings in `~/.config/jj/repos`, outside the sandbox's reach; versions
  of jj that still read `.jj/repo/config.toml` get no protection.
- `sandbox.hidden`: paths sandboxes cannot read. The default list covers SSH and GPG keys,
  cloud credentials, `~/.netrc`, `~/.git-credentials`, password stores and this directory.
  Where a hidden path and a writable or project folder lie inside each other, the deeper
  one wins: a hidden directory inside the worktree stays hidden, and a writable folder
  inside a hidden directory shows through.
  On Windows, the restricted token cannot limit reads, so only an AppContainer hides them,
  and only inside directories it may read or write (for example credentials in `.cargo`).
  Hiding a path is the only way to keep a sandbox from a Unix socket in it. The read-only
  file system does not stop a program from connecting to one, so the system bus
  (`/run/dbus`) and sockets in the home directory, such as `~/.1password/agent.sock`,
  stay reachable unless you add them here. `XDG_RUNTIME_DIR`, with the session bus, the
  Wayland socket and the SSH and GPG agents, is always hidden, and `/tmp`, with the X11
  sockets, is the sandbox's own. With `sandbox.gui` the Wayland and X11 sockets show
  through, with `sandbox.sound` the PipeWire and PulseAudio sockets, and nothing else
  there.
- Sandboxes on this machine inherit the app's environment variables, minus a few.
  `SSH_AUTH_SOCK`, `GPG_AGENT_INFO` and `DBUS_SESSION_BUS_ADDRESS` always go, and so do
  the engines' variables (see `sandbox.engines`). Every variable whose name looks like a
  credential goes too. A name counts when it contains `TOKEN`, `SECRET`, `PASSWORD`,
  `PASSWD`, `API_KEY`, `APIKEY`, `ACCESS_KEY`, `PRIVATE_KEY` or `CREDENTIAL`, in any case,
  when it is `AZURE_DEVOPS_EXT_PAT`, or when a word of it between underscores contains
  `AUTH`. Words with `AUTHOR` in them
  don't count, so `GIT_AUTHOR_NAME` and `XAUTHORITY` stay. That removes `GITHUB_TOKEN`,
  `GH_TOKEN`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`,
  `NPM_TOKEN`, `CARGO_REGISTRY_TOKEN`, `HF_TOKEN` and `GOOGLE_APPLICATION_CREDENTIALS`,
  among others. Only the name is checked: a password inside `DATABASE_URL`, or a key in
  a variable named `STRIPE_KEY`, still gets in. Start the app without those.
- Agents keep the variables they log in with: `ANTHROPIC_API_KEY`,
  `ANTHROPIC_AUTH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN` (Claude Code), `OPENAI_API_KEY`
  and `CODEX_API_KEY` (Codex), `OPENCODE_API_KEY` and `OPENROUTER_API_KEY` (OpenCode),
  `ANTHROPIC_OAUTH_TOKEN` (Pi; both also read the Anthropic, OpenAI and Gemini keys),
  `COPILOT_GITHUB_TOKEN` (Copilot CLI), `DASHSCOPE_API_KEY` (Qwen Code, which also reads
  `OPENAI_API_KEY`), `GEMINI_API_KEY` and `GOOGLE_API_KEY` (Gemini CLI), `KIMI_API_KEY`
  and `MOONSHOT_API_KEY` (Kimi) and `MISTRAL_API_KEY` (Mistral Vibe). Antigravity CLI
  keeps a Google login in the keyring (see `cmdterm.keyring` below) and reads
  `GEMINI_API_KEY` only with `modelProvider` set to `gemini`. This is a trade-off.
  The app builds one sandbox per worktree before it knows which agent a terminal will
  run, so every one of these that you set reaches every command in every sandbox, not
  only the agent that needs it. Start the app without the keys of agents you don't use.
  Copilot CLI logged in through `GH_TOKEN` or `GITHUB_TOKEN`, Claude Code on Bedrock
  with AWS keys and Gemini CLI on Vertex with `GOOGLE_APPLICATION_CREDENTIALS` need
  `sandbox.pass_env`. Agents that extensions add keep the variables they name in
  `sandbox.login_vars` of `term.agent`.
- Variables the app sets for a sandbox stay even when their names look like
  credentials: the proxy's, `SCRIPTSCHNELL_TERM_TOKEN`, a project's or worktree's
  `env_vars`, and the
  fake credentials extensions hand out (`term.secret` in the extension reference),
  which the proxy swaps for the real ones on the way out. A fake credential is the safer
  way to give sandboxes a login, since the real one never enters them.
- Sandboxes on another machine start from that machine's environment. A shell there
  removes the variables that look like credentials by the same rule, keeping the same
  names, before it starts bubblewrap. It lists them with `awk`; without `awk` the
  sandbox does not start. A name the shell cannot `unset`, such as `MY-TOKEN`, goes to
  bubblewrap's `--unsetenv` instead. Such a name cannot be kept with `sandbox.pass_env`
  there.
- `sandbox.pass_env`: names of variables that sandboxes keep although they look like
  credentials, such as `["HF_TOKEN"]`, compared ignoring case. Empty by default.
- Seatbelt on macOS starts from a profile that allows what it does not deny. It denies
  asking LaunchServices, Apple Events and launchd to start programs, which would run
  outside the sandbox, so `open`, `osascript`, `launchctl` and adding login items fail
  in a sandbox. Whether `network` is on or off, programs in it connect only to the Unix
  sockets the app passes in (its control socket, container engines), sockets in writable
  folders and in the shared temporary directories (`/tmp`, `/var/folders`), and the
  system's DNS and log sockets. In the temporary directories, launchd's sockets (the SSH
  agent, XQuartz) and tmux servers are denied, but a socket another program of yours
  keeps there, such as an editor's, stays reachable. Programs in a sandbox cannot look
  at processes outside it, and cannot read any process's arguments or environment, so
  one project's sandbox cannot read another's proxy password. `ps` and `pgrep -f` show
  no arguments there, not even of the sandbox's own processes. The window server is out
  of reach too, so a sandbox cannot post keystrokes or clicks to your windows; GUI
  programs started in a sandbox, including a headed browser for tests, cannot open a
  window. Run them headless, or turn on `sandbox.gui`.
- macOS versions differ in which sandbox rules they know, and `sandbox-exec` refuses a
  profile with one it does not know. When it starts, the app tries the full profile
  once with `/usr/bin/true`, in the background. If it is refused, the app tries each
  group of rules (launch, mach services, window server, Unix sockets, process info,
  process arguments) on its own, keeps the ones that load and shows a notice naming the
  dropped ones. A sandboxed terminal that opens before the probe is done waits for it up
  to two seconds, then starts with every group; so do later ones until the probe ends.
  The app probes again after a restart.
- Windows sandboxes run each command on a desktop of its own, which you never see, in a
  job object. Windows they open stay invisible there, and they cannot send keystrokes or
  clicks to your windows or hook them. No window messages, DDE or global atoms reach
  programs outside the job, and it cannot log you off, switch desktops or change system
  and display settings. If a command cannot connect to its desktop, the launcher runs it
  again on your desktop and warns once, in the terminal. With `sandbox.gui` it runs
  commands on your desktop from the start. An AppContainer
  (`windows_appcontainer`) shares your desktop, but runs at low integrity, which keeps
  its input from your windows. The clipboard stays open, because pasting an image into
  an agent (Alt+V or Ctrl+V in Claude Code) reads it from inside the sandbox, so a
  program there can read what you copy. COM servers that already run with your full
  rights, such as Explorer's, still take calls from a sandbox outside an AppContainer.
- A tool in a sandbox that opens a browser for a login fails on macOS and Windows, or
  starts the browser inside the sandbox: `open`, `start` and `explorer` cannot hand the
  URL to a browser outside. Ctrl+click the URL the tool prints instead; the app opens
  it in a browser panel, outside the sandbox. The control socket has no request that
  opens a URL.
- One project can add folders for its own sandboxes on the Project page of the settings
  (palette: Project settings). They land in `state.json`, see `sandbox` there.
- `sandbox.memory_percent`: the percent of the machine's memory each terminal in a
  sandbox may hold, 10 to 100, 80 by default. The slider is Memory per terminal on the
  Sandboxing page, in steps of five. It becomes the terminal's `MemoryMax` where it runs in
  a systemd scope (see CPU limits), so the kernel ends the process that holds the most in
  a terminal that reaches it, and it applies to terminals started after the change.
- `sandbox.gui`: programs in sandboxes on this machine may open windows, such as a
  headed browser, a GUI test runner or an app's own windowed tests. Off by default. The
  switch is Windows on the Sandboxing page, and a project can set it for its own
  sandboxes on the Project page (`sandbox.gui` in `state.json`). Terminals pick it up
  when they start. A project on another machine never gets it, since the display is
  this machine's.
  On Linux, bubblewrap binds the Wayland socket (`$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`)
  and the socket of a local X11 display (`/tmp/.X11-unix/X0` for `DISPLAY=:0`) into
  the sandbox, with the X authority file (`XAUTHORITY`, else `~/.Xauthority`), and the
  GPU's device nodes (`/dev/dri` and NVIDIA's `/dev/nvidia*`) over its minimal `/dev`.
  The rest of the runtime directory stays hidden: the session bus, audio (PipeWire,
  PulseAudio, see `sandbox.sound`) and the SSH and GPG agents. A display over TCP, such as `ssh -X`'s
  `localhost:10`, is left out. X11 clients try the abstract socket first, which an
  isolated sandbox and Landlock (see `host_network`) keep from them, and then connect
  through the socket file.
  On macOS, Seatbelt lets the sandbox reach the window server. On Windows, the launcher
  runs commands on your desktop instead of one of their own; an AppContainer shares it
  anyway.
  This opens a way out of the sandbox. A Wayland client can read the clipboard while it
  has focus. An X11 client, also through Xwayland, can read every window's content and
  the clipboard, and send keystrokes and clicks to your other windows, including a
  terminal outside the sandbox. On macOS and Windows, programs in the sandbox can send
  input to your other windows. Turn it on for projects whose code you trust, and prefer
  Wayland: unset `DISPLAY` in the app's environment to keep X11 out.
- `sandbox.sound`: programs in sandboxes on this machine may play sound, such as a game
  or an app's tests with audio. Off by default. The switch is Sound on the Sandboxing
  page, and a project can set it for its own sandboxes on the Project page
  (`sandbox.sound` in `state.json`). Terminals pick it up when they start. A project on
  another machine never gets it, since the sound server is this machine's.
  On Linux, bubblewrap binds the PipeWire socket (`$XDG_RUNTIME_DIR/pipewire-0`, or
  `PIPEWIRE_REMOTE` in `PIPEWIRE_RUNTIME_DIR`) and the PulseAudio socket
  (`$XDG_RUNTIME_DIR/pulse/native`, `native` in `PULSE_RUNTIME_PATH`, or the first
  local server in `PULSE_SERVER`) into the sandbox. PipeWire's `pipewire-pulse` serves
  the PulseAudio socket too, so programs for either server work. The rest of the runtime
  directory stays hidden, PipeWire's `pipewire-0-manager` among it, and so do the sound
  card's devices in `/dev/snd`: a program that opens ALSA's hardware devices directly
  instead of going through the sound server finds none. Seatbelt on macOS does not keep a
  sandbox from Core Audio, so the switch only shows on Linux.
  Both sockets let a program record from your microphone too, and list the other
  programs that play sound. Turn it on for projects whose code you trust.
- `sandbox.network`: off cuts the network entirely.
- `sandbox.restrict_network`: with `network` on, sandboxes reach only `allowed_hosts`,
  through a filtering proxy in the app. On by default. The proxy listens on a port on
  `127.0.0.1` per project, and every program on this machine can connect to it, so each
  port takes a random password. Sandboxes get it in the proxy variables
  (`HTTP_PROXY=http://cmdterm:PASSWORD@127.0.0.1:PORT`), and curl, git, npm, pip, cargo,
  Node and Python send it as `Proxy-Authorization`. A connection without it gets `407`,
  and the proxy never passes the header on. A new password is made each time the app
  starts. A local bubblewrap sandbox with a network of its own reaches the proxy through a
  socket bound into it and gets no password. bubblewrap gets the proxy variables, and the
  other variables the app sets for the sandbox, through its environment and not on its
  command line, which other users of this machine can read. The stand-ins for shell
  startup files (see `allowed_hosts`) hold the password, so the app writes them readable
  by you only.
- `sandbox.host_network`: with `network` on and `restrict_network` off, a local bubblewrap sandbox shares this
  machine's network and ports. Off by default: the sandbox has a loopback of its own, so
  servers in it bind no ports on this machine, and only proxy-aware traffic (HTTP, HTTPS
  and CONNECT) leaves through the app's filtering proxy, which allows every host when
  `restrict_network` is off, and so does git over SSH (see `sandbox.allowed_hosts`).
  Other SSH, raw TCP and UDP do not get out. The app forwards a
  sandbox's listening ports to the other terminals of the same worktree, and to this
  machine when you expose one (palette entries "Expose port N" and "Stop exposing port
  N", or `control expose`). The other way round, `control expose-host HOST_PORT [PORT]`
  forwards one of this machine's ports into the sandbox, so a process there reaches it
  on the sandbox's own `localhost` (`control host-ports` lists them, `control
  unexpose-host HOST_PORT` stops one). Without `network`, the sandbox also has its own
  loopback and
  forwarding works. Sandboxes on another machine, Seatbelt on macOS and the Windows
  launcher ignore it and keep their network (see `windows_appcontainer` for Windows).
  Terminals already open keep the network they started with. With `host_network` the
  sandbox also shares this machine's abstract Unix sockets, which belong to the network
  and not to the file system, so hiding paths does not cover them. X11's
  `@/tmp/.X11-unix/X0` would let programs in the sandbox open windows on your display
  and type into them. So the app restricts such a sandbox with Landlock (Linux 6.12 or
  later): programs in it cannot connect to abstract sockets bound outside it, or send
  signals to processes outside it. GUI programs in the sandbox then find no display.
  On older kernels, or with Landlock turned off at boot, the sandbox starts without this
  restriction and the abstract sockets stay reachable. The app then shows a notice once.
  Landlock does not restrict binding. A program in the sandbox can still bind an
  abstract name that nothing holds yet, and a program outside that connects to that name
  later talks to the sandbox. For example, when no X server runs, as in a Wayland
  session without Xwayland, a sandboxed program can bind `@/tmp/.X11-unix/X0`. The next
  X11 program you start outside the sandbox connects to it, so the sandbox sees what
  that program draws and copies, and can send it fake input.
  Sandboxes on a scriptschnell-term remote machine (not a VM) with a restricted network
  get a proxy that the server runs, with the allowed hosts, guards, blocklists, logins
  and secrets of this machine's settings and of the extensions turned on for that
  machine (`remote.sandbox_extensions`). Projects a desktop's app shares use that desktop's
  own sandboxes instead (see Projects of other machines). The server keeps real tokens and secrets in its
  vault and gives the sandbox fakes; `crates/cmdterm-remote/README.md` covers it. When
  the server has no such proxy, as older servers, the app shows a notice once and the
  sandbox keeps that machine's network. Sandboxes on a VM, and those with a full network
  on a remote machine, always keep that machine's network and its
  abstract sockets. A scriptschnell-term server there (`scriptschnell-term-remote serve`, or an app
  that serves its machine) restricts them the same way when that machine's kernel has
  Landlock ABI 6. Older servers and kernels start them without the restriction, and no
  notice says so. Sandboxes on a host reached over SSH, or on a host of an extension's
  environment, keep its network too. The first sandbox there makes the app copy its
  `scriptschnell-term-proxy-bridge` to `${XDG_CACHE_HOME:-~/.cache}/scriptschnell-term/bin/` on that
  host, in a folder named after the program's SHA-256, readable by you alone. It skips
  the copy when the file there has the same SHA-256, and replaces it when not. Later
  sandboxes run that copy to restrict themselves as above, after checking its SHA-256
  again; a copy that changed is not run, and the sandbox prints a warning and starts
  without the restriction. The copy happens in the background, so sandboxes that start
  before it is done start without it. The AppImage carries static bridges for x86_64 and
  aarch64 (`scriptschnell-term-proxy-bridge-x86_64`, `-aarch64` beside the app), which run on
  any C library, and the app copies the one for the architecture the host's `uname -m`
  names. Hosts that do not run Linux, hosts on an architecture without a bridge, and
  app builds without one beside the app (a plain `cargo build -p cmdterm`, which only
  serves hosts on this machine's architecture with its own
  `scriptschnell-term-proxy-bridge`, if that runs there) get no copy, and their sandboxes start
  without the restriction.
- On Linux 7.0 or later, bubblewrap sandboxes restrict io_uring, whatever their network.
  Programs in them can use it for reads, writes, sockets, timers, futexes and the rest of
  what Linux 7.1 offers, but not for commands to drivers (`IORING_OP_URING_CMD`, as NVMe
  passthrough, ublk and FUSE use) or zero-copy receive. These fail with `EACCES`, and so
  do opcodes of kernels newer than 7.1 until the app knows them. A program in the sandbox
  cannot add restrictions of its own to a ring, since every ring already carries the
  sandbox's. The kernel keeps the restriction across `fork` and `exec`, and nothing in the
  sandbox can lift it. On older kernels io_uring stays unrestricted, and no notice says
  so. A sandbox on this machine without a network and without forwarded ports starts
  under `scriptschnell-term-proxy-bridge` for this alone. Sandboxes on a scriptschnell-term remote
  machine, a VM or an SSH host are restricted by the bridge there, where that bridge comes
  from this version or later and the kernel there is 7.0 or later.
- `sandbox.windows_appcontainer`: experimental, Windows only, off by default. The
  `scriptschnell-term-sandbox` launcher runs commands in an AppContainer (profile
  `cmdterm-sandbox-<project id>`) instead of under a write-restricted token. Writable
  paths are granted to the AppContainer, and so are read and run rights on the toolchain
  directories of your user profile (`.cargo`, `.rustup`, `.dotnet`, `.nuget`, `.nvm`,
  `.volta`, `.deno`, `scoop`, `AppData\Local\Programs`) and on the proxy's CA bundle.
  Hidden paths inside those directories are denied to the AppContainer. The
  AppContainer has no network capability, so it reaches only the filtering proxy and the
  port hub on this machine's loopback, which needs a loopback exemption. Setting the
  exemption needs an administrator once. Without it, or when the profile cannot be
  created, the launcher prints the reason and uses the restricted token. A path that
  cannot be granted is reported and skipped, and the command still runs in the
  AppContainer. Ports that a
  command listens on show up in the palette like in a Linux sandbox, but they are not
  mirrored into other terminals, because all of them share the host's loopback. Windows
  lets connections into an AppContainer only with a server capability, which the launcher
  does not grant because it would also open the local network, so exposing a port and
  opening it in the debug browser may fail. Whatever
  the mode, Windows sandboxes get the proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`, CA
  bundle variables) when the settings need the proxy. Programs that ignore them are not
  held back unless the AppContainer is on. The setting does not apply with
  `host_network`, or when the proxy is not running and `network` is on: those sandboxes
  keep the host's network under the restricted token.

  In both modes each project gets its own Windows sandbox identity
  (`cmdterm-sandbox-<project id>`) and its own temp dir, `%TEMP%\cmdterm-sandbox\cmdterm-sandbox-<project id>`.
  A sandbox can write only the paths granted to its project, not those of other projects.
  The launcher removes the grants of the old shared identity from the paths it handles.
  Grants are written to the file system and stay when you remove a path from the settings.
- `sandbox.allowed_hosts`: names or `*.example.com`, which matches subdomains but not
  `example.com` itself. The default allows forges (GitHub, GitLab, Codeberg, Bitbucket),
  search engines, search APIs (Exa, Tavily, Brave, Bing, Serper, SerpApi, Jina, Firecrawl,
  Perplexity), AI model APIs (with the endpoints of Copilot CLI, Gemini CLI, Antigravity
  CLI, Qwen Code and Kimi Code), documentation sites, the Rust, npm, PyPI and Go
  registries, and `localhost`, `127.0.0.1` and `::1`, which the proxy reaches on this
  machine. Only such a name, listed exactly, reaches this machine's loopback or a
  link-local address such as a cloud's metadata service: allowing every host
  (`restrict_network` off) does not cover them, and neither does an allowed name that
  resolves to one. Sandboxes still send loopback requests past the proxy by default (`NO_PROXY`),
  so those reach servers inside the sandbox. On Linux, a system startup file that sets
  proxy variables of its own (such as `/etc/profile.d/proxy.sh`) gets a stand-in inside
  the sandbox that sets the sandbox's proxy again at its end, so login shells, such as
  the `bash -lc` Codex runs commands in, keep using the sandbox's proxy. The first-start dialog also offers Maven and Gradle, NuGet, RubyGems and
  Packagist, container registries, and Debian, Ubuntu and Alpine packages.
  While `api.anthropic.com` is allowed, so are `platform.claude.com` and
  `console.anthropic.com`, without being listed here. Claude Code logs in and renews its
  login there. Without them a sandboxed Claude Code cannot finish `/login`, and its login
  ends once the access token expires. In the same way, `api.openai.com` brings
  `chatgpt.com` and `auth.openai.com`, where Codex with a ChatGPT login sends its
  requests and renews its login. Codex 0.177 and later exits at start without them.
- Git over SSH reaches allowed hosts from local bubblewrap sandboxes with a network of
  their own and from Seatbelt sandboxes on macOS, when the sandbox has the proxy. These
  sandboxes get `GIT_SSH_COMMAND`, which runs `scriptschnell-term-proxy-bridge --git-ssh` in place of
  `ssh`, and `GIT_SSH_VARIANT=ssh`. The bridge hands git's remote command to the proxy,
  and the proxy runs this machine's `ssh` for it, with your SSH configuration, agent and
  known hosts, so your keys never enter the sandbox. Only `git-upload-pack`,
  `git-receive-pack` and `git-upload-archive` pass. Host aliases work: the proxy asks
  `ssh -G` where the host leads, and that name must be in `allowed_hosts` and on no
  blocklist. SSH from a sandbox never reaches this machine or a link-local address, even
  with `localhost` allowed. Without a `ProxyCommand` or `ProxyJump` for the host, the
  proxy resolves the name itself and `ssh` connects to that address. `ssh` runs with
  `BatchMode=yes`, so keys must come from your agent or be unencrypted, and the host must
  already be in your known hosts: run `ssh -T git@HOST` once outside the sandbox to add
  it. Guards see the command as the HTTP request of the same service, such as `POST
  /org/repo.git/git-receive-pack`, so a push asks under `cmdterm.git-push` and under
  extension guards on pushes, as one over HTTPS does, and an answer for a repository
  covers both. `ssh` itself, an SSH shell and `hg` over SSH still fail in a
  sandbox, and so do Windows sandboxes, sandboxes with `host_network` and sandboxes on
  other machines, which keep their own SSH. A repository's `core.sshCommand` gives way
  to `GIT_SSH_COMMAND`.
  Commit and tag signing goes through the proxy too. Sandboxes with the proxy on Linux
  and macOS, `host_network` ones included, get `gpg.program` and `gpg.ssh.program` set
  to `scriptschnell-term-proxy-bridge` through `GIT_CONFIG_COUNT`. So `git commit -S`,
  `git tag -s`, `commit.gpgSign` and `git log --show-signature` reach this machine's
  `gpg` or `ssh-keygen`, with your keyring, your GPG and SSH agents and your security
  key, and the keys stay out of the sandbox. The proxy runs the programs your global git
  configuration names in `gpg.openpgp.program` (or `gpg.program`) and `gpg.ssh.program`,
  else `gpg` and `ssh-keygen`, and builds their command lines itself. Signing asks under
  `cmdterm.git-sign` (see below); verifying never asks. A PIN, a passphrase or a touch is
  asked for on this machine, where there is no terminal: gpg-agent needs a graphical
  pinentry (pinentry-gnome3, pinentry-qt or pinentry-mac, not pinentry-curses or
  pinentry-tty), and `ssh-keygen` needs `SSH_ASKPASS` for a key's passphrase or a
  security key's PIN. A touch needs nothing. For SSH signing, a `user.signingKey` path
  is read on this machine, and a literal `key::` key goes along with the request, which
  needs your SSH agent to hold it. Verifying SSH signatures reads
  `gpg.ssh.allowedSignersFile` and `gpg.ssh.revocationFile`: a file the sandbox can
  read goes along, and a hidden one, such as `~/.ssh/allowed_signers`, is read on this
  machine only when your global git configuration names that file. `gpg --verify` runs
  with `--no-auto-key-retrieve`, so a signature never makes it fetch keys. X.509
  signing (`gpg.format=x509`), `gpg.ssh.defaultKeyCommand` and `gpg` or `ssh-keygen`
  run by hand stay inside the sandbox, and so does signing in a command that sets its own
  `GIT_CONFIG_COUNT`. Windows sandboxes and builds without a separate
  `scriptschnell-term-proxy-bridge` program sign inside the sandbox.
  Sandboxes on a scriptschnell-term server with its own proxy sign on this machine too:
  the server sends each signature to the app, which asks under `cmdterm.git-sign` and
  signs with your keys here. An ssh key file in the server's home directory is looked
  for at the same place in your home. While the app is not connected, git waits for it
  up to `sign_wait_secs` in the server's `server.json` (ten minutes by default), and
  the app signs once it connects again. Terminals on such a server outside sandboxes, and
  those in the sandboxes of a project a desktop shares, sign here as well while `remote.forward_signing` is on (see Remote machines).
- `sandbox.intercept_tls`: the proxy also decrypts HTTPS, with a CA that sandboxes trust.
  On by default. Sandboxes trust the CA through `SSL_CERT_FILE`, `CURL_CA_BUNDLE`,
  `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`, `GIT_SSL_CAINFO`, `CARGO_HTTP_CAINFO`,
  `DENO_CERT` and `PIP_CERT`. Bubblewrap sandboxes also see the proxy's bundle in place
  of the system's CA bundle files (`/etc/ssl/certs/ca-certificates.crt`, `/etc/ssl/cert.pem`
  and their Fedora and openSUSE counterparts), for programs that read only those, such as
  appimagetool. On Windows, git is also switched to its OpenSSL backend
  (`GIT_CONFIG_COUNT` with `http.sslBackend=openssl`), because the schannel backend
  ignores `GIT_SSL_CAINFO`. Programs on Windows' own TLS stack, such as .NET, PowerShell
  and winget, trust only the Windows certificate store, which never gets the proxy's CA.
  So on Windows the setting has no effect, and the proxy only decrypts the hosts that
  extensions' secrets and guards need; those programs fail on those hosts. When a
  program turns down the proxy's certificate, `control sandbox` lists the host under
  `recently_refused`.
- `sandbox.hosts_chosen`: `true` once the first-start setup was finished. While it is
  `false`, every start opens it. The setup asks for the language, keymap and color scheme,
  `default_runtime`, which coding agents get hooks, and, when new worktrees run in
  sandboxes that reach allowed hosts only, which common hosts to allow.
- `sandbox.engines`: `passthrough` (the default), `sidecar` or `off`. With `passthrough`, sandboxes of
  local projects reach this machine's container engines directly: docker (rootful,
  rootless, Docker Desktop, Colima, OrbStack, Rancher Desktop), podman, containerd and
  buildkit, through the socket that `DOCKER_HOST`, `CONTAINER_HOST`, `CONTAINERD_ADDRESS`
  or `BUILDKIT_HOST` names, or else the engine's default socket. Sandboxes get these
  variables set to the socket they can reach, and `DOCKER_HOST` points to podman when
  there is no docker. Inside WSL, the interop socket stays open, so Windows programs such
  as `wsl.exe`, `wslc.exe` and `docker.exe` start. On Windows the `scriptschnell-term-sandbox`
  launcher relays the engines' named pipes (`docker_engine`, `podman-machine-default`,
  `containerd-containerd`, `buildkitd`). The engines run outside the sandbox: a container
  a sandbox starts can mount any host path and reach any host, whatever `hidden` and
  `allowed_hosts` say. A docker daemon reached over TLS (`DOCKER_TLS_VERIFY`, or a
  `tcp://` `DOCKER_HOST`) keeps its client certificates: `ca.pem`, `cert.pem` and `key.pem`
  in `DOCKER_CERT_PATH` or `~/.docker` show through. Registry certificates
  (`/etc/docker/certs.d`, `/etc/containers/certs.d`, `/etc/containerd/certs.d`) need
  nothing, since the engines read them on the host, and `nerdctl` reads containerd's from
  the read-only root. `off` hides the sockets and the interop socket. On Linux it also
  hides the engines' own directories (`/run/podman`, `/run/containerd`, `/run/buildkit`,
  `~/.docker/run` and the like), and the sandbox sees `/run` as it was when the sandbox
  started, so an engine started later, such as rootful docker with
  `/run/docker.sock`, stays out of reach of sandboxes that were open already. On macOS
  the engines' default sockets are denied whether they exist or not.
  With `sidecar`, the host's engines are hidden as with `off`, and each local project gets
  an engine of its own in a container on this machine's engine (`container_engine`, or
  podman when installed, else docker). The project's first sandboxed terminal starts it,
  and the sandboxes of all its worktrees share it. Terminals show the sidecar's log until
  it listens, then restart with `DOCKER_HOST` (and `CONTAINER_HOST` for podman) pointing
  to its socket. The sidecar runs privileged and sees the project's worktrees at the same
  path. A worktree added after it started restarts it, which stops the containers running
  inside. It also sees its own storage volume `cmdterm-sidecar-<hash>`, which survives restarts,
  and, read-only, the host's registry certificate directories and CA bundle, so private
  registries and CAs work inside. It sees no other host files, but its network is not
  limited to `allowed_hosts`. Sidecars stop when the app quits. They need Linux, because
  their socket must be on the host's kernel. A project with `nested` off in its
  `sandbox` in `state.json` gets no engine, whichever value this has.
- `sandbox.engines_acknowledged`: `true` once the user keeps `passthrough` on purpose,
  with Keep passthrough on the Sandboxing page or by picking it there. Until then the
  status bar shows a sandboxed worktree as "sandbox · weakened" in the warning color;
  after that as a plain "sandbox", and the Sandboxing page keeps only the warning text,
  without its buttons. Missing means `false`.
- `sandbox.sidecar.engine`: `podman` (the default, `quay.io/podman/stable`) or `docker`
  (`docker:dind`).
- `sandbox.sidecar.image`: an image in place of the engine's default one.
- `sandbox.guards`: `ask` (the default), `allow` or `block` per guard id. Guards hold back
  requests that publish, such as `git push`. The proxy's own guards have ids starting with
  `cmdterm.`; extension guards are `<extension>.<name>`. A forge's guard on change
  requests without an entry here follows `sandbox.change_requests`.
  In `ask` mode the dialog offers "Allow in this session", which holds for the guard and
  host for requests from the same project until the app quits, and "Always allow in this
  project" and "Always block in this project" for requests from a local project's
  sandboxes. That answer holds for the guard and host (or keyring secret) in that project
  only, and the project keeps it in `state.json` (`always_allowed` or `always_blocked`).
  A blocked entry refuses the request without a question and wins over every other answer.
  Settings, Project, Allowed and Blocked list the active project's entries: Remove takes
  one back, "Block instead" and "Allow instead" move it to the other page, and the form at
  the end adds one for a guard and a host (or a keyring secret's label). Host names are
  kept in lowercase. Settings, Extensions, scriptschnell-term lists the allowed entries of
  every project.
  On Linux, `cmdterm.keyring` covers this machine's keyring. Sandboxes don't see the
  session bus. Instead `DBUS_SESSION_BUS_ADDRESS` points to a stand-in that reaches only
  the Secret Service (`org.freedesktop.secrets`, such as gnome-keyring or KWallet), and
  that only when the app itself has a session bus. Listing secrets and reading their
  labels always works. Reading, changing, creating or deleting a secret follows the guard:
  `ask` shows a dialog with the secret's label, and the answer holds for that secret for
  one minute. Coding agents' own logins are the exception in `ask` mode: sandboxes read,
  renew and create them without a dialog, as they may write the agents' login files.
  These are Antigravity CLI's (`service` `gemini`, `username` `antigravity`), which
  waits only five seconds for the keyring and then shows its login screen, Kimi Code's
  (`service` `kimi-code`), Mistral Vibe's API key and account login (`service`
  `ai.mistral.vibe` and `ai.mistral.vibe.oidc`) and those extensions name in `sandbox.keyring` of
  `term.agent`. Deleting one still asks, and `block` blocks them too. Calls to other
  services, owning a bus name and listening to other programs' signals are refused.
  On Linux, `cmdterm.agent-settings` covers the settings coding agents change themselves,
  such as when you trust a folder or allow a tool: `~/.claude.json` and
  `~/.claude/settings.json` for Claude Code, `~/.codex/config.toml` for Codex, and
  `settings.json` of Gemini CLI, Antigravity CLI and Qwen Code, and `~/.vibe/config.toml` for
  Mistral Vibe. A local project's sandboxes write a copy of
  each, kept per project in the app's state directory, and the app compares the copies
  with this machine's files once a second. Changes on this machine go into the copies.
  Changes in a copy go to this machine's file key by key, so both sides may change other
  keys meanwhile. In `~/.claude.json` only the trust, allowed tools, MCP servers, API key
  answers and the bypass-permissions answer follow the guard; counters, caches and the
  rest come over at once. Each terminal gets a copy of `~/.claude.json` of its own, deleted
  when the terminal closes, and Claude Code's notes of fullscreen starts
  (`fullscreenBootPending`) never leave it or come in: they name process ids, which differ
  in every sandbox, so another sandbox's note made Claude Code fall back to its classic
  renderer. Every change to the other files follows the guard. `ask` shows
  a dialog with the agent, the file and each changed key. A blocked change stays in the
  sandbox's copy and is not asked about again until the app restarts. Codex gets
  `CODEX_HOME` pointing to a directory of its own with the copy and links to the rest of
  `~/.codex`, unless `CODEX_HOME` is set already, and Mistral Vibe gets `VIBE_HOME` the
  same way, as both replace their settings by renaming a new file over them. Antigravity CLI
  does that too but has no such variable, so its sandbox sees a directory of its own in
  place of `~/.gemini/antigravity-cli`, with the copy of `settings.json` and links to the
  rest, which shows through under the app's state directory. So that Claude Code can lock
  `~/.claude.json`, the sandbox sees the home directory as a scratch directory: the
  existing entries are the host's, and new files there vanish when the sandbox ends.
  `cmdterm.open-url` covers links that programs in a sandbox open in your browser, such
  as the page of Claude Code's `/login` or `gh auth login --web`. A sandbox with a
  proxy gets `$BROWSER` set to a shim, and on Linux the shim is also bound over
  `xdg-open`. The shim takes `http` and `https` links only and sends them through the
  sandbox's proxy to the app (`GET http://open.scriptschnell-term.invalid/open?url=LINK`,
  which never leaves the proxy). `ask` shows the link with its host; "Always allow in
  this project" holds for that host. Once the link may open, every port on `localhost`,
  `127.0.0.1` or `::1` it names, itself or in a query value such as an OAuth
  `redirect_uri`, is forwarded from the same port on this machine to the sandbox's
  server on it for 10 minutes. So the browser's redirect back to a login's own server
  reaches it. Then `xdg-open` (`open` on macOS) opens the link. Programs that ignore
  `$BROWSER` and `xdg-open`, such as most on macOS, still print the link instead.
  `cmdterm.git-sign` covers the commits, tags and signed pushes that git in a sandbox
  signs with your GPG or SSH key through the proxy (see git over SSH above). `ask` shows
  the key and the commit's subject or the tag's name. The answer holds for that key and
  kind of object for one minute, so a rebase that signs many commits asks once, and
  "Always allow in this project" holds for the key. A literal SSH key shows as its type,
  the end of the key and its comment.
  `cmdterm.ssh-agent` covers the signatures terminals on a scriptschnell-term server
  ask your SSH agent here for, with `remote.forward_ssh_agent` on: a login with one of
  your keys, as which user, or an `ssh-keygen -Y sign` signature and its namespace.
  `ask` names the key by its comment in your agent. The answer holds for that key for
  one minute.

- `sandbox.change_requests`: `{ "create": "ask", "comment": "ask", "merge": "ask" }`, the
  mode of every forge's guards on pull and merge requests: opening one, commenting on or
  reviewing one, and merging or completing one. Each is `ask` (the default), `allow` or
  `block`. They cover the shipped `github`, `gitlab`, `bitbucket`, `forgejo`, `gitea` and
  `azure-devops` extensions and any extension guard with a `kind`, for requests to the
  forge's account hosts and their subdomains. A mode set for one guard in
  `sandbox.guards` wins. Settings, Extensions, scriptschnell-term edits them under "What
  sandboxes may do to pull and merge requests".

Extensions add hosts, paths, variables, fake credentials and guards on top of these, see
`extensions/README.md`.

### Serving this machine

- `remote.serve`: let other machines open projects here while the app runs.
- `remote.listen`: address and port, default `0.0.0.0:7722`.

The Remote machines page of the settings manages keys; `scriptschnell-term-remote` has the same
commands on the command line.

While the app serves this machine, it also connects to the scriptschnell-term-web servers this
machine is linked to with `scriptschnell-term-remote link`, so their web app reaches it from a
browser or a phone. `crates/cmdterm-web/README.md` covers the web server.

### Projects of other machines

The sidebar can show the projects of trusted remote machines next to this machine's
own. Switching to one of their worktrees then works like switching to a local one: its
terminals and VCS commands run on that machine. Turn it on with the switch on the
machine's row under Remote machines, or by hand:

- `remote.fused`: the machines, as `[{"address": "box:7722"}]`. The app asks each one
  for its projects at startup, when the list changes, when this machine wakes from
  sleep and every five minutes. An ask without an answer within 45 seconds is given
  up. A machine that did not answer is asked again after 15 seconds, then after twice
  as long each time, up to five minutes. Its row under Remote machines says so
  meanwhile.
- `remote.fused[].hidden`: roots of that machine's projects you removed from the
  sidebar. They stay out until you delete them from this list.

Projects that a desktop shares from its app run with that desktop's settings, not with
those of this machine: `default_runtime`, `jj`, `container_engine`, and of `sandbox`
the keys `network`, `restrict_network`, `allowed_hosts`, `writable`, `hidden`,
`pass_env` and `memory_percent`. Change them on that desktop; a change arrives with the
next answer, within five minutes. The Project page names the desktop. A server without the
app, or with one from before, sends no settings, and this machine's apply. `state.json`
keeps the last ones as `machine`.

Sandboxed terminals of such a project run in the sandbox the desktop's app gives its own
terminals. Agents there use the desktop's login, settings and credential files, and its
extensions, guards (`sandbox.guards`, `sandbox.change_requests`) and remembered answers
apply, whatever this machine's say. Only commits and tags are signed here, see below. The
questions of these sandboxes show on
both machines, and the first answer counts. A link opens in the browser of the machine
where you allow it. When the desktop allows links without asking, they open there. The
desktop's app has to run, and both machines need a version that knows this. Older desktops
and desktops on Windows leave the sandbox to the server, as described below.

Such a desktop keeps the project's other settings too:

- Compute environments: agents in the project's terminals use the desktop's, the
  project's and those of its `compute` setting. The desktop connects to them with its own
  keys and network, so a location means what it means there. The ones of this machine do
  not apply, and **Add one of your machines** is missing on the project's page.
- Environment variables: terminals get the ones set on the desktop, sandboxed or not. The
  Project page here shows their names and can set and remove them; the values stay on
  the desktop.
- The Allowed and Blocked pages show and change the desktop's entries.
- Worktrees start where the desktop runs them (`runtime`). A choice made here stays until
  the desktop changes its own.

Your keys still come from this machine. Terminals of such a project that you open here,
in the desktop's sandbox or outside it, sign commits and tags with this machine's keys
while `remote.forward_signing` is on, after asking here under `cmdterm.git-sign`. Off, or
with an older version on the desktop, they use the desktop's keys and its guard. With
several of your devices connected, each is asked and the first answer counts. git takes
`user.signingKey` from its configuration on the desktop, so that key has to be on this
machine too; an ssh key file is looked for at the same place in your home here. Terminals
outside sandboxes and containers also reach your SSH agent while
`remote.forward_ssh_agent` is on; sandboxes get no SSH agent. Both are settings of this
machine.

A change made on the Project page here goes to the desktop. What was set here before,
or under an older version, gives way: compute environments that the desktop does not know
are named in the log, and variables wait in `state.json` or the keyring until the desktop no
longer shares the project. Whether agents may open worktrees without asking and which
settings they may change stays with each machine, since both concern its own app.
`state.json` keeps the names and runtimes as `owner_vars` and `owner_runtimes`.

### Sandboxes on other machines

This is about servers without the app, and about desktops that do not start the sandboxes
of their shared projects themselves (see above).

A remote machine's server runs the proxy of sandboxes there (see Sandboxes above), so
extensions' rules only reach it when the extension is made for servers (`server = true`
in its `manifest.toml`) and you turned it on for that machine. The Project page of a
project on a remote machine lists them with a switch each, and also sets the project's
secrets there, which the server keeps and never sends back.

Such a sandbox hides the `sandbox.hidden` paths in the home and makes the
`sandbox.writable` ones writable, both in the server's home and only where they exist
there. Paths outside your home on this machine are left out, since they mean nothing
on the server. For a project a desktop shares, both lists are that desktop's own, so its
paths outside the home count too. A writable path never uncovers a hidden one or the server's own
directories. The project's own folders from its Project page (`sandbox` in
`state.json`) go to the server as typed, and the server resolves them, see state.json
below.

- `remote.sandbox_extensions`: per machine address, the extensions turned on there, as
  `{"box:7722": ["npm", "cargo"]}`. A machine without an entry gets none.
- `remote.forward_signing`: default `true`. Terminals on a scriptschnell-term server,
  on its own host or in its VMs (`cmdterm://host/path?vm=name`), outside sandboxes
  and containers, and those in the sandboxes of projects a desktop shares, sign commits and tags on this machine, with your GPG or SSH keys,
  after asking under `cmdterm.git-sign`, as sandboxes there do. git there gets
  `gpg.program` and `gpg.ssh.program` set to the proxy bridge through
  `GIT_CONFIG_COUNT`, and `CMDTERM_SIGN_PROXY` names a proxy of your key's own on the
  server, which reaches the app. In a VM, the bridge is the guest agent itself and the
  proxy is reached through a loopback port the guest agent carries over the VM's vsock
  device. While the app is not connected, git waits up to the server's
  `sign_wait_secs`. Turn it off to sign with the server's own keys. Servers from
  before ignore it, and so do VMs whose image has a guest agent from before. It applies
  to terminals started after the change. Settings, Remote machines switches it under
  "Your keys on those machines".
- `remote.forward_ssh_agent`: default `false`. Those terminals get `SSH_AUTH_SOCK`
  naming a filtering agent on the server, which reaches your SSH agent here: `ssh`,
  `git` over SSH and `ssh-keygen -Y sign -U` there use your keys, which never leave
  this machine. The agent lists your keys and makes signatures after asking under
  `cmdterm.ssh-agent`; it refuses to add, remove or lock keys. While the app is not
  connected it lists the keys it last saw, refuses logins at once, and holds
  `ssh-keygen -Y sign` signatures as long as a commit's. It replaces the server's own
  `SSH_AUTH_SOCK` in those terminals. In a VM the socket belongs to the guest agent,
  which carries each connection to the agent on the server. On Windows the app reaches
  the OpenSSH agent's pipe. The same page switches it. Local VMs (`vm://`) get
  neither setting.

A machine shares the repositories in its own `state.json`, the ones its scriptschnell-term
sidebar lists, and only those on the machine itself. A project the machine stops
listing leaves the sidebar, except the one shown right now and those with open
terminals, which leave once these are closed. While the machine does not
answer, its projects stay. Turning the switch off takes them out of the sidebar and
ends their terminals there.

The serving side turns sharing off with "Share this machine's projects" on the same
page, which writes `share_projects` to `server.json`. Keys limited to VMs never see the
list.

That switch and "Offer this machine's shell" are the defaults for every allowed key.
Each key under "Keys allowed to connect" has its own Shell and Projects switches. They
show what the key gets now. Flipping one gives that key its own setting in
`authorized_keys` (`host` or `vm-only`, `projects` or `no-projects`), so one laptop can
get this machine's shell while every other key stays limited to VMs. Sharing projects
with a key that has no shell gives it the shell too. Defaults removes the key's own
settings. A change applies at the key's next login.

### VPN networks

The VPN networks page under Remote machines lists the machines on the Tailscale,
NetBird and Nebula networks this machine is on. It asks `tailscale status --json` and
`netbird status --json`. Nebula has no command that lists peers, so the page shows its
lighthouses, the keys of `static_host_map`, and `/etc/hosts` entries inside its
network. For each peer, SSH opens a project there over SSH and Remote opens it as a
remote machine on port 7722, after you trust its key. Serve listens on this machine's
VPN address only, so only machines on that VPN reach it.

- `vpn.nebula_config`: Nebula's configuration file or directory. Without it the app
  reads the one the running `nebula` was started with, else `/etc/nebula/config.yml`.

The page connects to Tailscale peers by their MagicDNS name when MagicDNS is on, and to
NetBird and Nebula peers by address. Nebula's firewall must let port 22 (SSH) or 7722
(remote machines) in on the peer.

### Agent control socket

- `agent_control`: which terminals get the control socket, through which agents read
  the extensions and change them, suggest settings changes and start worktrees (see
  Control socket below). `local`, the default: terminals on this machine, in its
  sandboxes and devcontainers. `host`: only terminals that run directly on this machine,
  outside sandboxes and devcontainers. `on`: every terminal that can reach it, on this
  machine, in its sandboxes and devcontainers, on SSH hosts, remote machines and VMs.
  `off`: none. The Agents page of the settings has the same switch. A change applies to
  terminals opened afterwards.

### Compute environments

- `compute`: machines agents may use through the control socket (`control compute`,
  see Control socket below), as `[{"name": "gpu", "location": "gpu-box:~/work"}]`. The
  Remote machines page of the settings adds and removes them, and each project's page
  adds its own (`compute` in `state.json`). A project's entry with the same name takes
  the place of the setting's in that project. On both pages **Add one of your machines**
  lists the machines the app knows (paired machines and servers, SSH hosts, the hosts of
  `~/.ssh/config` and VMs) and adds the picked one with its home as the folder. A project
  that another desktop shares uses that desktop's environments instead, see
  `remote.fused` above.
- `compute[].name`: what agents call it: 1 to 64 letters, digits, `-`, `_` and `.`,
  starting with a letter or digit.
- `compute[].location`: where it is, written as a project location: `host:~/dir` or
  `ssh://[user@]host[:port]/dir` for an SSH host (`/~/dir` starts in the home there),
  `cmdterm://machine/~/dir` for a
  remote machine, `vm://name/~/dir` for a VM of this machine, an extension's
  `scheme://target/dir`, or a folder of this machine. Commands start in the folder,
  and relative paths there lead from it.
- `compute[].shell`: `bash`, `pwsh` or `powershell`. Missing, the app finds out on
  first use: a host where `uname` is missing or names Windows (Git's or Cygwin's
  `uname`) gets PowerShell 7 (`pwsh`), else Windows PowerShell (`powershell`); others
  get `bash`, or `sh` where bash is missing. On a Windows host over SSH, a folder is
  written `win-box:/C:/work` or `win-box:~/work`, and copies use Windows' own
  `tar` (Windows 10 version 1803 and later).

An agent can run anything on these machines, as the user the location logs in as, so
add only machines you would hand it. Agents cannot suggest this key.

### Debug browser

The app runs one Chrome or Firefox for all its windows and worktrees, the debug browser.
Ctrl+Shift+P, Debug browser opens a panel on it (the `debug_browser` key action does the
same), and Open URL in debug browser loads a page there. The panel shows the tab an
agent used last and passes your clicks and keys to it. Agents drive the browser through
MCP tools (see Debug browser tools below). It starts when a panel shows it or an agent
first uses it, and stops when the app quits.

- `debug_browser.browser`: `auto`, the default, starts Chrome, Chromium or Edge, in that
  order, else Firefox. It looks on `PATH`, then in `/Applications` on macOS, and on Windows
  under the `App Paths` that installers register and in `%LOCALAPPDATA%`,
  `%ProgramFiles%` and `%ProgramFiles(x86)%`. `chrome` (any of the three) and `firefox`
  pick one.
- `debug_browser.executable`: the browser's program, for one the app does not find.
- `debug_browser.headless`: on by default; the browser has no window and the panels show
  it. Turn it off to get the browser's own window as well.
- `debug_browser.agents`: whose agents may use the tools. `local`, the default: terminals
  on this machine, also in sandboxes and devcontainers. `on` adds SSH hosts, remote
  machines and VMs. `off`: none.

The browser has profiles of its own in `debug-browser/` of the cache directory, never
yours. Chrome and Edge talk to the app over a pipe (`--remote-debugging-pipe`; on Windows
two pipe handles they inherit, named in `--remote-debugging-io-pipes`), so no other
program can drive them. Firefox has no pipe: its WebDriver BiDi port listens on loopback,
where other programs of this machine could reach it while it runs.

The browser runs on this machine, outside every sandbox and container. An agent in a
sandbox, a devcontainer or on another machine cannot open `file:` or browser pages
(`chrome:`, `about:` other than `about:blank`). An agent in a sandbox that may reach only
allowed hosts can open only pages on those hosts, and a sandbox without network none.
Pages that a page loads by itself are not checked. Sessions of a sandboxed agent open
`http://localhost:PORT`, `127.0.0.1` and `[::1]` inside that agent's own sandbox, through the
worktree's port hub, and other hosts through the sandbox's proxy (without TLS interception,
so HTTPS pages show their real certificates; hosts that proxy rules inspect stay refused).
The port hub's proxy takes a random password like the sandbox proxy, which the app gives
Chrome through the DevTools protocol (`Fetch`) and Firefox through WebDriver BiDi, only
when the challenge comes from that proxy. While such a session exists, Chrome hands every
request to the app before it goes out. A
session belongs to the terminal that started it: a sandboxed agent cannot drive another
terminal's session. Exposing a port is needed only for the panels and the host's own programs.
Agents cannot suggest changes to `debug_browser`.

### Idle agents

- `freeze_idle_agents`: minutes, 15 by default, 0 turns it off. An agent that finished its
  turn and sits at its prompt in a terminal that has not been shown for that long is
  stopped (SIGTERM, SIGKILL after five seconds). The terminal keeps showing what it
  showed. When it shows again, the app types the resume command into its shell (see
  `state.json`) and shows the terminal live once the agent's hooks report the resumed
  session, or for Codex, which reports a session only when a turn starts, once its
  screen has been still for a moment. Keys, typed text and pastes in the meantime wait and reach the resumed agent
  in order. Only agents whose hooks named a session id freeze, only in a shell on this
  machine or in its sandbox, and not after you typed at the agent's prompt since its
  turn ended.

  On Linux the app reads `/proc/meminfo` and `/proc/pressure/memory` every five seconds
  and freezes sooner while memory runs out. With less than 20% of memory available and
  falling fast enough to run out within 15 minutes, less than 10% available, or tasks
  stalled on memory for at least 10% of the last ten seconds, idle agents freeze after
  one minute, or after `freeze_idle_agents` if that is shorter. With less than 5%
  available, less than 20% and running out within a minute, or every task stalled for at
  least 10%, they freeze within five seconds. A setting of 0 turns this off too.

"Relaunch idle Claude Code sessions" in the command palette stops every Claude Code that
waits at its prompt, in all projects and worktrees, and resumes its session in the same
terminal, for example after an update or a change to its settings. Sessions that work, ask
something or have a prompt you started typing after the turn ended keep running, and so do
those with running subagents. Shell commands Claude Code left running in the background end
with it. Frozen sessions start again when their terminal shows. The app cannot relaunch
sessions in devcontainers, behind `ssh` or `podman exec` typed into a shell, or started
from a shell on a remote machine, in a VM or on macOS and Windows; the notice counts them.

### CPU modes

- `cpu_mode.local`: how much CPU terminals on this machine may use, also in its sandboxes,
  devcontainers and VMs. `balanced` by default.
- `cpu_mode.remote`: the same for terminals on SSH hosts, remote machines and extensions'
  environments. `off` by default.

| Mode | Cores all terminals of the machine share | Agents in hidden terminals |
| --- | --- | --- |
| `off` | all | as shown ones |
| `balanced` | all but one | nice 10 |
| `quiet` | half, at least one | nice 19 |

Three places switch the modes while terminals run, and the change reaches the terminals
that already run, not only new ones:

- The status bar shows the mode where the active project runs, such as `CPU balanced`.
  A click switches it to the next mode: off, balanced, quiet, then off again.
- Settings (Ctrl+,), Agents page, under CPU: one dropdown for this machine, one for
  other machines.
- The command palette (Ctrl+Shift+P): type "CPU".

`cpu_mode.balanced` and `cpu_mode.quiet` change what those two modes do. Each takes
any of these keys, and a key left out keeps the value in the table above:

- `free_cores`: cores the machine's terminals leave free together.
- `max_percent`: percent of the machine's cores they may use at most, 1 to 100.
- `background_nice`: the nice level of agents in hidden terminals, 0 to 19. 0 leaves
  them at the default weight.
- `performance_cores`: whether shown terminals may use the performance cores, on
  machines that also have efficiency cores. `true` in balanced, `false` in quiet.

The terminals always keep at least one core. For example, this keeps two cores free in
balanced and lets quiet use at most a quarter of the cores:

```json
"cpu_mode": {
  "local": "balanced",
  "remote": "off",
  "balanced": { "free_cores": 2 },
  "quiet": { "max_percent": 25, "background_nice": 15 }
}
```

`off` has no settings: it never caps and never lowers hidden agents.

#### Efficiency and performance cores

On a machine with efficiency and performance cores, such as Intel's hybrid processors
or ARM's big.LITTLE, the modes also pick the cores terminals run on:

- Hidden terminals run on the efficiency cores, in every mode, whatever they run.
- Shown terminals, the panes of the worktree on screen, may use every core in off and
  balanced, and only the efficiency cores in quiet.
- The cores a mode keeps free are performance cores, from the lowest number up. With
  balanced on a 6+8 core Intel, CPU 0 stays free for the rest of the machine, and
  nothing the app's terminals start runs there.

The app asks each machine for its cores once: Intel's `/sys/devices/cpu_atom/cpus`,
else the cores whose `cpu_capacity` is below the highest, and on Windows the cores below
the highest `EfficiencyClass`. Machines whose cores are all alike are left to the
kernel, as are macOS and BSD. On Linux the cores go to the slice
and to each terminal's scope as `AllowedCPUs`. Where the user's systemd has no cpuset
controller, `taskset` moves the scope's processes instead, and without systemd it
moves the terminal's shell and its foreground processes on this machine only.

- `cpu_mode.efficiency_cores`: `true` by default. `false` leaves the cores to the
  kernel and lets every terminal use all of them again.

Where `systemd-run --user` works on the machine (most Linux desktops and servers), every
terminal starts in a systemd scope of its own, whatever the mode, in the slice
`app-scriptschnell_term.slice`. The mode sets the slice's `CPUQuota` to its cores,
counted on that machine, so agents, the builds they start and everything
else in the app's terminals stay within it together, and the other programs of the
machine keep the rest. Scopes share the slice fairly: a terminal that starts 32 compiler
processes gets the same part as one that runs a single agent, when both want more than
they get. An agent in a terminal that is not shown gets the mode's nice level as its
scope's `CPUWeight` and `IOWeight` (nice 10 is weight 11, nice 19 is weight 1, the
default is 100), and the default back when it shows. Unlike a nice level, a weight can
go back up without root. `control run` starts its own scopes in the same slice, so its
`--cpu-quota` applies inside the mode's cap.

A terminal's scope also holds at most 80% of the machine's memory (`MemoryMax`), or
`sandbox.memory_percent` for a terminal in a sandbox, and a quarter of its swap
(`MemorySwapMax`). With systemd 253 or later it keeps running when an OOM killer ends one
of its processes (`OOMPolicy=continue`). So when a build an agent started eats the memory,
the kernel kills that build inside the scope, and the agent goes on; before, systemd-oomd
killed the whole scope, agent included, once swap ran full.

Every five seconds the app also reads this machine's memory and swap (`/proc/meminfo`)
and the scope of every terminal in a sandbox on this machine: what its processes hold that
the kernel cannot drop (`anon` and `shmem` in `memory.stat`, and `memory.swap.current`)
against its limits. From the last minute it estimates when each runs out. When little is
left (under 10%), or it runs out within five minutes and under 25% is left, the agents
that work on a turn get a message in their inbox, which their hooks hand over with their
next tool call: every working agent when the machine runs short, the working agents of a
sandbox when one of its terminals does. The message says how much is left and how soon it
runs out, and asks them to start no new builds, test runs or subagents in parallel and to
run builds and tests through `control run`, which starts each once its estimated memory is
free. Agents at their prompt get
nothing. The same warning comes again after ten minutes at the earliest, a more urgent
one (under 5% left, or gone within a minute) at once. Messages from the app name
`scriptschnell-term` as their sender.

Without systemd, Linux pins each new terminal to the mode's cores with `taskset` when it
starts, so a switch reaches only terminals opened after it, and on this machine the
nice level goes to the terminal's autogroup (`/proc/PID/autogroup`). In a devcontainer
the cap applies inside the container, as `taskset` there, and agents keep their weight.
macOS and BSD run terminals unlimited.

#### Windows

On Windows, job objects do what the slice and scopes do on Linux, also on remote
machines that run Windows (see below). Each terminal starts suspended, joins the
app's job and then a job of its own nested in it, and only then runs, so nothing it
starts gets out.

- The app's job has the mode's cap as a hard CPU rate limit. Each app instance has its
  own, unlike the slice that all instances on a Linux machine share.
- An agent in a hidden terminal runs below normal priority at nice 10 to 14, and at idle
  priority from nice 15, with a shorter scheduling class. Its job puts it back to
  normal when it shows. Where Windows needs a privilege for a job's priority class, the
  app sets the priority of each process in the job, which their children inherit.
- On machines with efficiency cores, the job's affinity does what `AllowedCPUs` does on
  Linux, for the first 64 cores. Machines with more processor groups are capped but not
  placed.
- A Windows sandbox's own job cannot join the app's job, because it limits the
  desktop. The launcher gives it the mode's cap when the terminal starts. A later
  switch, hidden agents and core placement do not reach it.

#### Remote machines

A scriptschnell-term remote machine or VM applies the mode itself: the client passes
the limit with the terminal (`exec --cpu`), and the server starts the terminal under it
as for its own, through systemd on Linux and job objects on Windows. Mode switches and
hidden agents reach it through the channel `cmdterm-remote:cpu`. A server from before
CPU modes starts terminals unlimited. SSH hosts and custom environments run the script
through `sh` on the host, so they need a POSIX shell there.

### Resource estimates

- `estimates.enabled`: `true` by default. `control run` records what each command used
  and estimates the next commands from it, so runs of all agents start once what they
  will likely need is free (see Agents working together). `false` records and
  estimates nothing; then only mutexes, `--reserve-ram` and `--max-ram` make runs wait,
  and estimates a command passes with `--estimate-ram` or `--estimate-cpus` still count.
  The switch is Learn from runs and stagger them on the Agents page.
- `estimates.device`: where the embedding model that compares commands runs: `auto`
  (default) takes a hardware GPU when there is one, through wgpu, and the CPU otherwise;
  `cpu` and `gpu` force one. A GPU that fails falls back to the CPU, which the Agents
  page then says. The model loads with the first run and unloads after five idle
  minutes.

The table lives in `estimates.json` in the state directory (`~/.local/state/scriptschnell-term`
on Linux): per command line, with its secrets removed, the project and the kind of
environment, the number of runs, running averages of the peak memory, the cores kept
busy (CPU time over wall time) and the wall time, the highest peak, and the command's
embedding. It keeps the 2000 commands that ran last. Before a command line is stored or
shown to other agents, the app replaces values that look like secrets with `<secret>`:
`NAME=value` for names such as `*_TOKEN`, `*_KEY`, `*PASSWORD*` or `*SECRET*`, values of
options such as `--token`, `--password` or `-u`, user information and secret parameters
in URLs, `Bearer` and `Authorization:` values, known token formats (GitHub, GitLab,
Slack, npm, PyPI, Hugging Face, AWS, Google, JSON web tokens, private keys) and long
random strings. The Delete recorded runs button on the Agents page empties the table
and deletes the file.

The model is all-MiniLM-L6-v2 (Apache-2.0), which the AppImage and the Windows install
bundle. Without it, as in a build from source, commands are compared by their words.
`SCRIPTSCHNELL_TERM_MODEL_DIR` names a directory with its `model.safetensors` and
`vocab.txt`, which `packaging/models/fetch-model.sh DIR` downloads.

### Default agent

- `default_agent`: the agent the `new_agent` action (New agent tab) starts in a new tab,
  by its program or name: `claude`, `codex`, `opencode`, `pi`, `copilot`, `qwen`,
  `gemini`, `kimi`, `vibe`, `agy`, or the name of an agent an extension registers. Leave
  it out to start the first agent with an integration on the project's machine; without
  one the action opens the new panel list at its agents. The first-start setup and
  Settings, Agents pick it. The keymap presets bind `new_agent` to Ctrl+Shift+A
  (scriptschnell-term, VS Code, Cursor), Ctrl+B A (tmux) and Alt+Shift+A (Windows
  Terminal, Konsole).

### Agent shell

- `agents_use_bash`: on by default, Linux only. A terminal that runs an agent itself, such
  as one an agent launch or a saved layout opens, starts it through `sh`, which sets `SHELL`
  to the first `bash` on the environment's `PATH` instead of the user's shell. Agents run
  their tool commands in `$SHELL` and often expect bash there, not fish or nushell. This
  works wherever the agent runs: on this machine, in sandboxes and devcontainers, on SSH
  hosts, remote machines and VMs. Where `PATH` has no bash, the agent keeps the `SHELL` it
  had. A shell you start an agent from yourself keeps the user's `SHELL`. Set it to `false`
  to keep the user's shell for agents too.
- An agent the app starts itself that is not on the app's `PATH` is looked up on the
  `PATH` of the user's login shell (`$SHELL -l`), then on that of an interactive login
  shell (`$SHELL -l -i`), on every Unix and whatever `agents_use_bash` says. The second
  covers a `~/.bashrc` that returns early when not interactive, before `mise activate`,
  nvm or the line that adds `~/.local/bin`. An app started from the desktop often lacks what a shell
  profile adds, such as `~/.local/bin`, where uv, pipx and npm install Mistral Vibe,
  Kimi Code and other agents. On Windows a program the app's `PATH` lacks is looked
  for in `%USERPROFILE%\.local\bin`, winget's `Links` folder, npm's `%APPDATA%\npm`
  and the folders of the packages winget installed for you, such as Claude Code's. The
  Agents page counts an agent found there as installed before it first ran.

### Shells on Windows

Settings, Shells lists the shells the app finds: Git Bash (`git-bash`), PowerShell 7
(`pwsh`, also the Microsoft Store's), Windows PowerShell 5.1 (`powershell`), the Command
Prompt (`cmd`) and `wsl`. The first-start setup asks for the default shell among them. The
page is missing on other systems, where terminals start `$SHELL`. A tab whose shell
titles it with its program's full path, as ConPTY does, shows the program's name.

- `shell`: the shell new terminals start on this machine and in its sandboxes. An id from
  the list, a program path, or a list of program and arguments, such as
  `["C:\\msys64\\usr\\bin\\zsh.exe", "-l"]`. Leave it out for `%COMSPEC%`. Open terminals
  keep their shell.
- `shells`: more shells the new panel list (the `+` after the tabs) and the palette offer
  as "New shell: NAME", in the same forms. Only local projects that do not run in a
  devcontainer get them. A saved layout reopens such a terminal with the same program.

When Git for Windows is installed, every process the app starts gets
`CLAUDE_CODE_GIT_BASH_PATH` set to its `bin\bash.exe`, which Claude Code needs on
Windows, unless the app has the variable already. A program named `sh` or `bash` that is
not on `PATH` runs Git's `usr\bin\sh.exe` or `usr\bin\bash.exe`.

### Why Windows runs on the host

On Windows, new worktrees run on the host unless you pick a sandbox or a devcontainer,
and the setup does not recommend the sandbox there. Its write-restricted token breaks
too many common tools:

Programs on Git's MSYS runtime, such as Git Bash, `sh` and Git's `less`, cannot start in
the Windows sandbox: its write-restricted token cannot use the shared memory and pipes
the runtime makes for the user. A sandboxed terminal whose shell is one of them starts
the first native shell instead and says so once. The sandbox sets `PAGER=cat` unless
`PAGER` is set, so git prints without a pager; `GIT_PAGER` and `core.pager` still win.
Node.js programs cannot start other programs in the Windows sandbox either. Node gives
each child pipes it creates by name, and the default access list Windows puts on such a
pipe lets only the user write to it, not the sandbox's restricted token, so every start
fails with `EPERM`. Claude Code is such a program: its hooks, shell commands and tools
fail there with "operation not permitted", and the app says so the first time Claude
Code starts in one. Run it on the host or in a devcontainer instead.

A devcontainer isolates a worktree on Windows without these limits.

### Update checks

- `check_updates`: on by default. Ten seconds after start and every 12 hours, the app
  checks every machine a project lives on for agent integrations that an older version
  installed (Settings, Agents) and for newer releases of the agents installed through a
  package manager: Claude Code, Codex, opencode, pi, Copilot CLI, Qwen Code, Gemini CLI
  and Kimi Code installed with `npm install -g`, any agent installed with mise
  (registry names, `npm:` and `pipx:` tools such as `pipx:mistral-vibe`), Mistral Vibe
  installed with `uv tool install` (as its install script does), and the Homebrew
  casks `claude-code`, `codex`, `copilot-cli` and `antigravity-cli` and formulae
  `opencode`, `pi-coding-agent`, `qwen-code`, `gemini-cli`, `kimi-code` and
  `mistral-vibe`, and on Windows the winget packages `Anthropic.ClaudeCode`,
  `OpenAI.Codex`, `Anomaly.OpenCode`, `GitHub.Copilot`, `GitHub.Copilot.Prerelease`,
  `MoonshotAI.KimiCodeCLI`, `MistralAI.MistralVibe` and `Google.AntigravityCLI`. A
  native install, such as Claude Code's or Antigravity CLI's install script, updates
  itself and is not checked. The check runs `npm ls -g`, `npm root -g`,
  `npm view`, `mise ls`, `mise latest`, `uv tool list` (`--outdated`, which older uv
  versions lack, only when an agent is installed), `brew list` and, when an agent is
  installed, `brew outdated --json=v2 --greedy-auto-updates`, `winget --version`, then
  where it answers `winget list --id <id> --exact --source winget` for each package and,
  when one has a newer release, `winget pin list`. A pinned Homebrew formula or winget
  package is left alone. An npm package the user cannot
  write to, such as Gemini CLI installed by pacman into `/usr/lib/node_modules`, is left to
  the package manager that installed it. Results show under the bell in the bottom right corner of
  the sidebar, next to recent status bar notices. Update reinstalls the integration, or
  runs `npm install -g <package>@latest`, `mise upgrade <tool>` (`--bump` for a pinned
  version), `uv tool upgrade <package>` (`uv tool install <package>@latest` for a pinned
  version), `brew upgrade <formula>`, `brew upgrade --cask --greedy <cask>` or
  `winget upgrade --id <id> --exact --source winget --silent`.
  Since the bell updates them, the agents a check found installed through one of these
  package managers on a machine do not check for updates themselves in the terminals the
  app starts there, also in sandboxes and on remote machines: those terminals get
  `DISABLE_AUTOUPDATER=1` (Claude Code), `OPENCODE_DISABLE_AUTOUPDATE=true`,
  `PI_SKIP_VERSION_CHECK=1`, `COPILOT_AUTO_UPDATE=false`,
  `QWEN_CODE_SKIP_UPDATE_CHECK_ONCE=true`, `KIMI_CODE_NO_AUTO_UPDATE=1`,
  `VIBE_ENABLE_UPDATE_CHECKS=false` and `AGY_CLI_DISABLE_AUTO_UPDATE=true` for the
  agents found there. Codex and Gemini CLI only take theirs from their settings files
  (`check_for_update_on_startup`, `general.enableAutoUpdate`) and keep checking.
  Devcontainers get none of these, since the check does not look inside them. The app
  keeps what the last check found in `agent-installs.json` in the cache directory, so
  the terminals a start restores get the variables too. A project's or worktree's own
  environment variables win over them. Turning `check_updates` off sets none. The check also looks for a newer scriptschnell-term release. It asks the
  GitHub releases of `codefionn/scriptschnell-term` first and the mirror
  `https://releases.codefionn.eu/scriptschnell-term` only when GitHub fails. A release
  counts only when its
  manifest's signature checks out against the release key built into the app. The
  Windows installer's copy and an AppImage install it; any other copy, such as one from a
  package manager or `cargo install`, only gets a notification with the release page.
  Installing downloads every file, checks each against its SHA3-256 hash in the manifest,
  and only then replaces the files next to `scriptschnell-term.exe` or the AppImage file;
  the new version runs after a restart. A build without a release key, such as a local
  `cargo build`, never asks. Turn `check_updates` off to stop the checks; the bell then
  shows only notices, and its Check for updates button still checks once.
- `auto_update`: on by default. A check that finds a newer release installs it at once
  and the bell says so. Off, the bell shows the release with an Update button. It changes
  nothing for copies that only get notified.

## state.json

The app writes it after every structural change: projects (with their environment, root,
VCS and forge), the active project and worktree, and per worktree its tabs, panels, extra
environment variables (`env_vars`), where its terminals run and the titles of its last agent sessions
(`agent_titles`, oldest first). A terminal on another machine, in a VM or in a container
gets `env_vars` on the command line of the ssh, `scriptschnell-term-remote` or container engine
process the app starts for it, where other users of this machine can read them with `ps`,
so keep secrets out of them. On Unix the app writes `state.json` and `settings.json` with
mode 0600. `allows_launches` is true for a project whose agents
may create worktrees and start agents through the control socket without asking.
`allowed_settings` lists the `settings.json` keys, as dotted paths such as
`sandbox.allowed_hosts`, that a project's agents may change through the control socket
without asking. A key covers the keys inside it.
`always_allowed` and `always_blocked` hold a project's guarded requests answered for good,
each entry a `guard` id and a `host` (or a keyring secret's label).
`jj` is `true` or `false` for a project that chose for itself whether it reads its jj
repository with `jj`, and missing for one that follows the `jj` setting.
`base` is a project's reference branch, the branch or revision its reviews compare
against when none is named, as the Project page of the settings sets it. Missing, reviews
detect the base: git's `origin/HEAD`, else `origin/main`, `origin/master`, `main`,
`master` or `trunk`; Mercurial's `default`; jj's `trunk()`.
`runtime` is `host`, `devcontainer` or `sandbox` for a project that chose where its
worktrees run on the Project page of the settings, in place of `default_runtime`, and
missing for one that follows it. See "Sandboxes and containers" above.
`compute` holds a project's own compute environments, in the form of the `compute`
setting, which the Project page of the settings edits.
`sandbox` holds a project's own sandbox folders, which the Project page of the settings
edits: `writable` ones its sandboxes may write and `readable` ones they may read, as
`{"writable": ["~/src/shared-lib"], "readable": ["~/.ssh/known_hosts"]}`. A read-only
folder may lie in a path of `sandbox.hidden` and shows through it, and stays read-only
inside a writable one. A folder that contains a hidden path or one of the app's
directories, or lies in one of the app's directories, is skipped. A path is absolute or
starts with `~/`; the Project page refuses others. A project on a scriptschnell-term
remote machine sends its folders to the server, which reads `~/` as its own home
directory and applies the same rules there, with its keys, vault and data directories in
place of the app's; folders missing there are left out. The server does this with the
sandbox's proxy, so its `~/` folders need `sandbox.network` on, and a server without
the sandbox service gets only the absolute ones. A project on an SSH host or a remote VM
uses only its absolute paths, on that machine. The Project page marks folders that do
not apply. Terminals pick changes up when they start. `gui` there is `true` or
`false` for a project that chose whether its sandboxes may open windows, in place of
`sandbox.gui` in `settings.json`, and missing for one that follows it. `sound` works the
same way for `sandbox.sound`. `nested` is `false` for a project whose sandboxes may not
start containers or virtual machines (Containers and VMs on the Project page), and
missing for one that may, the default. A project that may gets `sandbox.engines` as set,
and its bubblewrap sandboxes, here or on the project's machine, get `/dev/kvm`,
`/dev/net/tun`, `/dev/fuse`, `/dev/vhost-net` and `/dev/vhost-vsock` where they exist,
for VMs, rootless containers and fuse-overlayfs. One that may not gets none of those, no
engine and no sidecar, whatever `sandbox.engines` says, and turning it off stops the
project's sidecar. On Linux its local sandboxes also cannot make user namespaces
(bubblewrap's `--disable-userns`, which needs bubblewrap 0.8 or later and one that is
not setuid), so nested sandboxes such as bwrap, rootless podman and Chromium's own
sandbox fail to start there. Sandboxes on other machines keep their user namespaces.
`env_vars` on a project holds per-project environment variables edited on the Project
page of the settings, passed to every newly started terminal of that project's worktrees
(including sandboxed ones, even when a variable's name looks like a credential). Worktree
`env_vars` override project `env_vars` of the same name. When the operating system's
secret storage is available (Secret Service through `secret-tool` on Linux, the login
keychain on macOS, or the Credential Manager on Windows, outside `--config-dir`), only
each variable's `name` is saved in
`state.json` and the values live encrypted in the keyring under service
`scriptschnell-term-project-env`. When no secret storage is reachable, each entry falls
back to keeping its `value` in `state.json` (mode 0600 on Unix). On Linux, local
sandboxes receive these variables through the process environment rather than `bwrap`
command-line arguments.
`task_runs` holds when each extension
task (`term.task`) last ran, per project; delete an entry to make that task due again.
A terminal on a remote machine or a local VM saves the name of its `session`. The shell
keeps running on that machine when the connection drops or the app quits, and the
terminal attaches to it again on the next start (see Sessions in the `scriptschnell-term-remote`
README). When that machine restarted meanwhile, or its server did, the session is gone:
the terminal starts again in its pane, in a new session, and resumes its coding agent.
Closing the terminal ends the session. With the name it saves `control`: the
name of the control socket forwarded to the shell and the shell's token, so the shell
still reaches the socket after the terminal attaches again. Changing where a worktree's
terminals run, or rebuilding its devcontainer, ends their sessions and forgets both.
A terminal with a coding agent open saves the agent and its session id (`agent`, such
as `{"agent": "claude", "session": "3f2a…"}`), from the moment the agent's hooks
(Settings, Agents) report a session start until they report its end. On the next start
the app resumes that session: a shell gets the agent's resume command typed once it
reads commands, after a prompt it marks (OSC 133, as fish does) or once its output paused
(`claude --resume ID`, `codex resume ID`, `copilot --resume ID`,
`qwen --resume ID`, `gemini --resume ID`, `kimi --session ID`, `pi --session ID`,
`cursor-agent --resume ID`, `vibe --resume ID`, `agy --conversation ID`), and a terminal
that runs the agent itself, such as one an agent launched with a prompt, starts it with
those arguments in place of the ones it first started with, so the prompt does not run
again. Without an id the agent starts a new session.
Before it resumes, the app checks where the agent runs that the session still exists:
Claude Code's in `$CLAUDE_CONFIG_DIR/projects` (default `~/.claude/projects`), Codex's in
`$CODEX_HOME/sessions` (default `~/.codex/sessions`), Copilot's in
`~/.copilot/session-state`, Gemini's in `~/.gemini/tmp`, Qwen Code's in `~/.qwen`,
Mistral Vibe's in `$VIBE_HOME/logs/session/unified` (default `~/.vibe/logs/session/unified`)
and Antigravity CLI's in `$ANTIGRAVITY_APP_DATA_DIR/conversations` (default
`~/.gemini/antigravity-cli/conversations`).
When that directory exists but has no trace of the session, the agent starts a new
session instead and gets no prompt to continue. Extension agents name their directory
with `sessions` in `term.agent`. When the directory is missing, and for the other
agents, the app resumes without checking. A terminal that
attaches to a session on a remote machine or a local VM finds its agent still running
and gets nothing typed. opencode reports no session yet.
The entry also notes `"working": true` while the agent is in the middle of a turn: busy,
or asking for a permission or an answer. When the app stopped then, the resumed agent
gets a prompt telling it to continue, typed once its hooks report the resumed session
and its screen has been still for a second. Codex and Antigravity CLI run their
session-start hook only when a turn starts, so they get the prompt once their screen has
been still for a second and a half. An agent whose hooks report nothing within a minute
gets no prompt.
An agent that crashes does not close its pane. When the terminal runs the agent itself and
it exits with a code other than 0, or a signal ends the shell the agent runs in, while
its session is open (its hooks reported no end), the app starts the terminal again in the
same pane on that session, as on the next start: resumed, with the prompt to continue
when it was in the middle of a turn, and a notice in the status bar. A session on a remote
machine or a local VM ends and a new one starts. An agent that crashes again within a
minute of such a restart closes its pane.
When a signal ends a terminal, or an agent reports its end, the saved layout keeps that
terminal as it was for ten more seconds. At a logout or shutdown terminals can get the
signal before the app does, and the next start brings them back.
The Codex integration sets `daemon_auto_start = false` under `[features]` in
`~/.codex/config.toml`, marked with a `# scriptschnell-term` comment, unless the file
sets it already. By default Codex moves sessions into a shared background server, and
hooks that run there have no terminal, so they cannot tell the app which terminal a
session runs in. Turning the integration off removes the line again.
`waiting` lists the projects and sessions on other machines that failed to open
because the machine was offline, refused your key or is not trusted yet, each with its
`address`, the `input` location, `global` and `temporary` when they apply, and the
last `error`. The rail shows them under the projects; the app checks their machines
every 20 seconds and opens each once its machine lets you in, then drops it here.
Edit it only while the app is closed.
Forgetting a project in the palette is the safer way to remove one.

### Sessions

A local session is a project opened temporarily, with "Open project temporarily…" in
the palette or `--temporary` on the command line. It works like any project until the
app quits, but never reaches `state.json`. Opening the same project for good keeps it.

A global session is a folder without a repository, by default a machine's home
directory, for work on the machine itself: dotfiles, installed tools, system settings.
Open one with "New global session…" or `--global`. It takes a folder, `host:` for the
home on an SSH host, or any location the project input takes. Session on a machine's row
under Remote machines opens one in that machine's home (`cmdterm://host:port/~`); the
machine has to allow your key its shell. Its terminals run on the
host, since a sandbox may only write the worktree; "Run terminals in a sandbox" in the palette
changes that like for any worktree. Each machine and folder has one global session.

Both start temporary, marked `temporary` in the rail. "Keep session NAME" in the palette
saves it from then on; "Close session NAME" closes it and ends its terminals. A kept
global session is saved without a `vcs` key.

## Command line

```sh
scriptschnell-term [LOCATIONS...] [--temporary] [--global [LOCATION]] [--config-dir DIR]
                   [--serve [ADDR]] [--font-size PX] [--width W --height H]
scriptschnell-term --config-dir DIR --screenshot shot.png [--dump-a11y tree.json]
                   [--palette TEXT] [--project-prompt LOCATION] [--settings SECTION]
                   [--setup STAGE] [--settle-ms MS]
                   LOCATIONS...
scriptschnell-term fix [--agent PROGRAM] [--config-dir DIR]
```

`fix` starts a coding agent instead of the app, to repair a configuration that keeps the
app from starting or working. The agent runs on this machine, unsandboxed, in the
configuration directory. The app types a prompt into it that names `settings.json`,
`state.json`, your `extensions/`, the logs and this reference, but does not send it: add
what broke and press Enter. If the agent opens with a question first, such as Claude Code
asking whether to trust the folder, the prompt is typed again after you answer it.
`--agent` takes the agent's program (`claude`, `codex`, `opencode`, `pi`, `copilot`,
`qwen`, `gemini`, `kimi`, `vibe`, `agy`). Without it the app picks the first agent on `PATH`
whose integration is turned on in Settings, Agents, else the first one set up on this
machine, else the first one on `PATH`. On Windows the prompt is printed for you to paste.
A project folder named `fix` needs a path such as `./fix`.

One app runs per configuration. A second start with the same directories (the same
`--config-dir`, or none) opens no window: it hands its `LOCATIONS`, `--temporary` and
`--global` to the running app, which opens them and raises its window, and exits. Its
other options, such as `--serve` or `--font-size`, are dropped. A relative path that
exists is made absolute first. If the running app does not answer within a few seconds,
the second start exits with an error instead of starting anyway. `--screenshot` runs
beside a running app. Starts with another `--config-dir` are separate apps. On Linux this
needs `$XDG_RUNTIME_DIR`; without it every start runs its own app, as before.

Locations are a local path, `host:/path`, `ssh://[user@]host[:port]/path`,
`cmdterm://host[:port]/path[?vm=name]` for a machine that runs `scriptschnell-term-remote serve`
(`cmdterm://gate,host/path` reaches `host` through the machine `gate`),
`vm://name/path` for a local VM, `scheme://target/path` for an environment an extension
registers with `term.environment` (such as `k8s://pod/path` from the shipped
`kubernetes` extension or `coder://workspace/path` from `coder`), or a repository URL to clone.
`tailscale://[user@]peer[:port]/path`, `netbird://…` and `nebula://…` open a project on
a VPN peer over SSH; the app finds the peer's address when it adds the project and
stores that address. `?remote` opens the peer as a remote machine instead, and
`?vm=name` one of its VMs.

On `cmdterm://` connections the app asks for lossless compression of terminal
and command output. Older servers still work. Both ends need this version
for compression. The app groups bursts of terminal output for up to 32 ms
and sends the next output after a keystroke right away.

On SSH connections the app passes `-o Compression=yes` to SSH, including
when a background command opens the shared connection first. This takes
precedence over `~/.ssh/config`. An explicit `-o Compression=no` in the
SSH target's `options` takes precedence over the app's default. An existing
shared connection keeps its compression setting until it closes.

It also passes `-o ServerAliveInterval=15` and `-o ServerAliveCountMax=4`, so a
connection that died while this machine slept or changed networks ends after about a
minute and the next command opens a new one. Both take precedence over
`~/.ssh/config` too, and the target's `options` over them. Terminals on a plain SSH host
end with their connection; those on a remote machine go on.

## Environment variables

- `SCRIPTSCHNELL_TERM_CONFIG_DIR`: one directory for everything, as `--config-dir`.
- `SCRIPTSCHNELL_TERM_SSH_PROGRAM`: run this program instead of `ssh`, such as a wrapper
  around `tsh ssh`.
- `SCRIPTSCHNELL_TERM_MODEL_DIR`: the directory of the embedding model for resource
  estimates, with `model.safetensors` and `vocab.txt` (see Resource estimates).
- `GITLAB_TOKEN`, `AZURE_DEVOPS_EXT_PAT`, `FORGEJO_TOKEN`: show change requests and CI
  status of those forges in the rail.
- `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY`: the proxy for the app's own
  requests (forges, `term.http`, blocklists, updates). A `NO_PROXY` entry such as
  `example.com`, `.example.com` or `*.example.com` covers the domain and its subdomains,
  as in curl. CIDR ranges are ignored. A desktop proxy setting that names a server wins
  over these variables: manual mode in GNOME and the desktops that share its settings
  (Cinnamon, Budgie, Pantheon, MATE, Unity), a manual proxy in KDE Plasma, and the
  manual proxy in Windows' settings, with its exceptions as `NO_PROXY`. When the desktop
  proxy is off or uses a PAC script, the variables apply. The app reads the setting again
  at most every 10 seconds.
- Telemetry: `OTEL_*`, `CLAUDE_CODE_OTEL_*` and `CLAUDE_CODE_ENABLE_TELEMETRY`, such as
  `OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_METRICS_EXPORTER`, so agents like Claude Code
  report where you tell them to. Local terminals and sandboxes inherit them, and
  devcontainers get them set, unless their `remoteEnv` sets the same name. The hosts of
  `OTEL_EXPORTER_OTLP_ENDPOINT` and its `_TRACES_`, `_METRICS_` and `_LOGS_` variants
  join `sandbox.allowed_hosts`. A collector on `localhost` stays out of reach of
  sandboxes without the host's network and of containers; point the endpoint at an
  address they can reach.
- Trusted CAs: `SSL_CERT_FILE`, `SSL_CERT_DIR`, `CURL_CA_BUNDLE`, `REQUESTS_CA_BUNDLE`,
  `NODE_EXTRA_CA_CERTS`, `GIT_SSL_CAINFO`, `CARGO_HTTP_CAINFO` and `DENO_CERT`, such as a
  company's TLS inspection CA. Sandboxes inherit them and may read the files and
  directories they name, even under hidden paths (not in the app's directories). With
  `sandbox.intercept_tls`, the proxy trusts the certificates in them for its own
  connections and adds them to the bundle it hands sandboxes, so a CA from
  `NODE_EXTRA_CA_CERTS` still counts when the sandbox's variable points to that bundle.
  `SSL_CERT_FILE` and `SSL_CERT_DIR` replace the system store for the proxy, as they do
  for OpenSSL. A devcontainer gets the certificates in its trust store (this needs root
  or passwordless `sudo` in it; the container log says when it fails) and in
  `/tmp/.cmdterm-host-ca.pem`. Its `NODE_EXTRA_CA_CERTS` points to that file, and each
  other variable of the list that you set points to the container's bundle.

The older `CMDTERM_` names of the first two still work.

Every terminal the app starts gets these, also on other machines:

- `SCRIPTSCHNELL_TERM=1`: the shell runs in a scriptschnell-term terminal. Agents use it to
  tell whether they run inside the app.
- `SCRIPTSCHNELL_TERM_SOCKET`: the control socket's path as this terminal sees it. Only
  set where the terminal reaches the socket.
- `SCRIPTSCHNELL_TERM_TOKEN`: this terminal's secret for the control socket. It changes
  with every terminal and stops working when the terminal closes. A terminal in a
  session on a remote machine or a local VM keeps its token and socket path when it
  attaches to the session again after a restart, so the shell that kept running still
  reaches the socket. `state.json` saves both with the session's name.
- `SCRIPTSCHNELL_TERM_TMP`: a temporary directory for agents that keeps its files across
  terminals, sandboxes and restarts, unlike `/tmp`, which each sandbox gets empty. One per
  project, shared by its worktrees: `agent-tmp/<id>` in the app's cache directory, where
  `<id>` is the project's name with a hash of its machine and root, the id
  `term.project_store` uses. Sandboxes may write it. Only set for local projects, on the
  host and in sandboxes, not in devcontainers or on other machines. Nothing cleans it up
  until you forget the project, which deletes it.
- `TERM_PROGRAM=scriptschnell-term` and `TERM_PROGRAM_VERSION`: the terminal's name and
  version, the same it answers an XTVERSION query (`CSI > q`) with.
- `COLORTERM=truecolor`, `FORCE_HYPERLINK=1` and `CLAUDE_CODE_FORCE_STRIKETHROUGH=1`: the
  terminal draws 24-bit color, OSC 8 links and strikethrough. Programs that check for
  these by terminal name would otherwise not know the name.

Local terminals do not inherit the variables of the terminal the app was started from,
such as `KITTY_WINDOW_ID`, `WEZTERM_PANE`, `VTE_VERSION` or `TMUX`, so programs do not
take them for that terminal.

## Control socket

The app listens on a Unix socket in `$XDG_RUNTIME_DIR/scriptschnell-term/` (else `run/`
in the state directory), a directory only your user can open. On Windows, which has
Unix sockets since Windows 10 version 1803, it is in
`%LOCALAPPDATA%\scriptschnell-term\run\`, in your profile, which only you, SYSTEM and
administrators can open. Agents use it to
list, read and change the extensions of the running app, to look up what their sandbox
lets through and suggest a settings change, such as one more allowed host, and to create
a worktree in their project with agents started in it. Reads need only the token.
Every change waits until you allow it in a dialog that names the terminal it comes from,
lists the files it writes or removes and the permissions its `manifest.toml` asks for.
On Allow the app writes the files into `extensions/<name>/` and reloads the extensions.
The permissions still need your grant on the Extensions page, as for any extension.
A new worktree or agent start waits for you the same way: the dialog names the branch or
worktree and shows each agent's full command line. On Allow the app creates the worktree
next to the main one (as Ctrl+Shift+P, New worktree does), switches to it and opens one
terminal per agent there, in the worktree's runtime.
A settings suggestion shows the agent's reason and each key it changes, before and after.
On Allow the app changes `settings.json` as the settings overlay would, and the change
applies at once. Agents cannot suggest `agent_control`, `extension_permissions`,
`remote`, `debug_browser` or `compute`. For an agent in a project the dialog also has "Allow in
this session" and "Always allow in this project". Both let the project's agents change
the suggestion's keys again without a dialog: the first until the app quits, the second
for good, saved in `state.json` (`allowed_settings`). A later suggestion applies at once
when every key it changes is allowed this way, and the bell notes it. Settings,
Extensions, scriptschnell-term lists the keys allowed for good under "Always allowed",
where Remove takes one back. Agents can read the settings (`control settings KEY...`)
and search the keys this file documents (`control settings-search WORDS`) without
asking.

When the sandbox proxy refuses a host, its 403 says so and names the `control allow-host`
command, and the app remembers the last 32 refused hosts for `GET /v1/sandbox`. The
`scriptschnell-term-sandbox` skill, which the Agents page installs next to
`configure-scriptschnell-term`, tells agents how to read that report and what to suggest.

Terminals on other machines reach the same socket through a forward, so a change made
there lands in this machine's extensions, the ones the app runs:

| Terminal | How it reaches the socket |
| --- | --- |
| This machine | Directly |
| A sandbox here | The socket is bound into the sandbox (bubblewrap) or allowed (Seatbelt) |
| An SSH host, also sandboxed there | `ssh -R` on the terminal's own connection, to `/tmp/scriptschnell-term-<random>.sock`, mode 0600; the shell removes it when it exits |
| A remote machine or VM | The relay of `scriptschnell-term-remote exec --forward`, over the connection both machines' keys authenticate, to the same kind of path |
| A devcontainer of this machine's engine | The socket's directory is mounted at `/run/scriptschnell-term` when the container is created. Rebuild an older container to get it. The container's user must be yours (rootless podman, or `--userns=keep-id`, which the app adds) or root |
| A devcontainer on another machine, a Windows sandbox | Not reached. `SCRIPTSCHNELL_TERM=1` is still set |

The forward listens only for the user the terminal runs as, and each terminal's token
works only while that terminal is open. Before the first terminal on an SSH host gets the
forward, the app checks once per run, with a throwaway forward over the shared
connection, whether the host's `sshd` allows it (`AllowStreamLocalForwarding`). Hosts
that refuse get no forward, so ssh prints no warning and keeps sharing its connection. A
terminal that opens while the check still runs (it waits up to two seconds) goes without
the socket. A remote machine whose `scriptschnell-term-remote` is older than the relay runs the
terminal without it. While this machine is not connected to a remote machine, the socket
there refuses every request at once; it works again when the connection is back, also in
sandboxes.

The integrations on the Agents settings page install a client at
`~/.local/share/cmdterm/control` (it needs `curl`). `control help` lists its commands;
`control push NAME DIR` uploads a directory as an extension and waits for your answer;
`control sandbox` prints the sandbox report; `control allow-host pypi.org 'pip needs it'`
suggests a host. `control spawn` starts coding agents in new tabs, each with an optional
first prompt: `control spawn codex --prompt 'review this'` in the asking terminal's
worktree, `control spawn --new-worktree feature/x --prompt 'fix the test' claude` in a new
worktree of its project, and `control spawn --worktree feature/x codex` in an existing
one. `--from REV` starts a new branch at REV, and `control spawn --detach --from v2.1
claude` checks out a revision without a branch. `--project api` starts them in another
project of the app, named by its name, its main worktree's root or its id; without
`--worktree` or `--new-worktree`, it opens the worktree that project shows.
`control worktree BRANCH AGENT...` and `control agents AGENT...` are the older names of
the two forms and post the same requests.

`control compute` uses the compute environments (see "Compute environments" above)
without asking: adding one is your consent. `control compute` lists the ones the
terminal's project may use, `control compute ls gpu src` lists a folder there,
`control compute exec gpu -- 'make -j16 test'` runs a command there and exits with its
status (`--timeout`, default 600 seconds, up to 7200; `--json` for stdout, stderr and
status as JSON; the answer keeps the last MiB of each; closing the connection stops the
command), `control compute push gpu
./data runs --exclude '*.tmp'` copies a file or folder of the terminal into `runs`
there, keeping its name, and `control compute pull gpu runs/out .` copies one back.
`--replace` removes what the destination holds under that name first. The terminal's
side of a copy runs as a command of the terminal's own environment: in a sandbox it
reads and writes only what the sandbox lets it, and in a devcontainer it sees the
container's files. The API is `GET /v1/compute`, `GET /v1/compute/NAME/files?path=`,
`POST /v1/compute/NAME/exec` (`{"command": "...", "cwd": "...", "timeout": 600}`; with
`?format=text` the body is the output and `X-Exit-Code` the status; `command` may also be
a list of words, which run as they are) and `POST
/v1/compute/NAME/push` or `/pull` (`{"from": "...", "to": "...", "exclude": [],
"replace": false}`).

The agent hooks tell the terminal their state with OSC 1337 SetUserVar, written to the
terminal. A hook that finds no terminal, as Claude Code's hooks on Windows, where Git's
`sh` gets pipes and no console it knows as a terminal, sends the same value to
`PUT /v1/uservars/cmdterm_agent` (or `cmdterm_session`, or `cmdterm_subagent`) instead,
with the value as the body. Other names get 404. `cmdterm_subagent` is `start:ID`,
`busy:ID` or `stop:ID` for a subagent, such as one of Claude Code's background agents
or workflows: while one runs, the terminal counts as busy after the turn ended, so the
app neither freezes the agent nor types messages into it.

The dialog for these two asks has Deny and Allow, plus two answers that cover every later
ask from the same project. "Allow in this session" holds until the app quits. "Always
allow in this project" is saved in `state.json` (`allows_launches`). Settings, Project,
Allowed has the switch for it, and Settings, Extensions, scriptschnell-term lists it under
"Always allowed", where Remove takes it back.
Neither covers an ask to start agents in another project: that dialog says so and
offers only Deny and Allow. The app shows that project first and creates the worktree
once its repository loaded.

### Debug browser tools

`POST /v1/mcp` takes one MCP message (JSON-RPC 2.0), or a batch, and answers with one
line of JSON; a notification gets `202` and no body. The app keeps no state per
connection. The integrations on the Agents page install
`~/.local/share/cmdterm/browser-mcp`, which turns this into an MCP server on stdio, and
register it as `scriptschnell-term-browser` with Claude Code (`~/.claude.json`), Codex
(`~/.codex/config.toml`), opencode (`~/.config/opencode/opencode.json`), Copilot CLI
(`~/.copilot/mcp-config.json`), Qwen Code (`~/.qwen/settings.json`), Gemini CLI
(`~/.gemini/settings.json`), Antigravity CLI (`~/.gemini/config/mcp_config.json`), Kimi
Code (`~/.kimi-code/mcp.json`) and Mistral Vibe (`~/.vibe/config.toml`). On Windows the
entry starts Git's `sh.exe` by its full path, since Windows has no `sh`. pi has no MCP support. Gemini CLI with
`security.enableEnvironmentVariableRedaction` on hides `SCRIPTSCHNELL_TERM_TOKEN` from
the server and from hooks, so neither reaches the app. Outside a scriptschnell-term terminal the server offers no tools.

The tools follow Playwright's MCP server. `browser_session_new` starts a session, an
isolated browser context with its own cookies, storage and tabs, and returns its id.
Every other tool takes that id as `session`, so agents can pass a session on to each
other. `browser_sessions` lists them, `browser_session_close` closes one; a restart of
the browser ends them all.

| Tool | Does |
| --- | --- |
| `browser_navigate`, `browser_navigate_back`, `browser_navigate_forward` | Loads a page and returns a snapshot |
| `browser_snapshot` | The page as an accessibility tree, with a `ref` per element |
| `browser_click`, `browser_hover`, `browser_type`, `browser_select_option` | Act on an element by `ref`, with real mouse and key events |
| `browser_press_key` | A key or chord such as `Enter` or `Control+a` |
| `browser_evaluate` | Runs a JavaScript function in the page, with the element when given a `ref` |
| `browser_take_screenshot` | A PNG of the viewport |
| `browser_console_messages` | The tab's console messages and errors |
| `browser_wait_for` | Waits for text to appear or go, or for some seconds |
| `browser_resize` | Fixes the viewport of the session's tabs; otherwise a shown tab takes the panel's size |
| `browser_tabs` | Lists, opens, selects and closes the session's tabs |

Dialogs (`alert`, `confirm`) are accepted and show up among the console messages.

### Change requests

Agents read the pull or merge request of a worktree's branch from the app's own forge
checks, the ones behind the rail's Agents tab, so they never ask the forge or its CLI
themselves. It works with every forge an extension registers (`term.forge`).

| Tool | HTTP | Does |
| --- | --- | --- |
| `change_request` | `GET /v1/change-request` | The change request as the checks last saw it |
| `change_request_wait` | `GET /v1/change-request?wait=SECONDS` | Waits until it changes, then answers the same |

The MCP server above lists both before the extensions' tools, and `GET /v1/tools` and
`POST /v1/tools/<name>` reach them too. `control change-request` prints one, and
`control change-request --wait` waits (exit 1 on timeout). Arguments, as JSON for the
tools and as query parameters over HTTP:

- `worktree`: a worktree of the terminal's project by path, branch or folder name. It
  defaults to the terminal's own worktree.
- `full`: `true` (`1` over HTTP) adds `page`, the change request page of the explore
  panel as Markdown, with the review threads placed on the current code.
- `since`: a `revision` from an earlier answer. The wait returns at once when the
  change request changed after it, else when it changes next.
- `timeout` (tool) or `wait` (HTTP): seconds to wait. The tool waits 240 seconds by
  default and 840 at most, under the 900 seconds the MCP server gives an answer. Over
  HTTP the limit is two hours.

An answer has `project`, `worktree`, `branch`, `forge`, `revision` and `state`:
`open`, `merged`, `closed`, `none` (the branch has no change request), `unknown` (not
checked yet), `unsupported` (no forge extension knows the remote) or `no_branch`. With
a change request come `number`, `title` and `url`, and once the app has read its
discussion, `details`: `draft`, `conflicts`, `target`, `author`, `reviews`, `checks`
with their worst state in `checks_state`, `head` (the last push the forge saw),
`comments`, `open_threads` and `last_activity`. A wait adds `changed`. The
`revision` moves only when one of these fields changes.

The regular checks only ask about agents that finished their turn. A worktree an agent
reads or waits on is watched as well, for as long as the wait runs and 15 minutes
after. The app then puts its branch into every check (every three minutes, at most
every 30 seconds per forge), reads its repository's refs with `git ls-remote`, which
no forge counts against its API limits, and asks for its discussion again when the refs
moved, when the change request changed, or 30 minutes after it asked last. Pushes and
merges show within minutes. A comment, a review or a finished CI run without a push
can take up to 30 minutes.

### Extension tools

Extensions with the `agents` permission offer tools of their own (`term.tool`), such as
the `knowledge_*` tools of the shipped `knowledge` extension. `GET /v1/tools` lists them
with their JSON schemas; `POST /v1/tools/<name>` runs one with the JSON object in the body
as its arguments and answers `{"result": ...}`, or `422` with `{"error": ...}` when the
tool refuses. The MCP server above lists them after the browser tools and runs them the
same way. A tool runs on the app's UI thread with the same 500 ms budget as any extension
code, and the app answers within 30 seconds or reports that it is busy. The extension sees
the calling terminal's project with its `project_id`, worktree and environment, and the
agent's id on the agent list. The names `change_request` and `change_request_wait` are the
app's own.

### Agents working together

The socket also tells the agents of all terminals about each other, and none of this asks
you. Each terminal with a token gets a UUID as its id. It belongs to the agent session in
the terminal: the id stays when the app restarts, when a session ends and is resumed, also
in another terminal, and a new session, such as after `/clear`, gets another one. Where the
harness's session id is a UUID, as for Claude Code and Codex, that is the id. An agent
without a session id has a random one, which changes with the terminal. With the Claude Code, Codex, Copilot CLI, Qwen Code, Gemini CLI, Kimi Code and
Antigravity CLI integrations, the session-start hook puts the agent
on the app's list under that id, with the harness's session id next to it where that is
another one, and tells the agent its id. Cursor runs Claude Code's hooks too and joins as `cursor`.
When that join never arrives, say because the hook timed out, the app joins the agent
itself: any terminal whose hooks named an agent session in `cmdterm_session` is put on
the list with the next request any terminal makes to the socket. Mistral Vibe's
integration names its session this way, so Vibe joins too. Codex and Antigravity CLI name no session
before their first prompt; the app lists a new one from the state it reports itself (OSC
7501), under a random id until it names a session; that id keeps working until the
session ends. A session that left the list
stays off until another one starts. Other agents (pi, opencode, a shell script) join with
`control join --agent NAME --id ID --note TEXT`. `control who` lists the agents of every
project with their harness, note, project, worktree, machine, whether they are busy, idle
or wait for you (from the same hook state the rail shows), when they last used the socket
and which locks they hold.

`control send ID TEXT` writes to one agent, by either id, and `control send ID,ID TEXT` to
several; when one of them is unknown, nobody gets the message. `--worktree`, `--project` or
`--all` in place of the ids write to every agent of this worktree, this project or the app.
`--untrusted-file PATH` relays outside content, such as an issue or a web page, which the
recipient sees inside an `<untrusted-...>` block with a random suffix. The hooks deliver
messages as context of the agent's next prompt or tool call, and the Stop hook keeps the
turn going while messages wait. An agent that waits at its prompt, idle after a turn or
just started, runs no hooks, so the app types a short prompt into its terminal that tells
it to read the inbox; it does so at most once every 5 seconds per agent, and never while
the agent asks you something, shows a dialog or waits for a permission. It then types the
prompt once the agent is back at its prompt. Where you typed since the agent's last turn,
it waits until nothing happened in the terminal for a minute, so it does not send your
draft while you write it. `control inbox` and `control wait --timeout SECONDS`
read them without hooks. An inbox keeps the last 256 messages and goes away with the
terminal or `control leave`.

`control run -- COMMAND` asks the app before it starts the command. The app estimates the
memory and cores the command will use from past runs of similar commands (see Resource
estimates) and lets it start once that fits beside the other runs on the machine the
terminal runs on: on this machine, what is free (`MemAvailable`) minus 1 GiB and minus
what the running ones may still grow by up to their estimates, elsewhere the machine's
memory minus the estimates of the running ones; and no more cores than the machine has.
A run always starts when no other runs, and one estimated under 256 MiB and half a core
never waits for room. While it waits it says what it needs and which runs hold the
room. When the command ends, the client reports its exit status and CPU time, the app
adds the wall time and, for terminals on this machine, the peak memory of the command's
processes, which it reads every second from `/proc`, and records the run. A command
that runs inside another `control run` waits for nothing but its mutex. When the app
does not answer, or goes away while the run waits, a run without a mutex starts anyway. `--estimate-ram SIZE` and
`--estimate-cpus N` give the estimate instead of the app; they limit nothing.

`control run --mutex NAME -- COMMAND` also waits until lock `NAME` is free on that
machine, then runs the command and frees the lock when it ends, also when it is
killed. The estimates apply with a mutex too. While it waits it prints what holds the lock, and says so when a command from the
same terminal does, such as one that runs on in the background. A run whose shell was
killed with SIGKILL leaves its `curl` behind; the app sends that request an empty line
every 10 seconds, which ends the orphaned `curl` and frees the lock. `control unlock NAME`
frees the holds this terminal has on `NAME` right away; the commands keep running.
`--max-processes N` lets N commands hold the lock at once. `--reserve-ram SIZE`
waits until SIZE fits next to the reservations of the commands running on that machine,
counted against its memory minus `--keep-free-ram` (1 GiB by default). `--max-ram SIZE`
reserves the same and is also a hard limit. `--cpus 0-3`, `--cpu-quota 200%`,
`--max-tasks N` and `--max-cpu-time SECONDS` limit the command further. On Linux the
client runs it in a `systemd-run --user --scope` with `MemoryMax`, `MemorySwapMax=0`,
`AllowedCPUs`, `CPUQuota` and `TasksMax`. Where that does not work, as in a bubblewrap
sandbox, `--cpus` uses `taskset`, `--max-ram` limits address space with `ulimit -v`, and
`--cpu-quota` and `--max-tasks` fail. On macOS only `--reserve-ram` and `--max-cpu-time`
work. `control locks` lists who holds and waits for what.

`control run --compute ENV -- COMMAND` runs the command on a compute environment instead,
once it fits beside the other runs on that machine, whose memory (a container's limit
where it has one) and cores the app asks for once. Locks, reservations and estimates
count there, together with the runs of terminals on that machine. The estimates come from
runs elsewhere: these runs add nothing to them. It copies no files; use `control compute
push` and `pull`. Several words run as they are, a single one is a line for the shell
there. `--cwd DIR` is the folder to start in and `--timeout SECONDS` ends the command with
status 124 (7200 by default, which is also the most). The output, the last MiB of it, comes
when the command ends. `--max-ram`, `--cpus`, `--cpu-quota`, `--max-tasks` and
`--max-cpu-time` are refused. `control unlock NAME --compute ENV` frees a hold there.
Interrupting the client frees the lock and stops the command, with all its processes on
remote machines and VMs. On an SSH host the app only ends its `ssh`, and on this machine
only the process it started, so what does not notice that may run on.

The API is HTTP/1.1, one request per connection, with `Authorization: Bearer
$SCRIPTSCHNELL_TERM_TOKEN`. Paths under `/v1`:

| Request | Does |
| --- | --- |
| `GET /info` | The app's version, this terminal's project, worktree and environment, the extensions directory |
| `GET /sandbox` | Where this terminal runs (`terminal_runs_in`), the network mode, the effective `allowed_hosts`, what extensions add, the guards and their modes, the sandbox settings, `recently_refused` hosts with their reason, and the keys agents cannot suggest |
| `GET /ports` | The ports servers in this terminal's worktree listen on inside their sandboxes, as `{"ports": [{"port": 3000, "exposed_on": null}]}`. `exposed_on` is the host port, on 127.0.0.1, once exposed. 404 when the worktree's sandboxes share the host's network |
| `POST /ports/PORT/expose` | Forward a host port on 127.0.0.1 to `PORT` while the server keeps running. Optional body `{"host_port": 8080}`; without it the same number, or a free one when that is taken. Returns `{"port": 3000, "exposed_on": 3000}`, 409 when nothing listens on `PORT` or the host port cannot be bound, 400 for a bad body |
| `POST /ports/PORT/unexpose` | Stop exposing `PORT`. Open connections finish. Returns `{"port": 3000, "exposed_on": null}` |
| `GET /host-ports` | The host ports forwarded into this terminal's worktree's sandboxes, as `{"host_ports": [{"host_port": 5432, "port": 5432}]}`, where `port` is the one inside the sandbox. 404 when the worktree's sandboxes share the host's network |
| `POST /host-ports/PORT/expose` | Forward this machine's port `PORT` on 127.0.0.1 to the sandboxes, so a process in one reaches it on the sandbox's own `localhost`. Optional body `{"port": 80}` for a different port inside the sandbox; without it the same number. Returns `{"host_port": 5432, "port": 5432}`, 409 when either port is already taken, 400 for a bad body |
| `POST /host-ports/PORT/unexpose` | Stop forwarding the host's `PORT` into the sandboxes. Open connections finish. Returns `{"host_port": 5432, "port": null}` |
| `GET /settings` | `settings.json` as the app holds it. `?keys=sandbox.allowed_hosts,font_size` answers only those keys, as `{"sandbox.allowed_hosts": [...], "font_size": 14.0}`, with `null` for a key the settings do not have; 400 for a malformed key path |
| `GET /settings/search` | `?q=WORDS` finds settings keys by their name and by what this file says about them, best first, as `{"results": [{"key": "sandbox.allowed_hosts", "value": [...], "section": "Sandboxes and containers", "doc": "...", "locked": false}]}`. Half of the words have to match. `value` is missing for a key the settings do not have, and `locked` is true for keys agents cannot suggest. `&limit=N` (default 10, at most 50) |
| `POST /settings` | Body `{"reason": "...", "set": {"sandbox.intercept_tls": true}, "add": {"sandbox.allowed_hosts": ["pypi.org"]}, "remove": {...}}`, keys as dotted paths into `settings.json`: ask the user and apply. Returns the changed keys' new values, 403 when denied, 400 for a locked key, a missing reason or a result that is no valid `settings.json`. Applies without asking when the user allowed every key it changes for this terminal's project |
| `GET /extensions` | Every extension with `loaded`, `turned_off`, `error`, `permissions`, `missing_permissions` and `shipped` |
| `GET /extensions/NAME` | One extension: its status, files and what this terminal staged |
| `GET /extensions/NAME/files` | Its files, one per line |
| `GET /extensions/NAME/files/PATH` | One file |
| `PUT /extensions/NAME/files/PATH` | Stage the body as `PATH`, up to 1 MiB |
| `DELETE /extensions/NAME/files/PATH` | Stage the removal of `PATH` |
| `GET /extensions/NAME/staged` | What this terminal staged for `NAME` |
| `POST /extensions/NAME/discard` | Drop it |
| `POST /extensions/NAME/apply` | Ask the user; returns `{"applied": true, "extension": {...}}`, or 403 when denied, 408 after ten minutes without an answer, 400 for a `manifest.toml` that does not parse |
| `POST /worktrees` | Body `{"branch": "feature/x", "agents": [...]}` or `{"detach": true, "agents": [...]}`, each with optional `"from"` and `"name"`: ask the user, create a worktree in this terminal's project next to the main one, switch to it and start the agents. `"project"` (a name, a main worktree's root or an id) puts the worktree in another project of the app instead; an unknown one returns 500 with the list of projects. `branch` is checked out when it exists and created at `from` when missing; `detach` checks out `from` without a branch. `from` is a revision: for git a branch, tag, commit or `origin/main`, for Mercurial a revision or revset, of which the first match counts, for jj a revset, of which the newest match counts. It defaults to the main worktree's revision and is refused for a branch that exists. In Mercurial a new branch is a bookmark and a detached worktree has no active bookmark. In jj a new branch is a bookmark on the new workspace's working-copy commit, which sits on `from`. `name` names the directory, `<repo>-NAME`; it defaults to the branch with `-` for `/`, else to `from`. Returns `{"project": NAME, "project_id": ID, "worktree": PATH, "vcs": "git", "mercurial" or "jujutsu", "agents": [...]}` once the worktree exists, 403 when denied, 500 when the VCS fails |
| `POST /agents` | Body `{"worktree": WORKTREE, "agents": [...]}`: ask the user, switch to that worktree of the project (default: this terminal's) and start the agents. `"project"` names another project as for `POST /worktrees`; without `"worktree"` that project's shown worktree opens. `WORKTREE` is an absolute path, the branch checked out there or the directory's name. Returns like `POST /worktrees`, 500 for a worktree the project does not have |
| `GET /agents` | The agents, as a list of `id`, `aux_id`, `agent`, `note`, `joined`, `you`, `state` (`busy`, `idle`, `input`, `permission`, `exited` or `unknown`), `active`, `message`, `project`, `worktree`, `machine`, `environment`, `seen_secs`, `inbox`, `holds`, `waits` and `capabilities` (what the agent can do: `state`, `session`, `resume`, `messages`, `prompt`, `paste`). `?scope=worktree`, `project` or `all` (default), `&worktree=PATH` or `&project=NAME` for another one, `&format=text` for lines. Lists the agents that joined and terminals whose hooks report a state |
| `GET /agents/self` | This terminal's entry |
| `PUT /agents/self` | Body `{"agent": "claude", "id": "SESSION", "note": "..."}`, each optional: join the list or change what it shows. An extension agent without `messages` in its `supports` is refused. `?format=id`, as the session start hooks send it, returns only the given id and takes `"id"` as the harness's session id, which the given id follows |
| `DELETE /agents/self` | Leave the list; the inbox goes with it. `?session=ID`, as the session end hooks send it, leaves only when the agent joined with that id or none, so the end of an old session cannot take a newer one off the list |
| `POST /messages` | Body `{"to": ID, "text": "..."}`, with a list of up to 64 ids as `to` for several agents, or `{"scope": "worktree", "text": "..."}` (`project`, `all`; `worktree` or `project` may name another one), with `"untrusted": "..."` for relayed content. Returns `{"to": [ids]}`, 404 for an unknown agent, 409 for one that has not joined; then nobody gets it |
| `GET /messages` | The inbox, marked read. `?peek=1` leaves it, `wait=SECONDS` (up to 7200) waits for the first message, `format=text`, `hook&event=EVENT` (hook JSON with the messages as `additionalContext`; `shape=flat` puts it at the top level, `shape=text` sends plain text) or `stop` (a Stop hook's block while messages wait). 410 when this terminal's agent has not joined |
| `GET /locks` | Every lock with its machine, capacity, holders and those waiting, each with its `estimate` and the memory its processes hold (`used`) where known; `?format=text` for lines |
| `POST /runs/done` | Body `{"shell": PID, "status": N, "cpu": SECONDS}`: the held run of this terminal whose `control run` shell is `PID` ended. The app records it for the estimates unless the command did not start (126, 127); a status from 128 up counts only its memory. Returns `{"recorded": true}` |
| `POST /locks/NAME` | Body `{"compute": "gpu", "max_processes": 1, "ram": BYTES, "total_ram": BYTES, "keep_free": BYTES, "cpus": N, "shell": PID, "estimate_ram": BYTES, "estimate_cpus": N, "nested": false, "command": "..."}`, each optional: queue for the lock. `compute` names the compute environment the command runs on: the lock is then one of that machine, and the app fills in its `total_ram` and `cpus`. `shell` is the PID of the client's shell, which the app finds the command's processes by. The response streams `waiting N` with a `held by ID for AGE: COMMAND` line per holder it waits for (`ID (this terminal)` for the caller's own), and a `needs about SIZE and N cores (SOURCE), ...` line first when the estimate is what waits, then `granted`, and stays open while the lock is held, with an empty line every 10 seconds without other news; closing the connection frees it, and `released` ends it when the hold went away. 409 when the lock runs with another `max_processes`, 413 when `ram` exceeds what the machine has |
| `DELETE /locks/NAME` | Frees the holds the caller's terminal has on lock `NAME` of its machine; its waiting requests stay. `?compute=ENV` frees those on that compute environment's machine instead. Answers `{"lock": NAME, "freed": N}` |

An agent is `"claude"`, `"codex"`, `"opencode"`, `"pi"`, `"copilot"`, `"qwen"`,
`"gemini"`, `"kimi"`, `"vibe"`, `"agy"` or an extension agent's name, or `{"agent": "claude",
"args": [...], "prompt": "fix the failing test", "via": "args"}` to start it with
arguments or a first prompt. `"prompt"` goes where the agent takes it: in its arguments
(`claude TEXT`, `codex TEXT`, `pi TEXT`, `vibe TEXT`, `copilot -i TEXT`, `qwen -i TEXT`,
`gemini -i TEXT`, `agy -i TEXT`, `opencode --prompt TEXT`, or an extension agent's `prompt`), else typed
once the agent named its session after it started (Kimi Code, and extension agents
with `paste`). `"via": "paste"` types it for every agent that names its session at start:
Claude Code, Copilot CLI, Qwen Code, Gemini CLI, pi and Kimi Code. An agent that takes
the prompt neither way is refused with 400. Up
to 8 agents per request. Extension names are letters, digits, `-` and `_`. Paths are relative, without hidden or `..`
parts. Staging belongs to the terminal and is lost when it closes. An extension that is a
single `NAME.lua` cannot be changed this way; move it to `NAME/init.lua` first.

```sh
curl --unix-socket "$SCRIPTSCHNELL_TERM_SOCKET" \
  -H "Authorization: Bearer $SCRIPTSCHNELL_TERM_TOKEN" \
  -X PUT --data-binary @init.lua http://scriptschnell-term/v1/extensions/hello/files/init.lua
curl --unix-socket "$SCRIPTSCHNELL_TERM_SOCKET" \
  -H "Authorization: Bearer $SCRIPTSCHNELL_TERM_TOKEN" \
  -X POST http://scriptschnell-term/v1/extensions/hello/apply
```

On Windows `SCRIPTSCHNELL_TERM_SOCKET` is a Windows path, such as
`C:\Users\you\AppData\Local\scriptschnell-term\run\control-1234-0.sock`. The curl of Git
for Windows and Windows' own `curl.exe` both take it for `--unix-socket`, and the scripts
the Agents page installs run in Git Bash.
