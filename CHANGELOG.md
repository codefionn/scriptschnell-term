# Changelog

All notable changes to scriptschnell-term are in this file. The format is
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Search the sidebar's Agents tab by task, agent name, session ID, project, branch or
  status. Results include collapsed groups. Press Enter to focus a running agent's
  pane or resume a saved session.
- **Add one of your machines**, under Compute environments on the Remote machines page and
  on each project's settings page, makes a paired machine, server, SSH host or VM a compute
  environment for agents with one pick, without typing its name and location.
- `ssh://host:port/~/dir` locations start in the home folder on that host.
- `control run --compute ENV` runs a build or test on a compute environment and staggers it
  with the other runs on that machine, by estimated memory and cores and with `--mutex`.
  `--cwd` and `--timeout` set the folder there and the longest run, and
  `control unlock NAME --compute ENV` frees a lock there.
- `control send ID,ID TEXT` writes to several agents by id, so an agent can reach the ones
  a message concerns without writing to all of them.
- Screen readers read the text in the app's own text fields by character, word and line,
  follow the caret and the selection there, and can move them.
- On Linux, text selected in one of the app's text fields becomes the primary selection,
  and a middle click in a field pastes it.

### Changed

- The settings of a project that another desktop shares now belong to that desktop. Agents there
  use its compute environments, which it connects to itself, and terminals get the
  environment variables set on it. The Project, Allowed and Blocked pages on your other
  devices show and change that desktop's settings, and worktrees start in the sandbox or
  other runtime it uses. Compute environments, variables and remembered answers set for such a
  project on another device no longer apply; the log names the compute environments. Both
  machines need this version, and desktops on Windows still leave these settings to each
  device.
- Commits and tags in the sandbox of a project that another desktop shares are signed with the
  keys of the machine you opened the terminal on, which also asks you, instead of the
  desktop's. Turn off **Sign commits on this machine** on the Remote machines page to keep
  using the desktop's keys.
- The ids of agents, as `control who` lists them, are UUIDs that belong to the agent's
  session instead of numbers such as `app-3`. An agent keeps its id when the app restarts
  or its session is resumed in another terminal, and gets a new one with a new session, such
  as after `/clear`. For Claude Code and Codex it is their own session id.
- Remote terminals use less data on slow connections. The app and the web client
  group bursts of output and compress logs and repeated screen redraws.
  Output after a keystroke goes out right away.
- Connections to remote machines also compress command output, including background
  Git checks. On SSH hosts the app requests SSH's built-in compression.
- Hidden browser tabs collect terminal output in batches and wait until they are
  visible again to reconnect after a dropped connection. Returning to an idle
  terminal reuses its connection when it still works.
- The web terminal downloads compressed app files and reuses unchanged files
  when it updates its offline cache.
- Choices shown as buttons side by side in the settings, such as All, Warnings and Errors on
  the Logs page or Ask, Block and Allow for guarded requests, are joined into one control.
- Closing a tab or pane no longer asks when the coding agent in it is idle: it finished its
  turn, its session can be resumed, and you have not started typing the next prompt. An
  agent that works, asks something or has a draft still gets the question.
- `control compute exec` stops its command when the client is interrupted, instead of letting
  it run until its timeout.
- The app prefers DirectX 12 on Windows and Vulkan on Linux, with shaders compiled ahead of
  time. Set `WGPU_BACKEND` to pick another backend.

### Fixed

- Terminals on remote machines come back within seconds after your computer wakes from sleep or
  changes networks. The app notices the wake, drops the dead connection and dials again at
  once. Many terminals on one machine no longer wait for each other, a machine with several
  addresses is found without waiting for the dead ones, and each lost connection is announced
  in the terminal, not only the first.
- Keys typed into a terminal whose connection stalled no longer freeze the app.
- Projects on SSH hosts work again about a minute after a connection died during sleep.
  Before, every command to that host could hang for minutes.
- The app no longer crashes with "wgpu error: Out of Memory" when many terminals and
  agents run in sandboxes, also right after a start that brings them back. It ran out of
  open files, not of memory, and now raises its own limit. Programs in terminals keep the
  limit the app was started with.
- Messages reach agents that have no conversation yet. A new Codex or Antigravity CLI is on
  the agent list before its first prompt, and new and resumed agents show as idle there.
- Messages that arrive while an agent starts, shows a dialog or asks you something no longer
  stay unread in its inbox: the app prompts the agent once it is back at its prompt, also
  after Claude Code's reminder that it waits for your input.
- The prompt that tells an agent to read its messages no longer goes into a draft you are
  still typing.
- Opening a project on an SSH host that was added with a port, such as `me@box:2222`, no
  longer looks for a folder of that name on this machine.

- The app no longer crashes on the Remote machines settings page when you type a pairing
  code, a name or an SSH host right after opening the settings, for example to add a
  machine again that was not paired yet. The Keyboard page no longer crashes when you open
  the keymap list after changing a binding, or change an action that has several keys.

- A frame that the system skipped no longer risks leaving outdated content in the next one.

## [0.1.8] - 2026-12-27

### Added

- Closing a tab, a pane or the other tabs asks first when a program still runs there,
  such as a build, an editor or a coding agent, and lists what would end. A shell waiting
  at its prompt closes without a question. Over SSH, on remote machines and in containers,
  where the app cannot see the processes, it asks once you typed into the shell, unless
  the shell marks its prompts (OSC 133).
- `term.context()` tells extensions the `kind` of the project's environment: `local`,
  `ssh`, `remote`, `vm` or `custom`.
- The app takes touch input. A tap clicks, a long press opens the context menu or selects
  a word, a swipe up or down scrolls lists and pages, and tabs, splitters and scrollbars
  can be dragged.
- `scriptschnell-term-remote exec --session NAME --attach` only attaches to a session. It
  exits with 213 when the machine does not have it and starts nothing.

### Changed

- The `claude-code` extension no longer copies `~/.claude` or your login to remote
  machines and SSH hosts, nor into devcontainers there. Claude Code on those machines uses
  their own `~/.claude`. The extension still installs it where it is missing, and still
  copies into devcontainers and VMs on this machine. Its README shows how to bring files
  over with `control compute push`.
- Projects that a desktop shares run with that desktop's default runtime, Jujutsu,
  container engine and sandbox settings, such as the allowed hosts, instead of those of the
  machine that connects to it. Both machines need this version.
- Sandboxed terminals of a project that a desktop shares run in the same sandbox as that
  desktop's own terminals. Agents there use its login instead of asking for a separate one,
  and its extensions, guards and signing keys apply. Questions show on both machines, and
  the first answer counts. Both machines need this version, and the desktop must run Linux
  or macOS.
- `control sandbox` reports the sharing desktop's settings in terminals of its projects,
  and an agent there that suggests a change to one of them is told where to change it.

### Fixed

- Terminals on a remote machine no longer close when that machine or its server restarts.
  They wait for it, then start again in their panes, and coding agents resume their
  session. Terminals of a machine that restarted while the app was closed come back with
  their agent too, where Claude Code was missing before. Both machines need this version.
- Terminals in hidden tabs no longer close with "terminal exited immediately (signal)" while
  the app still asks a remote machine for its sandbox. Their saved session, such as Claude
  Code's, was lost with them.
- Terminals and agents that a logout or shutdown ends shortly before the app stay in the
  saved layout, so the next start opens them again.
- A terminal on a remote machine whose client process is killed attaches to its session
  again instead of closing.
- "copy failed" notices from `~/.claude/settings.json` and `~/.claude/plugins` no longer
  show for sandboxed projects on remote machines.
- Agents in sandboxes on a remote machine reach the app again after the connection
  dropped and came back. Their status, messages, `control` commands and browser tools
  stayed dead until the terminal was restarted. Both machines need this version.
- Programs on a remote machine that print a lot no longer stop for up to half a minute
  when the connection dies.
- Terminals whose connection drops while they attach to a remote machine try again
  instead of closing.
- Changing the settings of a machine that serves from the app no longer ends what its
  clients run there, unless the new settings forbid it.
- Shared projects that their machine stops listing stay in the sidebar while they have
  open terminals, instead of ending what runs in them.
- Remote projects get the server's sandbox proxy for new terminals once the server can
  be reached, also when the app started while it could not.
- `control run` without a mutex starts its command when the app goes away while it waits,
  instead of failing.
- ble.sh and other programs that write to `$XDG_RUNTIME_DIR` or the state directory work
  in sandboxes on a remote machine, which get their own of both as local ones do. The
  server needs this version.
