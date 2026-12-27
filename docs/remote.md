# Remote machines, SSH, VMs and web access

Every process scriptschnell-term starts (shells, VCS polls, file reads, diffs, machine
monitor) runs through a single environment layer, so remote projects work the same way as
local ones.

## Location formats

Pass any of these on the command line or in the command palette (`Ctrl+Shift+P`):

| Location | Target |
| --- | --- |
| `/path/to/repo` | Local directory |
| `host:/path` or `ssh://[user@]host[:port]/path` | Project on an SSH host |
| `cmdterm://host[:port]/path` | Project on a `scriptschnell-term-remote` server |
| `cmdterm://host[:port]/path?vm=name` | Firecracker VM on a remote machine |
| `vm://name/path` | Local Firecracker VM on this machine |
| `tailscale://[user@]peer[:port]/path` | Tailscale peer over SSH (add `?remote` or `?vm=name` for remote server) |
| `netbird://[user@]peer[:port]/path` | NetBird peer over SSH (or `?remote`, `?vm=name`) |
| `nebula://[user@]peer[:port]/path` | Nebula peer over SSH (or `?remote`, `?vm=name`) |
| `k8s://pod/path`, `coder://workspace/path` | Custom schemes from extensions (`kubernetes`, `coder`) |

## SSH projects

SSH locations use your `~/.ssh/config` and share one multiplexed connection per host so
background VCS polls open a channel rather than a new handshake. Set
`SCRIPTSCHNELL_TERM_SSH_PROGRAM` to use another binary or wrapper instead of `ssh` (for
example a wrapper around `tsh ssh`).

## Remote machines (`cmdterm://`)

A remote machine runs either the standalone `scriptschnell-term-remote serve` server or
the desktop app with serving enabled (**Settings > Remote machines** or
`scriptschnell-term --serve`). Connections use a hybrid post-quantum handshake (Ed25519 +
ML-DSA-65 identities, X25519 + ML-KEM-768 key exchange).

- **Persistent sessions**: terminals on a remote machine or VM keep running across
  network drops and app restarts, and reattach automatically when you reopen the app.
- **Your machines**: **Settings > Remote machines** lists the machines this one knows
  by name (`remote/machines.json`): your other computers, servers you have an account
  on, and SSH hosts. The Open project prompt offers only these. Each row opens a
  project or a session there, removes the machine, and has a switch that shows its
  projects in your sidebar.
- **Compute for agents**: under **Compute environments** on the same page, or on a
  project's settings page for that project alone, **Add one of your machines** lets
  agents run commands on a machine and copy files with `control compute`.
- **Pairing**: under **Let another device join**, **Show a pairing code** turns serving
  on if needed and shows a 12-character code that works once, for 10 minutes. On the
  other device, type this machine's address and the code under **Add a machine**, then
  pick **Pair my computer** (it is yours: both trust each other and may open terminals
  on each other) or **Join server** (a server shared with others: you get your account
  there, it gets no access back). A server may offer **Log in with single sign-on**
  instead of a code. **Add an SSH host** adds an SSH destination, with the hosts of
  `~/.ssh/config` offered as suggestions.
- **Projects follow you**: a project you open on another machine is listed there, so
  your other devices show it too, on a server under the account you joined with. Its
  settings live with it: where its worktrees run, the review base, Jujutsu, and the
  folders and nested containers of its sandboxes. What agents may do without asking,
  compute environments and variables stay on each device.
- **Managing keys**: the same page turns serving this machine on and off
  (`remote.serve`, `remote.listen`, default `0.0.0.0:7722`). Under **Show advanced**
  it copies your public key line, lists machines trusted by key only, trusts a server
  by its key fingerprint without a code, and lists authorized client keys with per-key
  **Shell** and **Projects** permissions.
- **Sandboxes and secrets**: the server runs the filtering proxy of sandboxes there and
  keeps real logins and secrets in its vault, so sandboxes only see fakes. The Project
  page of a remote project sets its secrets (they can be replaced or deleted, never read
  back) and turns server-ready extensions on for that machine. A server can keep its
  vault on another server (`vault.remote` in `server.json`, a key authorized with
  `--storage` there), which only reaches its own entries.
- **Commit signing**: commits and tags signed on a server, in sandboxes, in plain
  terminals there or in its VMs (`remote.forward_signing`, on by default), are signed
  on your machine, with your keys and agents, after the app asks. A signature made
  while your machine is offline waits up to ten minutes (`sign_wait_secs` in
  `server.json`) and is signed once the app connects again.
- **SSH agent**: with `remote.forward_ssh_agent` on, terminals on a server and in its
  VMs reach your SSH agent through a filtering agent there, which asks before every
  signature and never hands out a key. **Settings > Remote machines** switches both
  under "Your keys on those machines".

For CLI key commands, `authorized_keys` options, `server.json` and protocol details, see
[crates/cmdterm-remote/README.md](../crates/cmdterm-remote/README.md).

## Virtual machines (`vm://`)

**Settings > Virtual machines** manages local Firecracker VMs on Linux without root:

- **One-button setup**: builds ready-made Alpine or Ubuntu VM images in about half a
  minute, with internet access through `pasta`.
- **Lifecycle**: lists your VMs and lets you open, stop or reset them.
- **Custom images**: edit `server.json` under Advanced settings (or build images with
  `scriptschnell-term-remote image alpine|ubuntu`).

## VPN networks

**Settings > Remote machines > VPN networks** discovers peers on **Tailscale**
(`tailscale status --json`), **NetBird** (`netbird status --json`) and **Nebula**
(configured via `vpn.nebula_config` or `/etc/nebula/config.yml`). From any peer row you
can open a project over SSH or as a remote machine on port 7722, or click **Serve** to
bind this machine's remote server to its VPN address only.

## Web access from browsers and phones

`scriptschnell-term-web` is a standalone server and installable PWA for reaching your
machines when you only have a browser or phone (checking builds or answering an agent
away from your desk).

Machines dial out to `scriptschnell-term-web` (so they work behind NAT) after linking
with a one-time code:

```sh
scriptschnell-term-remote link https://web.example ABCD-EFGH-JK --name laptop
```

Both standalone `scriptschnell-term-remote serve` instances and desktop apps serving this
machine keep the link active. Terminals opened from the web app use persistent sessions.
For setup, password/OIDC authentication and the HTTP API, see
[crates/cmdterm-web/README.md](../crates/cmdterm-web/README.md).