- The Nix flake builds again. It failed in `aws-lc-sys`, which looked for a system
  AWS-LC that the package did not list as a dependency.
- Sandboxed terminals of projects on a remote machine start again when the two machines
  keep their CA certificates in different places, as with the app on NixOS and a server
  on another distribution. They exited at once with "bwrap: Can't mkdir parents for
  /nix/store/...", because the app mounted the proxy's certificates over its own
  machine's paths instead of the server's.
- The tooltip of a focused row no longer covers the context menu opened on it.
- The `claude-code` and `dotfiles` extensions copy files and folders on Windows. They
  did not find the home directory there, nor any folder in it.

### Security

- Sandboxes on a remote machine no longer reach the sockets in the server's
  `$XDG_RUNTIME_DIR`, such as its session bus and SSH and GPG agents.

## [0.1.7] - 2026-12-23

### Added

- Record a scriptschnell-term window as a silent WebM video with
  `schnellui-debug record demo.webm --duration 60s`. Use a build with
  `--features debug-instrumentation` and install FFmpeg with VP9 support.

- Compute environments: other machines agents may use, set up on the Remote machines
  page of the settings for every project (`compute` in `settings.json`) and on a
  project's page for that project (`compute` in `state.json`). Each has a name and a
  location written like a project's (`gpu-box:~/work`, `ssh://host/dir`,
  `cmdterm://machine/~/dir`, `vm://name/~/dir`), and a project's entry replaces the
  setting's of the same name.
- `control compute` lists the compute environments, `control compute ls` lists a
  folder there, `control compute exec` runs a command there and exits with its status,
  and `control compute push` and `pull` copy a file or folder to and from the agent's
  terminal, with `--exclude` and `--replace`. Commands run in bash, or in PowerShell 7
  (`pwsh`, else Windows PowerShell) on a Windows host, which the app detects on first use
  or the entry's `shell` names. The terminal's side of a copy runs in the terminal's own
  sandbox or container, so it reads and writes only what that allows. The control
  socket's `/v1/compute` endpoints do the same, and agents cannot suggest `compute`.

- "Open project…", "Open project temporarily…" and "New global session…" have an
  Environment dropdown above the folder input: this machine (the default), its VMs and
  the machines set up on the Remote machines page, which are your other computers,
  servers and SSH hosts. Machines trusted before and the SSH hosts of your projects are
  put there on the first start. With another machine picked, the field takes the path there and starts in its home,
  and a repository URL clones to that machine first.
- A folder explorer under the folder input lists the folders on the picked machine: a
  click moves into one, Up moves to the folder above, even above the home, and New
  folder creates a folder there and moves into it. A folder that is not there says so.
  On this machine Browse… still opens the system's folder chooser, and the explorer
  stands in where the system has none.

- "Log in to agents…" in the command palette lists this machine, its VMs and the
  trusted remote machines. Picking one opens a temporary global session in that
  machine's home and starts every agent set up there in a tab of its own, so you can
  run each agent's login flow. Without set up agents a notice points to the Agents
  settings page.
- The Remote machines page starts with who you are and your machines: your name, this
  machine's name, and every machine you pair, join or add as an SSH host, each with
  Open, Session, Remove and a switch that shows its projects in the sidebar. "Show a
  pairing code" serves this machine and shows a one-time code for 10 minutes; on the
  other device, "Pair my computer" pairs two of your computers both ways and "Join
  server" gets you an account on a shared server without giving it access back. Servers
  may offer "Log in with single sign-on" instead. Keys, machines trusted by key only and
  allowed keys moved behind "Show advanced".
- Machines have names. A location such as `cmdterm://laptop/~/src` reaches a paired
  machine on any of its addresses and only with the key it was paired with. Your
  computers tell each other about the ones you pair, and one you remove loses its access
  on all of them once they next compare their lists.
- Servers for several people keep an account per person. Every device of an account,
  joined with a pairing code or with single sign-on (OpenID Connect, `login` in
  `server.json`), sees the same projects, and a project you open on a server or on
  another computer of yours is added to that machine's own list.
- The settings of a project on a server or another computer live there and follow it to
  your other devices: where its worktrees run, the review base, Jujutsu, and its
  sandboxes' folders and nested containers. Changes made offline are sent once the
  machine is back. What agents may do without asking stays on each device.
- `scriptschnell-term-remote` has `invite`, `accounts`, `pair`, `login`, `machines` and
  `forget` for the same on machines without the app.
- "Relaunch idle Claude Code sessions" in the command palette stops every Claude Code
  that waits at its prompt, in all projects and worktrees, and resumes its session in
  the same terminal, so it picks up an update or changed settings. Sessions that work,
  ask something or hold a prompt you started typing keep running, and a notice counts the
  idle ones the app cannot reach, such as those in devcontainers.
- Rows of the rail's Agents tab have a context menu. "Mark as done" moves a finished
  agent's session into a collapsed Done group, which the Agents tab's count leaves out,
  until the agent works again; "Mark as not done" takes the mark back. The menu also
  fetches, pulls and pushes the worktree's branch, to each remote by name when there are
  several, like the worktree's menu on the Projects tab. The mark is saved with the
  session in `state.json`.
- Going from the settings search to a page scrolls that page to the first setting the
  search found there and puts it in a band. Clicking the page in the nav, Up and Down
  in the find field and Enter there all do it. The page scrolls once per jump, so it
  stays where you scroll it afterwards, and the band goes away with another page or
  another search.
- Agents read and search the settings through the control socket. `GET /v1/settings`
  (`control settings [KEY...]`) answers `settings.json` or only the keys named, and
  `GET /v1/settings/search?q=` (`control settings-search WORDS`) finds keys by name and
  by what `CONFIGURATION.md` says about them, with each key's value and whether agents
  may suggest it. `control set KEY JSON REASON` suggests one value. The settings dialog
  gains "Allow in this session" and "Always allow in this project": later suggestions
  from that project that change only the allowed keys apply without a dialog. Keys
  allowed for good are saved per project (`allowed_settings` in `state.json`) and
  listed under "Always allowed" on the scriptschnell-term extension page, where Remove
  takes one back.
- Projects choose whether their sandboxes may start containers and virtual machines,
  with the Containers and VMs dropdown on the Project page (`nested` in a project's
  `sandbox` in `state.json`). Allowed by default: bubblewrap sandboxes then also get
  `/dev/kvm`, `/dev/net/tun`, `/dev/fuse`, `/dev/vhost-net` and `/dev/vhost-vsock`
  where they exist, so QEMU, Firecracker and rootless containers can run inside. Not
  allowed, a project's sandboxes get none of these devices, no container engine and no
  sidecar, whatever `sandbox.engines` says, and on Linux they cannot make user
  namespaces (bubblewrap 0.8 or later), so nested sandboxes fail too. Turning it off
  stops the project's sidecar.
- Bubblewrap sandboxes restrict io_uring on Linux 7.0 or later. Programs in them keep
  using it for reads, writes, sockets and timers, but driver commands
  (`IORING_OP_URING_CMD`), zero-copy receive and opcodes newer than Linux 7.1 fail with
  `EACCES`. `scriptschnell-term-proxy-bridge` applies the kernel's task restriction before it
  becomes the sandbox's command, so it holds across `fork` and `exec` and nothing inside
  can lift it. Servers and SSH hosts with this version's bridge restrict their sandboxes
  the same way. Older kernels leave io_uring as it was.
- Programs in sandboxes on Linux can play sound. The Sound switch on the Sandboxing
  page (`sandbox.sound`) and the Sound dropdown on the Project page (`sound` in a
  project's `sandbox` in `state.json`) pass the PipeWire and PulseAudio sockets into
  bubblewrap sandboxes. A project on another machine never gets them. Off by default,
  since the same sockets let a program record from the microphone.
- Only one app runs per configuration. Starting scriptschnell-term again with the same
  directories opens no second window: the new start hands its locations, `--temporary`
  and `--global` to the running app, which opens them and raises its window. If the
  running app does not answer, the new start exits with an error. `--screenshot` and
  starts with another `--config-dir` still run on their own.
- `control spawn` starts coding agents in new tabs, each with an optional first prompt:
  without options in the asking terminal's worktree, with `--new-worktree BRANCH` (or
  `--detach`) in a new worktree of its project, and with `--worktree` in an existing one.
  The agents' session start context, the `configure-scriptschnell-term` skill and
  `control help` now point agents to it for handing off tasks. `control worktree` and
  `control agents` keep working.
- The Sandboxing settings page has a Memory per terminal slider
  (`sandbox.memory_percent`, 10 to 100%, 80% by default): the share of the machine's
  memory each sandboxed terminal may hold before the kernel ends its largest process.
- `control run` learns what commands use and staggers them. Every run, with or without
  `--mutex`, asks the app first. The app estimates the command's memory and cores from
  past runs of similar commands, compared with the all-MiniLM-L6-v2 embedding model on
  the GPU or the CPU, and starts it once that fits beside the other runs of its machine.
  Finished runs record their wall time, CPU time and, on this machine, the peak memory of
  their processes in `estimates.json`, with secrets removed from the command line.
  `--estimate-ram` and `--estimate-cpus` let a caller give its own estimate.
- The Agents settings page has a Resource estimates section: a switch that turns
  learning and staggering off (`estimates.enabled`), where the model runs
  (`estimates.device`: automatic, CPU or GPU), how many commands the table holds, and a
  button that deletes it.
- The AppImage and the Windows install bundle the all-MiniLM-L6-v2 model with its
  licenses: Apache-2.0 for the model and MIT for Microsoft's MiniLM, which it was
  trained from. The Licenses page lists both.
- Agents that work on a turn get a message in their inbox when memory runs short. The app
  reads the machine's memory and swap and every sandboxed terminal's scope every five
  seconds and estimates from the last minute when each runs out. A short machine warns
  every working agent; a short sandbox terminal warns the working agents of that sandbox.
- A worktree with modified or untracked files, or one whose removal git refused, shows
  Force delete worktree in its context menu instead of Remove worktree. The first click
  only arms it: the menu stays open and the item reads Click again to force delete in
  its place, and the second click removes the worktree with its changes. Both removal items are drawn in the attention
  color.
- The command palette has Open worktree folder in file manager for projects on this
  machine. It opens Explorer on Windows, Finder on macOS, and the desktop's file manager
  on Linux.
- On Windows, the update checks look for agents installed with winget: Claude Code,
  Codex, opencode, Copilot CLI (also its prerelease), Kimi Code, Mistral Vibe and
  Antigravity CLI. The bell offers newer releases and runs `winget upgrade` for them,
  and their terminals get the variables that turn off the agents' own update checks.
  A package pinned with `winget pin` is left alone.
- Commands in the command palette and the new panel list say what they do under the
  pointer, beside the list where the window has room. A label cut short shows whole there,
  and a worktree shows its path.

### Changed

- Every terminal's systemd scope holds at most 80% of the memory and a quarter of the
  swap, and with systemd 253 or later keeps running when an OOM killer ends one of its
  processes. A build that eats the memory is now killed inside its terminal instead of
  systemd-oomd killing the whole terminal, agent included, once swap ran full.
- The prompt the app types into a resumed agent that was working now says the session
  stopped because the app closed or the agent ended unexpectedly.
- The context the hooks give agents and the configure skill now send builds and tests
  through `control run -- COMMAND` and call `--mutex` optional; they no longer suggest
  memory or CPU limits. Memory warnings point to `control run` too.
- Lock lists and waiting runs show command lines with their secrets removed.
- A Windows update downloads only the files that changed.
- Links to forges and from sandbox logins open through SchnellUI's platform opener
  instead of a program the app starts: the shell on Windows instead of `explorer`, whose
  exit code said nothing about whether the link opened, and the XDG desktop portal on
  Linux, with `xdg-open` as the fallback.
- HTTPS connections offer the hybrid post-quantum key exchange X25519MLKEM768. The
  app's requests, the sandbox proxy, `scriptschnell-term-remote` and
  `scriptschnell-term-web` now use rustls with aws-lc-rs instead of ring, which
  rustls deprecated because it has no post-quantum algorithms.
- Text fields select and step over words by Unicode's rules, with dictionaries for
  languages written without spaces, on double-click, drag and word navigation. Text
  committed by an input method is one undo step, and edits never split a grapheme
  cluster.

### Fixed

- Hover texts of sidebar rows lie on top of the tab strip and the panels, and the edge of
  the sidebar's list no longer cuts them off.
- Agents that name their session right after they start get the prompt the app types for
  them. On a busy machine the app could miss the name, so an agent resumed in the middle
  of a turn was never told to go on, and a new one never got its first prompt.
- The first commands on a remote machine no longer hang for up to 40 seconds when several
  start at once, as they do when the app starts with projects there.
- Antigravity CLI in a bubblewrap sandbox remembers the folders you trust. It saves
  `settings.json` by renaming a new file over it, and the sandbox's copy was bound over
  the file, which refused the rename with "Failed to save settings". The sandbox now sees
  a directory of its own in place of `~/.gemini/antigravity-cli`, with the copy of
  `settings.json` and links to everything else, and the trust comes over to this machine
  after you allow it, as for the other agents.
- Codex sessions in sandboxes resume after the app restarts. A sandbox gives Codex its
  own `CODEX_HOME`, where `sessions` links to the host's `~/.codex/sessions`. The check
  for whether a saved session still exists did not follow that link, so it never found the
  session and started a new Codex session instead.
- Sandboxed terminals start again when scriptschnell-term itself runs inside a sandbox,
  as when you run a build of it from one of its own terminals. A file the host replaced
  after the outer sandbox started, such as `~/.local/state/lesshst` after every `less`,
  shows there as a mount of a deleted file. bwrap failed on it with "Can't bind mount".
  The app now leaves such files out.
- `gh run view --log` and artifact downloads work in sandboxes limited to allowed
  hosts. The `forge-clis` extension now also allows `*.blob.core.windows.net` next to
  github.com, where GitHub serves Actions logs and artifacts. Requests there get no token.
- Codex with a ChatGPT login starts in sandboxes again. Since Codex 0.177 it asks
  `chatgpt.com` for the account's workspace at start and exits with "workspace routing
  discovery failed" when it cannot reach it. Sandboxes that allow `api.openai.com` now
  also reach `chatgpt.com` and `auth.openai.com`, where Codex sends its requests and
  renews its login, without these being stored in `allowed_hosts`.
- HTTPS keeps working in running sandboxes after the proxy stops inspecting HTTPS for a
  while, for example when extension rules or settings change. The proxy used to delete
  its CA bundle and make a new CA, so terminals that were already open still trusted the
  old one and every intercepted connection failed with a certificate error. It now keeps
  its CA and bundle file until the app exits.
- Agents whose hooks named their session join the agent list even when their own join
  never arrived, such as after a session start hook timed out. Messages to such an agent
  used to fail with "has not joined". Mistral Vibe joins this way too. The end of an old
  session, as after Claude Code's `/clear`, no longer takes the new session off the list.

- An agent that crashes no longer closes its pane. When a terminal's agent exits with a
  code other than 0, or a signal ends the shell it runs in, while its session is open,
  the app starts the terminal again in the same pane on that session and tells the
  agent to continue when it was in the middle of a turn. A second crash within a minute
  closes the pane.

## [0.1.6] - 2026-12-09

### Added

- The shipped `android` extension, on by default, lets sandboxed terminals build
  Android apps. The Android SDK, `~/.android`, Gradle's home and `~/.konan` become
  writable, and Google's Maven, Maven Central, the Gradle plugin portal and JetBrains'
  download hosts are allowed. Sandboxes cannot read `~/.android/adbkey`, and Gradle in
  a sandbox keeps its daemons apart from the host's, so a build never runs in a daemon
  outside the sandbox. `control expose-host 5037` gives a worktree's sandbox the
  host's adb server and its devices.
- Text the sidebar cuts short with an ellipsis shows whole in a tooltip: project,
  worktree and agent titles, an agent's message and the sidebar's notes. A list row
  shows it under the pointer and while it has keyboard focus. Long tooltips wrap.
- The Spruce black color scheme (`spruce-black`) puts Spruce on true black for OLED
  screens. The terminal, sidebar, status bar and dialogs are #000000; only fields and
  hovered and chosen rows sit a step above black.
- Terminals of local projects get `SCRIPTSCHNELL_TERM_TMP`, a temporary directory
  for agents that keeps its files across sandboxes and restarts, unlike `/tmp`. Each
  project has its own, named by a stable hash of its machine and root, in the app's
  cache directory. Sandboxes may write it, and forgetting the project deletes it.
- The command palette has "Add remote machine…", which opens Remote machines
  with the address field focused.
- A remote machine whose projects show in the sidebar says how many it shares,
  or that it shares none yet.
- A project on a scriptschnell-term remote machine can use `~/` folders on its Project
  page: the server reads them as its own home directory, and checks every writable and
  read-only folder there, leaving out missing ones and ones that hold a hidden path or
  its keys and vault. Read-only folders show through hidden paths, as on your machine.
  The page refuses relative paths, and `~/` ones on SSH hosts and VMs, which take
  absolute paths only, and marks saved folders that do not apply.
- The command palette's list scrolls with the mouse wheel and has a scroll bar. The
  wheel moves the view without moving the highlight, the footer's `1–14 of 54` follows
  the view, and the arrow keys bring the highlight back into view.
- Commits and tags signed in sandboxes on a scriptschnell-term server are signed on
  your machine, with your GPG or SSH keys, agents and security key, after the app asks
  under `cmdterm.git-sign`. The server sends each signature to the app instead of
  signing with its own keys. While your machine is offline, git waits up to
  `sign_wait_secs` in `server.json` (ten minutes by default), and the app signs once
  it connects again: its connection to the server's questions now reconnects by
  itself. Servers with only older apps connected sign as before.
- Terminals on a scriptschnell-term server's own host, outside sandboxes, sign commits
  and tags on your machine too (`remote.forward_signing`, on by default).
- Terminals on a scriptschnell-term server can use your SSH agent with
  `remote.forward_ssh_agent`: a filtering agent on the server lists your keys and asks
  under the new `cmdterm.ssh-agent` guard before each login or signature, naming the
  key and the user or namespace. It never adds, removes or hands out keys. While your
  machine is offline it lists the keys it last saw and refuses logins at once.
- Terminals in VMs on a scriptschnell-term server (`cmdterm://host/path?vm=name`) sign
  commits and tags on your machine and use your SSH agent too, through the VM's vsock
  device. VMs whose image has an older guest agent sign with their own keys as before;
  rebuild the image to get it.
- Settings, Remote machines has switches for signing on this machine and for your SSH
  agent on those machines, under "Your keys on those machines".
- Settings, Remote machines checks every trusted machine when it opens and says in
  its row whether it is connected, offline and why, does not allow your key yet, or
  shows another key than the one you trusted. The row then offers what fixes it:
  Check again for an offline machine, Copy key and the steps to allow it for a
  refused one, and Forget with both fingerprints for a changed key.
- The command palette has "Open project on remote machine ADDRESS…" and "Global
  session on remote machine ADDRESS" for every trusted machine.
- The Open project input lists the folders on the other machine for a `cmdterm://`
  location, filtered by what you type after the last `/`. A click puts one into the
  field. Hidden folders show once you type a `.`. Above them it names the folder and
  the machine, and says why when it cannot list them, with Trust… for a machine not
  trusted yet, or that a folder has none. The folder chooser button hides for such
  locations, since it only sees yours.
- A project or global session that fails to open because its machine is offline,
  refuses your key or is not trusted yet stays in the sidebar with the reason, also
  across restarts (`waiting` in `state.json`). The app checks the machine every 20
  seconds and opens it once the machine lets you in. A click tries at once, and Stop
  waiting in its menu drops it. With nothing else open, the main area lists them
  with Try again, Remote machines and Stop waiting. Remote machines lists machines
  your projects are on that are not trusted, with Trust… to fetch and compare their
  key.
- Session on a trusted machine's row under Remote machines opens a temporary global
  session in that machine's home directory, without typing its `cmdterm://` location.
- Agents can start worktrees and agents in another of the app's projects:
  `control worktree` and `control agents` take `--project NAME` (a name, main worktree
  root or id), and `POST /v1/worktrees` and `/v1/agents` take `"project"`. The dialog
  always asks for these, even in a project that allowed its own launches, and the app
  shows that project and waits for its repository to load before it creates the
  worktree. An unknown project fails at once with the list of projects.
- Programs in sandboxes can open windows when `sandbox.gui` is on (Windows on the
  Sandboxing page), or for one project with Windows on its Project page. On Linux,
  bubblewrap gets the Wayland socket, the local X11 display's socket with its
  authority file, and the GPU (`/dev/dri`, `/dev/nvidia*`); on macOS, Seatbelt lets
  the sandbox reach the window server; on Windows, the launcher runs commands on your
  desktop. Off by default, and never for projects on other machines.

- The update check now finds newer Mistral Vibe releases installed with
  `uv tool install`, which its install script uses, or with mise's pipx backend
  (`pipx:mistral-vibe`). Update runs `uv tool upgrade mistral-vibe` (`uv tool install
  mistral-vibe@latest` for a pinned version) or `mise upgrade pipx:mistral-vibe`.
- The update check now finds newer releases of agents installed with Homebrew: the
  `claude-code`, `codex`, `copilot-cli` and `antigravity-cli` casks and the
  `opencode`, `pi-coding-agent`, `qwen-code`, `gemini-cli`, `kimi-code` and
  `mistral-vibe` formulae, on every machine a project lives on. Update runs
  `brew upgrade`. Pinned formulae are left alone.
- Releases publish `scriptschnell-term-remote` as an OCI image for linux/amd64 and
  linux/arm64 on ghcr.io, quay.io and docker.io. It runs `serve` as an unprivileged
  user with keys and `server.json` under `/home/cmdterm`, and carries git, curl for
  the agents' control helper, and bubblewrap. Each release attaches the image's digest in
  `oci-image.json`, signed with the release's GPG key, and
  `packaging/oci/verify-image.sh` checks it.
- `scriptschnell-term-remote operator` runs remote machines in Kubernetes: for every
  `RemoteMachine` resource it keeps a server pod, a volume for its home directory, a
  Service and a host key, and shows the key's fingerprint and the address in the
  resource's status. `nodeSelector`, `tolerations`, `affinity`, `architectures`,
  `runtimeClassName` and `priorityClassName` pick the nodes. Releases attach
  `kubernetes.yaml` with the CRD and the operator.
- Remote machines connect through each other: `cmdterm://gate,box/path` and
  `exec --target gate,box` reach `box` through `gate`, which passes on only the
  encrypted connection. `"allow_jump": false` in `server.json` turns it off.
- `scriptschnell-term-remote serve --server-dir DIR` reads the host key,
  `authorized_keys` and `server.json` from DIR, such as a mounted Kubernetes Secret.
- Sandboxes on a scriptschnell-term remote machine with a restricted network now get a
  filtering proxy that the server runs, with the allowed hosts, guards, blocklists,
  logins and secrets of the app's settings. Guarded requests such as pushes ask in
  the app as on this machine. Before, they had no proxy and kept the server's whole
  network. Servers without this keep the old behavior, and the app says so once.
- Agents can log in inside a sandbox on a remote machine without it ever holding a
  real token: the server's proxy keeps the tokens of Claude Code, Codex, Gemini CLI
  and Qwen Code logins, and of agents whose extension names a `sandbox.login`, in the
  server's vault, and gives the sandbox fakes. A JWT's fake keeps its claims. Login
  files such as `~/.codex/auth.json` show sandboxes a copy with fakes.
- Projects on a remote machine have secrets the server keeps: the Project page sets
  and deletes them, with the hosts they go to and an optional variable, and never
  shows a value again. Sandboxes there get fakes that the server's proxy swaps.
- Extensions whose `manifest.toml` says `server = true` can give their sandbox rules
  and secrets to a remote machine's proxy. The Project page of a project there turns
  them on per machine (`remote.sandbox_extensions`).
- The shipped `blocklist`, `cargo`, `forge-clis`, `git-credentials`, `npm`, `nuget`,
  `pypi` and `toolchains` extensions are made for servers and can be turned on per
  remote machine. Their logins reach the server's vault, and sandboxes there get the
  same fakes as here. The proxies of running remote sandboxes get changed rules, such
  as a renewed login, without a restart.
- Sandboxes on a remote machine's proxy hide the same home paths as here, such as
  `~/.ssh`, `~/.aws` and `~/.git-credentials`, plus the extensions' hidden paths, and
  get the settings' and the extensions' writable home directories in the server's home.
- A remote server keeps its vault on another server with `"vault": {"remote":
  "store:7722"}` in `server.json`. The store authorizes its key with
  `scriptschnell-term-remote authorize --storage`, which allows nothing but storing and
  reading that server's own entries. The Kubernetes operator keeps each machine's
  vault key in its host key Secret.
- Programs in sandboxes can open windows when `sandbox.gui` is on (Windows on the
  Sandboxing page), or for one project with Windows on its Project page. On Linux,
  bubblewrap gets the Wayland socket, the local X11 display's socket with its
  authority file, and the GPU (`/dev/dri`, `/dev/nvidia*`); on macOS, Seatbelt lets
  the sandbox reach the window server; on Windows, the launcher runs commands on your
  desktop. Off by default, and never for projects on other machines.
- The Agents tab keeps agent sessions that left nothing to merge, with no commit
  and no uncommitted change, in a collapsed "Empty sessions" group instead of under
  "Finished, not merged". This covers ended earlier sessions too.
- Each agent session remembers whether its commits reached the main branch, merged
  through its change request, merged into `main` or pushed there (`merged` and
  `work` in its `agent_sessions` record in `state.json`). Earlier sessions say
  "merged" once they did, also after the branch moved on or went away.

### Changed

- A worktree with several agents of which some finished says how many in its pill,
  such as "1/3 done", instead of "done".
- Agent titles and messages in the sidebar are cut to the row's width instead of to
  a fixed number of characters.
- Errors from remote machines say what fixes them, in English and German, without
  the operating system's error text. A machine that is not trusted yet opens Remote
  machines and checks its key. A machine that refuses your key keeps the location you
  typed, and the machine's row offers Try again, which opens it once it allows the
  key. An offline project's note in the sidebar names the reason, such as "nothing
  answers on its port".
- Settings, Remote machines lists the machines you connect to before the keys you
  use there, then "Connections to this machine". Every fingerprint shows in full in
  one grouped format, and allowed keys whose comments are the same add a short id to
  tell them apart.
- Worktrees of a project on an offline remote machine keep their branch names,
  which `state.json` now records per worktree (`branch`), instead of showing
  "(detached)".
- Tab titles longer than 56 characters are cut, so one long title no longer pushes
  the other tabs into the overflow menu.
- The status bar's notice has its whole text in its tooltip and accessible name. The
  tab strip and the sidebar's Projects and Agents tabs have accessible names.
- The reconnect line of a remote terminal is shorter and in the app's language, such
  as `[host:7722: nothing answers on its port; reconnecting…]`. A terminal whose
  machine is not trusted or changed its key no longer reconnects every few seconds:
  it waits until you trust the machine in Remote machines, and a refused one tries
  once a minute, so it does not use up the attempts the server allows.
- Notifications about a remote machine name it in their title and have a button that
  opens Remote machines. A newer one about the same machine replaces the older.
- Forget on a trusted machine's row and Remove on an allowed key ask for a second
  click. Forgetting a machine whose key changed fetches its new key right away, to
  compare and trust.
- The settings window grows taller on tall screens.
- `scriptschnell-term-remote keygen`, `serve`, `authorize` and `trust` print
  fingerprints in blocks of four, as the app shows them, and `trust --fingerprint`
  takes that form too. Allowed keys with the same comment show the first blocks of
  their fingerprint to tell them apart.
- A remote project's settings say "on the server" for its secrets and extensions
  instead of "this machine", which elsewhere means yours.
- The clone dialog for a repository URL starts on the target, folder and VM name of
  the last clone, kept in `state.json` as `last_clone`. Before the first clone it
  starts on the first trusted remote machine, else on this machine.
- The Open project input names `cmdterm://` and `vm://` locations in its prompt.
- Agents the bell updates no longer check for updates or update themselves in the
  app's terminals, also in sandboxes and on remote machines. Once a check found an
  agent installed on a machine through npm, mise, uv or Homebrew, terminals there get
  the variable that turns off its own updater, such as `DISABLE_AUTOUPDATER=1` for
  Claude Code or `VIBE_ENABLE_UPDATE_CHECKS=false` for Mistral Vibe, so updates come
  from the bell instead of failing in a sandbox. Native installs keep updating
  themselves, and Codex and Gemini CLI, which have no such variable, still check.
- The app now lays out text with parley 0.13. The build with Servo browser panels
  moved to its own workspace, `crates/cmdterm-browser`, and stays on parley 0.11,
  because Servo 0.8 needs an older ICU. Build it with
  `cargo build --release --manifest-path crates/cmdterm-browser/Cargo.toml`
  instead of `--features browser`.

### Fixed

- Worktrees and agents in the sidebar no longer flicker between working and finished
  while Claude Code works. Its progress bar ended and restarted many times a turn, and
  each end counted as idle; while an agent reports its state through its hooks, the
  progress bar no longer changes it.
- Claude Code no longer counts as idle while its background agents or a workflow
  still run after its turn ended. Its terminal stays busy until the last subagent
  stops, so the app no longer freezes it while hidden or types other agents'
  messages into it. The app marks the Claude Code integration as outdated until you
  update it, which installs the new `SubagentStart` and `SubagentStop` hooks.
- Extensions no longer run their jobs against a remote machine that is offline,
  which filled the notifications with failed copies. They run once the machine
  connects. The `claude-code` extension no longer announces its copy every time a
  project opens, only when you run its command.
- A scriptschnell-term server no longer logs a protocol error each time the app
  fetches its key to trust it.
- A remote machine whose key changed or that refuses your key no longer also
  reports that its sandboxes have no proxy.
- A server that turns an address away after too many attempts now says so, with
  the seconds until it lets the address try again: the client and the app call the
  machine busy instead of reporting "server hello has the wrong size" or "offline".
  The app waits that long before it checks again, disables Try again, Check again
  and Trust… meanwhile, keeps a refused or changed key it knows of on the machine's
  row, and the server logs the first refusal of each minute.
- The status bar's machine item says what is wrong with the machine, such as
  "offline" or "key changed", in the sidebar's words.
- Remote machines explains how to add a server without the app
  (`scriptschnell-term-remote serve` and `authorize`) while no machine is trusted.
- Sandboxes on SSH hosts with another processor architecture than the app's, such as
  an arm64 host reached from the x86_64 AppImage, now get the proxy bridge that keeps
  them from the host's abstract Unix sockets. The AppImage and both variants of the
  remote server's OCI image carry static bridges for x86_64 and aarch64
  (`scriptschnell-term-proxy-bridge-x86_64`, `-aarch64`), which also run on hosts whose C
  library is too old for the app's own build, and the copy goes to the host as
  `scriptschnell-term-proxy-bridge` for the architecture its `uname -m` names.
- The app no longer crashes right after it starts when the window is resized before
  the GPU takes over drawing, as on Hyprland, which tiles a window once it maps.
  The panic read "range end index ... out of range for slice" in schnellui's
  `render_soft/surface.rs`.
- Clearing the log on Windows now empties the log file too, so the cleared entries
  no longer come back at the next start.
- Windows servers now refuse a `cmdterm-remote:cpu` share or scope request with the
  wrong number of arguments or a core list holding anything but digits, commas and
  dashes, as Linux servers already did.
- `gh` in sandboxes no longer fails with `401 Bad credentials` after the extensions
  reload, such as when you allow a settings change an agent suggested. A reload now
  keeps the secrets of every extension that loads again with the `secrets` permission,
  so the proxy still swaps the fakes sandboxes hold, and the `forge-clis` extension
  asks `gh auth token` again right away instead of at the next worktree switch.
- The debug browser and its MCP tools now work on Windows. The app finds Chrome,
  Chromium and Edge in their install folders and under the `App Paths` installers
  register, not only on `PATH`, and talks to them over two pipe handles they inherit
  (`--remote-debugging-io-pipes`), so no port opens. Before, every tool failed with
  `found neither Chrome, Chromium nor Firefox`, and naming the browser in
  `debug_browser.executable` did not help either. Edge is also tried on Linux and
  macOS when neither Chrome nor Chromium is installed.

## [0.1.5] - 2026-11-29

### Added

- Antigravity CLI sessions in a panel resume after the app restarts and join the
  control socket's agent list: the Antigravity CLI integration now installs
  `SessionStart`, `PreInvocation` and `Stop` hooks under `"scriptschnell-term"` in
  `~/.gemini/config/hooks.json` that name the active `conversationId` in
  `cmdterm_session`, inject terminal context and deliver multi-agent messages, while
  OSC 7501 `state=clear` ends the session on exit. A saved panel starts
  `agy --conversation ID` again after checking the conversation still exists in
  `$ANTIGRAVITY_APP_DATA_DIR/conversations` (default
  `~/.gemini/antigravity-cli/conversations`).
- Mistral Vibe sessions in a panel resume after the app restarts: the Vibe
  integration now installs `session_start`/`session_end` hooks in
  `~/.vibe/hooks.toml` that name the session in `cmdterm_session`, and a saved
  panel starts `vibe --resume ID` again, after checking the session still exists
  in `$VIBE_HOME/logs/session/unified` (default `~/.vibe/logs/session/unified`).
- Reverse port exposure for Linux bubblewrap sandboxes: `control expose-host
  HOST_PORT [PORT]` (control socket `POST /v1/host-ports/PORT/expose`,
  `GET /v1/host-ports`, `POST /v1/host-ports/PORT/unexpose`) forwards one of the
  host's `127.0.0.1` ports onto the sandbox's own `localhost`, so a process in the
  sandbox reaches a host service as if it ran there.
- The `third-party-extensions` Cargo feature of `cmdterm`, on by default. A build
  without it (`--no-default-features`) loads only the shipped extensions, as shipped:
  it skips your own `extensions/`, including changed copies of shipped extensions, and
  the control socket answers extension changes from agents with 403.
- `scriptschnell-term-release check-signed UNSIGNED SIGNED` checks that a Windows program
  signed outside the release workflow is the unsigned program with only an Authenticode
  signature added.
- Release AppImages carry a GPG signature from the key
  `BC070532FE313455FAFDDFA4D826169BC45EC7A9` in their `.sha256_sig` section, the way
  `appimagetool --sign` embeds one, so AppImageUpdate's `validate` and AppImageLauncher
  can check them. `packaging/linux/sign-appimage.sh` signs an AppImage with a local gpg
  key, also one on a security key, and `packaging/linux/verify-appimage.sh` checks one
  against `packaging/linux/appimage-signing-key.asc`. `check-signed` also accepts an
  AppImage and its signed copy.
- A Nix flake for Linux: `nix run` and `nix profile install` build the app with
  `scriptschnell-term-remote`, `scriptschnell-term-web` and
  `scriptschnell-term-proxy-bridge`, `overlays.default` adds `pkgs.scriptschnell-term`,
  and `nix develop` opens a shell with the pinned toolchain and what the tests need.
  The package has no Servo browser panels.
- The app reports that it started once its first frame is on screen: it sends
  `READY=1` to systemd, so it can run as a user service of `Type=notify`, and it
  passes the launcher's startup token to the compositor, which focuses the new window
  and ends the launch feedback. The Linux `.desktop` file sets `StartupNotify=true`
  so launchers send that token.
- A Logs page under Settings, About. It lists the app's errors, warnings and notices
  from this start and earlier ones, newest first. It searches them, filters them by
  level, shows a whole entry when you click it, copies one entry or every listed one, and
  clears the log. The app keeps them in `scriptschnell-term.log` in the logs directory,
  with older entries in `scriptschnell-term.log.1` once the file passes 1 MiB. Panics,
  extension failures, failed VCS operations, failed agent updates and failed settings
  actions all land there. `--settings logs` opens the page for a screenshot.
- git in local Linux and macOS sandboxes with the proxy signs commits, tags and pushes
  with your GPG or SSH key, a security key included, and checks signatures. It runs
  `scriptschnell-term-proxy-bridge` as `gpg` and `ssh-keygen`, and the proxy runs your
  own `gpg` or `ssh-keygen` on this machine, so the keys and agents stay out of the
  sandbox and PIN and touch prompts show on this machine. Signing asks under the new
  `cmdterm.git-sign` guard, once per key within a minute; verifying never asks.

### Changed

- Terminals in sandboxes and devcontainers on this machine now get the control socket
  by default: `agent_control` defaults to `local` instead of `host`. Coding agents
  there join the agent bus, report their state to the sidebar and can use the `control`
  CLI and the debug browser. A `settings.json` that already names `"host"` keeps it;
  pick "Enabled for this machine and its sandboxes" on the Agents page to switch.
- The helper programs are named after the app: `cmdterm-remote` is now
  `scriptschnell-term-remote`, `cmdterm-web` is `scriptschnell-term-web`,
  `cmdterm-proxy-bridge` is `scriptschnell-term-proxy-bridge`, `cmdterm-sandbox.exe`
  is `scriptschnell-term-sandbox.exe` and `cmdterm-release` is
  `scriptschnell-term-release`. Scripts and service files that start them by the old
  names need the new ones. The crates keep their `cmdterm-*` names, and channel
  programs, AppContainer profiles, data directories and the `--cmdterm-proxy-bridge`
  flag stay as they were, so older remote machines and existing sandboxes keep working.
  The Windows installer removes the old `cmdterm-sandbox.exe`.
- The Windows programs and the installer of each release are signed with a Certum code
  signing certificate, so Windows names Fionn Langhans as their publisher. The
  uninstaller inside the installer is not signed yet.
- Programs the app starts no longer inherit `XDG_ACTIVATION_TOKEN`,
  `DESKTOP_STARTUP_ID` and `NOTIFY_SOCKET`, which the launcher and systemd meant for
  the app's own window and readiness.

### Fixed

- Ctrl+Shift+C and Ctrl+Shift+V copy and paste in terminals again on Wayland
  compositors that report a held Shift only after the next key: the window now
  tracks the Shift keys itself, as it already did for Ctrl, so the chords no longer
  reach the shell as Ctrl+C and Ctrl+V.
- Antigravity CLI's Google login works in sandboxes again: the default allowed hosts
  now include `oauth2.googleapis.com`, where the CLI exchanges and refreshes its OAuth
  token, so the login no longer fails with a 403 from the sandbox's proxy.
- Antigravity CLI's eligibility check works in sandboxes again: the default allowed
  hosts now include `daily-cloudcode-pa.googleapis.com`, where the CLI calls
  `loadCodeAssist`, so it no longer fails with "Eligibility check failed" and a 403
  from the sandbox's proxy.
- Google logins in sandboxes can read the account again: the default allowed hosts
  now include `www.googleapis.com`, where agents call `oauth2/v2/userinfo` to resolve
  the logged-in user, so that call no longer fails with a 403 from the sandbox's
  proxy.
- Claude Code in bubblewrap sandboxes no longer starts with its classic renderer and the
  notice that its fullscreen renderer "didn't finish starting last time", which happened
  when two Claude Code sessions started close together, such as the agents the app
  resumes at start. It took another sandbox's note of a starting session, saved under a
  process id of that sandbox, for a failed start. Each terminal in a sandbox now gets
  its own copy of `~/.claude.json`, and these notes (`fullscreenBootPending`) no
  longer pass between the copies and this machine's file.
- The Licenses page under Settings, About no longer comes out empty when a build runs
  with a registry cache that lacks some dev dependency, as after a plain `cargo build`.
  The build script now asks `cargo metadata` online when the offline graph is incomplete.
- `scriptschnell-term-remote` keeps the resume offset of a session it forwards when the
  open request names no session, instead of dropping it on re-encoding.
- Claude Code, Mistral Vibe and other agents start again when the app runs from the
  desktop, as an AppImage does, and the agent's directory is only added to `PATH` by an
  interactive shell, such as `mise activate` in a `~/.bashrc` that returns early when
  not interactive. The agent terminal exited at once with "not found". The app now also
  asks an interactive login shell for its `PATH` and ignores what its rc files print.
- ble.sh loads in sandboxed bash shells instead of failing with "XDG_STATE_HOME
  doesn't have a proper permission". Each project's sandbox now writes a state
  directory of its own, through which the host's `~/.local/state` shows read-only.
- Agents and other commands with a CPU limit start again on systemd 254 and later.
  `systemd-run` replaced `${...}` in their command lines, so the script that looks up
  an agent on the login shell's `PATH` lost its result and the terminal exited with
  "exec: claude: not found". The app now passes `--expand-environment=no` where
  `systemd-run` knows it.

### Security

- A diff shown in the explore or discussion panel can no longer crash the app: the
  diff parser panicked on an empty line inside an open hunk, reachable from untrusted
  repository and forge content.
- Browser builds pull patched dependency versions: `url` 2.5.9 (stack overflow in
  `Url::origin()` on nested `blob:` URLs), `cookie` 0.18.3 and `libz-sys` 1.1.33.
- Output a program prints can no longer type into the shell through an XTGETTCAP
  query (`DCS + q`). The terminal echoed the requested name unchecked in its reply,
  newlines and control bytes included, so `cat` on a crafted file, a git log or a
  `curl` response could run a command. The reply now echoes a name only when it is
  hex digits, as the request format requires, and otherwise leaves it out.
- Hardened other terminal, paste and remote output paths against control-byte and
  escape-sequence injection: `cmdterm-vt` now validates OSC 52 selection replies,
  strips control characters from `XTVERSION` replies and rejects control characters
  in OSC 7 and OSC 1337 directory reports; `scriptschnell-term fix` and pasted image
  paths strip control characters before typing into a terminal; `scriptschnell-term-remote`
  strips control characters from error and link messages it prints to the terminal;
  and `scriptschnell-term-web` waits for saved scrollback to finish parsing before
  opening a live terminal socket.
- Links opened in the system browser now require `http` or `https` URLs without
  control characters, and URL authority parsing rejects backslashes so
  `https://evil.com\@trusted.com/` cannot bypass sandbox host allowlists or approval
  prompts.
- Hardened sandbox proxy, keyring, VCS, CPU-limit and extension-script handling
  against injection and credential leakage: the sandbox HTTP proxy rejects requests
  combining `Content-Length` and `Transfer-Encoding`, obfuscated `Transfer-Encoding`
  values and non-token header names; macOS keychain storage rejects line breaks and
  NUL in every field; git, Mercurial, `tar` and `control` commands guard positional
  arguments and validate commit hashes, remote names, CPU quotas and server CPU
  arguments; Windows batch command lines reject line breaks and escape `%` in the
  script path; and the shipped `npm` and `git-credentials` extensions replace
  unscoped npm tokens and username-only git credentials with proxy fakes instead of
  copying them raw into sandboxes.

## [0.1.4] - 2026-11-24

### Fixed

- The update check finds a new release while the codefionn.eu mirror still serves an
  older one. It used to take the mirror's release and ask GitHub only when the mirror
  failed, so the Windows installer's copy and AppImages saw no update until the mirror
  caught up. It now asks GitHub first, for the manifest and for each file, and the
  mirror only when GitHub fails.

## [0.1.3] - 2026-11-23

### Added

- The Project page of the settings picks where the project's worktrees run: on the
  host, in the devcontainer or in a sandbox, in place of the default from Sandboxing.
  The choice moves the worktrees the project knows, each where it fits: a devcontainer
  only where the worktree has a `devcontainer.json`, the others take the default.
  Worktrees opened later take it too. The project keeps it in `state.json`
  (`runtime`).
- Settings, Project has two new pages, Allowed and Blocked, that list the guarded
  requests the active project answered for good, such as a `git push` to a host or a
  keyring secret. Remove takes an entry back, "Block instead" and "Allow instead" move
  it to the other page, and a form adds one for a guard and a host. The switch that lets
  agents open worktrees without asking moved to the Allowed page.
- The approval dialog offers "Always block in this project". The project keeps the
  answer in `state.json` (`always_blocked`), and later requests for that guard and host
  are refused without a question.
- Programs in a sandbox with a proxy open links in your browser outside it, after you
  allow it under the new `cmdterm.open-url` guard. `$BROWSER` points to a shim, which
  on Linux also stands in for `xdg-open`, and the shim sends `http` and `https` links
  through the proxy to the app. A localhost port the link names, such as an OAuth
  `redirect_uri`, is forwarded from this machine into the sandbox for 10 minutes, so
  logins like Claude Code's `/login` and `gh auth login --web` complete from a sandbox.
- The agent integration works on Windows. The control socket is an AF_UNIX socket in
  `%LOCALAPPDATA%\scriptschnell-term\run`, so agents in the app's terminals join the
  agent list, message each other, take turns on locks, run `control` commands and
  reach the debug browser's MCP server. Hooks that cannot write to their terminal, as
  Claude Code's on Windows, report the agent's state through the new
  `PUT /v1/uservars/NAME` endpoint instead.
- The first time Claude Code starts in a Windows sandbox, a notice says that it cannot
  start programs there, so its hooks, shell commands and tools fail with "operation not
  permitted" (`EPERM`). Node.js names the pipes it gives a child, and Windows lets only
  the user, not the sandbox's restricted token, write to such a pipe.
- A default agent and a New agent tab action (`new_agent`) that starts it in a new tab.
  The presets bind it to Ctrl+Shift+A (scriptschnell-term, VS Code, Cursor), Ctrl+B A
  (tmux) and Alt+Shift+A (Windows Terminal, Konsole), and the palette lists it. The
  first-start setup and Settings, Agents pick the agent (`default_agent`); without a
  choice it starts the first agent set up on the project's machine.
- On Windows the first-start setup asks for the shell new terminals start, among the
  shells the app found.
- Settings has an About group with two pages. Changelog shows the running version and
  what changed in each release. Licenses shows the app's MIT and Apache 2.0 licenses and
  every third-party crate built into the app with its version and license; clicking a
  row shows its license text. `--screenshot` takes `--settings changelog` and
  `--settings licenses`.

### Changed

- On Windows, worktrees run on the host by default instead of in a sandbox, and the
  setup and the runtime settings say why the sandbox is not recommended there: Claude
  Code and other Node.js programs cannot start programs in it, and Git Bash cannot start
  in it at all. A devcontainer still isolates a worktree. Worktrees saved in a sandbox
  before this change run on the host too; pick the sandbox again to keep one there.
  Linux and macOS keep the sandbox as the default.
- The Shells page names PowerShell 7 "PowerShell 7 (pwsh)" and the built-in one
  "Windows PowerShell 5.1", so the two are told apart.
- A tab with several panes takes its title from an agent in one of them once the
  agent has titled its session, the focused pane's agent first. Without a titled agent
  the tab keeps the focused pane's title.
- Only the Project pages of the settings belong to one project. The Sandboxing page no
  longer picks where the shown worktree runs; it picks where worktrees the app opens
  for the first time run (`default_runtime`), and the palette still switches one
  worktree. Rebuild the devcontainer moved to the Project page.

### Fixed

- The installed app on Windows no longer opens a console window next to its own
  window. Run from a terminal, it still prints help and errors there, and
  `scriptschnell-term fix` opens the agent in a console window of its own. Programs
  the app starts in the background, such as `git` and `ssh`, open no console window
  either.
- On Windows, Claude Code, Mistral Vibe and other agents start when their folder is
  missing from the `PATH` the app started with. The app also looks in
  `%USERPROFILE%\.local\bin`, winget's links, npm's global folder and the folders of
  winget packages, where winget may install Claude Code without a link. The Agents
  page counts an agent found there as installed before it ever ran.
- On Windows, the debug browser's MCP server connects in Mistral Vibe, Claude Code and
  the other agents. Their entry started `sh`, which Windows does not have, and now
  starts Git's `sh.exe` by its full path. The Agents page marks existing entries as
  outdated until you update them.
- On Windows, an agent saved with a terminal whose session no longer exists, such as a
  deleted Claude Code or Codex session, starts a new session instead of failing to
  resume the old one. The app now looks for the session in the agent's store without
  `sh`, as it already did on Linux and macOS.
- Switching where a worktree's terminals run from the command palette is saved, and so is
  the fall back to the host when a worktree picked for a devcontainer has no
  `devcontainer.json`. Before, only the settings page saved the choice, so the next start
  went back to the old runtime.
- On Windows, Browse… in Open project and in the project's sandbox settings opens the
  system's folder dialog instead of reporting that there is no folder chooser.
- On Windows, the app draws on the GPU instead of falling back to the CPU with "no
  usable GPU (wgpu create_surface failed: the underlying handle is not available)".
- In Windows sandboxes, `git log` and other git commands that page no longer die with
  a `CreateFileMapping` error from Git's `less`. The sandbox sets `PAGER=cat` unless
  `PAGER` is set, and `GIT_PAGER` and `core.pager` still take precedence.
- On Windows, `sh`, `bash` and `tail` from Git for Windows that the app starts get
  Git's `usr\bin` and `mingw64\bin` on `PATH`, so extension scripts and the agent hooks
  find `sed`, `base64` and `find`, and the terminal that shows a starting runtime's log
  opens when the app was not started from Git Bash.

- On Windows, Sign in on the Accounts page no longer fails with "program not found".
  Forge tokens, project environment variables and the remote machine key go to the
  Windows Credential Manager, where Linux uses `secret-tool` and macOS the keychain.
- On Windows, agents and other programs that `PATH` holds only as batch files, such as
  the `claude.cmd` and `codex.cmd` npm installs or `az.cmd`, start from launches,
  the palette, saved layouts and extensions instead of failing with "program not
  found". The app now looks a bare name up with every extension of `PATHEXT` and runs
  batch files through `cmd.exe`.
- Agents the app starts itself, from a launch, the palette or a saved layout, no
  longer exit at once with "exec: vibe: not found" when they live in a directory the
  app's `PATH` lacks, such as `~/.local/bin` for an app started from the desktop. An
  agent missing from `PATH` is looked up on the `PATH` of your login shell. This
  affected Mistral Vibe, Kimi Code and any agent installed with uv, pipx or a user npm
  prefix.
- Opening a dropdown near the lower edge of a scrolled settings page, such as the CPU
  dropdowns on the Agents page, scrolls the page to show its whole list instead of
  leaving it cut off at the dialog's edge.
- Claude Code in a sandbox keeps its login and can log in again. The proxy refused
  `platform.claude.com`, where Claude Code renews its token and finishes `/login`, so a
  sandboxed Claude Code lost its login when the access token expired, and `/login` there
  failed after you had signed in. Since every sandbox shares `~/.claude/.credentials.json`,
  the login then ended in all of them at once. Sandboxes now reach `platform.claude.com`
  and `console.anthropic.com` whenever `api.anthropic.com` is allowed, also with
  settings saved before this change, and a renewed or new login reaches running Claude
  Code sessions in the other sandboxes through that shared file.
- PowerShell 7 is found on Windows when `PATH` lacks it: in `Program Files`, as a
  preview, or as the Microsoft Store's app execution alias in `WindowsApps`.
- Tabs on Windows no longer show a shell's full program path as their title, as ConPTY
  reports it (`C:\Program Files\WindowsApps\...\pwsh.exe`); they show `pwsh`.

## [0.1.2] - 2026-11-23

### Added

- Agents read the pull or merge request of a worktree's branch from the app's own
  forge checks with the `change_request` and `change_request_wait` tools of the
  `scriptschnell-term-browser` MCP server, `GET /v1/change-request` on the control
  socket, or `control change-request [--wait]`. They get its state, number and URL,
  and once the app has read the discussion, CI checks, reviews, comment counts and the
  head commit, all without asking the forge themselves. A wait returns when the state
  changes. While an agent watches a worktree, the app adds its branch to its checks,
  finds pushes and merges with `git ls-remote` within minutes, and reads the
  discussion again when refs move or 30 minutes have passed. Codex now gives the MCP
  server's tools 900 seconds so these waits can finish.

- Git over SSH works in sandboxes that reach the network through the app's proxy: local
  bubblewrap sandboxes with a network of their own and Seatbelt sandboxes on macOS.
  `GIT_SSH_COMMAND` there runs the proxy bridge in place of `ssh`, and the proxy runs
  this machine's `ssh` with your configuration, agent and known hosts, so `git clone`,
  `fetch` and `push` reach allowed hosts while your keys stay outside the sandbox. Only
  git's own remote commands pass. A push asks under `cmdterm.git-push` like one over
  HTTPS. SSH from a sandbox never reaches this machine, even with `localhost` allowed.
- `control unlock NAME` frees the holds the agent's own terminal has on a `control run
  --mutex` lock, such as one a killed command left. While `control run` waits, it prints
  which commands hold the lock and how long they have, and says when one of them came
  from the same terminal, as when an agent waits for a build it moved to the background.

### Fixed

- The clipboard shims no longer hand a call back and forth for ever when two of them
  are on `PATH`, such as the one in `~/.local/bin` and the one a sandbox binds over
  `wl-paste` or `xclip`. A shim now skips other shims when it looks for the real tool.
- Mistral Vibe starts in bubblewrap sandboxes. Its TUI reads its API key from the
  keyring before it draws more than its banner, and the keyring bus held that read
  for a dialog, so Vibe sat at "Initializing…" or failed when the read was refused.
  Vibe's keyring logins (`service` `ai.mistral.vibe` and `ai.mistral.vibe.oidc`)
  now pass without a question, like Kimi Code's. The default AI host group allows
  `auth.mistral.ai`, `console.mistral.ai` and `chat.mistral.ai`, which Vibe needs
  with a Mistral account login. Vibe gets `VIBE_HOME` pointing to a directory of
  its own with a synced copy of `~/.vibe/config.toml`, as Codex does with
  `CODEX_HOME`, because it saves its settings by renaming a new file over them,
  which the read-only bind refused with "Device or resource busy".
- Agents that were in the middle of a turn when the app closed now resume at start in
  every worktree, not only the one that shows. Before, an agent in another worktree
  waited until you opened that worktree. Idle agents still start once their worktree
  shows.
- Programs that read only the system's CA bundle, such as appimagetool with its
  static libcurl, now trust HTTPS through the proxy in bubblewrap sandboxes instead
  of failing with "status code 0". Sandboxes bind the proxy's bundle, which holds the
  system roots too, over `/etc/ssl/certs/ca-certificates.crt`, `/etc/ssl/cert.pem`
  and their Fedora and openSUSE counterparts.
- A `control run --mutex` lock no longer stays held for hours after the shell running it
  was killed with SIGKILL. The `curl` that held the request open survived its shell; the
  app now sends each lock request an empty line every 10 seconds, which ends such a
  `curl` and frees the lock.
- `scripts/build-appimage.sh` builds an AppImage with a PNG `.DirIcon`, which
  appimagetool now asks for, and caches the AppImage runtime next to appimagetool.

## [0.1.1] - 2026-11-22

### Added

- The context menu of a worktree in the rail fetches, pulls and pushes its branch,
  and pushes it to each remote by name when the repository has several. A project's
  own row fetches from every remote. The command palette has the same entries for
  the shown worktree. Git pulls only fast-forward and a first push sets the
  upstream; Mercurial pushes the checked-out revision with its active bookmark;
  Jujutsu fetches and pushes the workspace's bookmarks. A notice says when each run
  starts and how it ended.

### Fixed

- `ssh`, and with it `git push` and `git fetch` over SSH, works again in bubblewrap
  sandboxes instead of stopping at "Bad owner or permissions on
  /etc/ssh/ssh_config.d/...". Root's files show as nobody's inside, and ssh refuses
  included configuration files that neither root nor the user owns, so sandboxes now
  bind copies the user owns over the files in `/etc/ssh/ssh_config.d`.
- Terminals in bubblewrap sandboxes, coding agents included, no longer exit at once
  when the app runs from an AppImage. A sandbox gets a fresh /tmp, which hid the
  proxy bridge every sandboxed command starts through; sandboxes now bind the bridge
  at its own path.
- Sandboxes on a Linux machine reached over SSH from Windows also bind the proxy
  bridge. The app checked the bridge's path with Windows path rules, which do not
  count `/tmp/...` as absolute, so it left the bind out.

### Changed

- On every start from an AppImage the app copies `cmdterm-remote` and
  `cmdterm-proxy-bridge` into `bin/` of its data directory and runs those copies, so
  helpers that outlive the app keep their file after the AppImage mount goes away. A
  copy is replaced by a rename only when its size or modification time changed.
- Commands the app starts no longer inherit the AppImage runtime's `APPIMAGE`,
  `APPDIR`, `ARGV0` and `OWD` variables.

## [0.1.0] - 2026-11-22

Initial release.

### Added

- GPU-rendered workspace of terminal and browser panels, organized by version-control
  project and worktree. The rail lists Git, Mercurial and Jujutsu projects, local or
  over SSH, and their worktrees; switching worktrees brings back that worktree's
  panels, which keep running in the background.
- Terminal emulator core (`cmdterm-vt`) with PTYs and sandboxes through `cmdterm-env`:
  bubblewrap on Linux, Seatbelt on macOS, the `cmdterm-sandbox` launcher on Windows,
  with an allowlist proxy for sandboxes with a restricted network.
- Remote machines (`cmdterm-remote serve` or `cmdterm --serve`), Firecracker VMs on
  this machine and on remote machines, devcontainers, and the `cmdterm-web` server
  for browsers and phones.
- Lua extensions on Oximond with a `manifest.toml` permission model, plus shipped
  example extensions.
- Change requests and CI status for GitLab, Azure DevOps and Forgejo remotes.
- Self-updates from GitHub releases and the codefionn.eu mirror, with signed release
  manifests.

[Unreleased]: https://github.com/codefionn/scriptschnell-term/compare/v0.1.8...HEAD
[0.1.8]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.8
[0.1.7]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.7
[0.1.6]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.6
[0.1.5]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.5
[0.1.4]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.4
[0.1.3]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.3
[0.1.2]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.2
[0.1.1]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.1
[0.1.0]: https://github.com/codefionn/scriptschnell-term/releases/tag/v0.1.0
