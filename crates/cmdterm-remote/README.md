# cmdterm-remote

Remote machines for cmdterm. One machine serves, the others open projects on
it with `cmdterm://host[:port]/path`. The serving machine can be a dedicated
server running `scriptschnell-term-remote serve`, or a desktop running `scriptschnell-term --serve`.
It can offer its own environment, Firecracker VMs, or both.

The crate builds on Windows so the app can link it there. Keys, `known_hosts`
and the handshake work. `exec` and its master, `--forward`, the VM daemon and
Firecracker talk over Unix sockets and fail with "Unix sockets are not
supported on Windows" (`src/sys.rs`). `serve` starts, but its host channels
run `$SHELL` or `/bin/sh`, so serving a Windows machine is untested.

## Setup

On the client:

```sh
scriptschnell-term-remote keygen            # prints this machine's public key line
```

On the server:

```sh
scriptschnell-term-remote authorize 'cmdterm-hybrid-v1 AAAA... me@laptop'
scriptschnell-term-remote serve             # listens on 0.0.0.0:7722
scriptschnell-term-remote keygen            # shows the host key fingerprint to compare
```

Back on the client:

```sh
scriptschnell-term-remote trust server      # shows the fingerprint, asks before saving
scriptschnell-term cmdterm://server/srv/app
scriptschnell-term cmdterm://server:7722/~/src/app?vm=ci
```

The app's settings do the same on the Remote machines page: Copy puts your key
line on the clipboard, Add shows a server's fingerprint before trusting it, and a
switch serves this machine while the app runs (`remote.serve` and
`remote.listen` in `settings.json`). The Virtual machines page writes the
`firecracker` section below.

Keys and lists live in `remote/` of the configuration directory
(`~/.config/scriptschnell-term/remote/` on Linux): `id_hybrid` (mode 0600),
`id_hybrid.pub`, `authorized_keys`, `known_hosts`, and `server.json`. VM images and
disks go to `remote/` of the data directory (`~/.local/share/scriptschnell-term/remote/`).
`--config-dir` puts both into one directory, the same as for `scriptschnell-term`.

Where the session has secret storage, the private key also goes there: the Secret
Service through `secret-tool` (gnome-keyring, KWallet, KeePassXC), the login keychain
through `security` on macOS, or the Credential Manager on Windows. The entry's service is `scriptschnell-term remote key`, and
its account is the path of `id_hybrid`. A new key is stored right away. A key from before
goes there the next time the app starts, or on `scriptschnell-term-remote keygen`. When `id_hybrid`
is missing, the key comes back from the storage before a new one is made, and the
file is written again. With `--config-dir` the storage is left alone, so test runs leave
no keys in it. The file stays the key in use; the stored copy brings it back.

`authorized_keys` takes one key per line, optionally after a comma-separated
list of options. They give one machine its own access, whatever `server.json`
says for the rest:

- `vm-only` limits the key to VMs. `host` lets it run commands on the host
  even when `offer_host` is false.
- `projects` shares this machine's projects with the key even when
  `share_projects` is false. `no-projects` never shares them with it.
  Projects need host access.
- `storage` makes the key a storage key for another server's vault (see
  [Vault](#vault)). It may store and read that server's own entries and do nothing
  else: no shell, no projects, no VMs.

A key without an option follows `server.json`. `scriptschnell-term-remote authorize`
takes the same as `--vm-only`, `--host`, `--projects`, `--no-projects` and
`--storage`.
An unknown option, or two that contradict each other like `host,vm-only`,
rejects the key instead of being ignored. The server reads the file on every
login.

## Pairing, accounts and the machine book

Copying 3 KB key lines between machines is the old way and still works. The
usual way now is a pairing code.

A machine that serves shows a code: the app's Remote machines page has "Show
a pairing code", and on a server `scriptschnell-term-remote invite --account ID`
(or `--new NAME` for a new account) prints one. The other machine types it
with the server's address: Add a machine in the app, or
`scriptschnell-term-remote pair HOST CODE`. A code looks like `AB-CDEFG-HJKMN`,
works once, lasts ten minutes and allows five wrong guesses.

While a code waits (or single sign-on is on), the server lets keys it does
not know log in as guests. A guest may open `cmdterm-remote:pair` and
`cmdterm-remote:login` and nothing else. Pairing runs SPAKE2 over the code
inside the encrypted connection (`src/pairing.rs`, `src/enroll.rs`). Both
sides' key fingerprints go into the exchange, so a party in the middle with
a key of its own cannot finish it, and the client trusts the server's key
without anyone comparing fingerprints. Each exchange allows one guess at the
code, and the server counts it before it answers.

Who a key belongs to is in `accounts.json` (`src/accounts.rs`), beside
`known_hosts`. A desktop that serves from the app belongs to one person, so
it has one account, `owner`, and every machine paired with it is theirs:
the desktop lists a paired desktop in its own book and lets it in, so trust
goes both ways after one code. A dedicated server is for several people,
each with an account. The devices of one account share what the server keeps
for them: sessions, vault entries, sandboxes and projects. So a second laptop
of the same person sees the same projects and can attach to the same
terminals. Accounts are listed with `scriptschnell-term-remote accounts`. A
device of an account can make a code for another device of the same account
(`cmdterm-remote:account invite`).

`machines.json` is the machine book (`src/book.rs`): the machines this one
knows by name, with their kind (desktop, server or SSH host), key and
addresses. A location names the machine, `cmdterm://desk/~/src`, and the
client tries its addresses in order and accepts only its key there, so a
laptop reaches the desk on the LAN at home and over the VPN on the road.
`scriptschnell-term-remote machines` lists the book. The book also names the
person and this machine, which pairing tells the other side.

Whether the other machine is your own computer is your decision, not its
claim: `pair --own` (Pair my computer in the app) lets it connect back with
full access, and without it (Join server) it gets none. `forget NAME` removes
a machine. Your other desktops drop a removed desktop when they next compare
books, so one that is lost is locked out everywhere.

Accounts keep people's projects, sessions and secrets apart in the protocol,
but host access is not split: every account that may use the host runs as the
server's one Unix user and can read the others' files, `vault.key` and
`accounts.json` from a shell. For people who do not trust each other set
`"offer_host": false` and give them VMs, or run one server per person, as the
Kubernetes operator does.

### Single sign-on

A server for several people can log people in with OpenID Connect's device
flow (`src/oidc.rs`) instead of codes:

```json
{
  "login": {
    "oidc": { "issuer": "https://id.example.com", "client_id": "cmdterm" },
    "signup": true,
    "allowed_domains": ["example.com"]
  }
}
```

`scriptschnell-term-remote login HOST`, or Log in with single sign-on in the
app, asks the server, which starts the flow at the provider and passes on
where to log in. Once the person logged in there, the server finds the
account of the issuer and subject and adds the device's key to it. With
`signup` an unknown identity gets a new account when its verified email is in
`allowed_domains` or `allowed_emails`. The domain `*` lets in everyone the
provider knows, which suits only a provider of your own. Without `signup`
only identities an account already has log in. The server's key must be
trusted before logging in (compare its fingerprint), as single sign-on does
not prove it. `client_secret` is optional. The provider must offer the
device authorization endpoint.

## Cryptography

Each side has a hybrid identity: Ed25519 plus ML-DSA-65 (FIPS 204). A
signature counts only when both halves verify.

The handshake (`src/handshake.rs`) takes three messages. The session key
comes from both an X25519 exchange and ML-KEM-768 (FIPS 203). It is SHA3-256
over both secrets and the transcript hash, as in X-Wing. The server signs the
transcript. The client checks that signature and `known_hosts` before it
sends its own identity, so a server it does not trust never learns who
connected. Then the client signs the transcript.

Traffic is ChaCha20-Poly1305 with one key per direction. The nonce is a
message counter and the length prefix is authenticated, so dropped,
replayed, reordered or altered frames end the connection.

The accept loops of `serve` and of cmdterm-web's link port cap connections
(`MAX_CONNECTIONS`/`MAX_LINKS`) and, before any handshake work is spent on
a socket, limit each peer address to 8 connection attempts per minute
(`src/rate.rs`), so unauthenticated callers cannot keep the ML-DSA
signatures busy. `serve` answers a connection over the limit with a short
busy frame instead of its hello, and the client reports that the server turns
the address away for up to a minute; the server logs the first such refusal
of each minute. IPv6 addresses count per /64. A connection that logs in
with an authorized key gives its attempt back, so `exec --direct` can run
any number of commands. `serve` gives a client 15 seconds for the whole
handshake, however slowly it sends, and reads each handshake message only
up to the size it expects. One connection runs at most 1024 channels at once
(`src/mux.rs`); further opens fail instead of starting more processes.

This is a custom protocol built from standard parts (the RustCrypto
`ml-kem`, `ml-dsa`, `x25519-dalek`, `ed25519-dalek` and `chacha20poly1305`
crates). Nobody has reviewed it yet. Get it reviewed before you expose a
server to the internet.

## Connections

`cmdterm-env`'s `Environment::Remote` runs `scriptschnell-term-remote exec` for every
command and shell. `exec` talks to a per-server master over a Unix socket in
`$XDG_RUNTIME_DIR/cmdterm-remote/`, and starts the master if none runs. The
master holds the one TCP connection. It exits after 10 minutes without
clients (`CMDTERM_REMOTE_PERSIST_SECS` changes that), or when the server goes
away. `exec --direct` or `CMDTERM_REMOTE_DIRECT=1` skips the master.

`exec` exits with the remote command's exit code. A code outside 0 to 255, such
as the negative one of a crashed process on a Windows server, becomes 255. The
protocol carries text, so `exec` refuses a command, `--cwd` or `--env` that is
not UTF-8 instead of changing its bytes.

Channels have no flow control of their own. Up to 64 MiB of input waits
for a channel's program, also while its VM boots. When a program without a
PTY lets more wait, the server stops reading the connection, which holds up
its other channels, until the program reads again; one that reads nothing
for 120 seconds with 64 MiB waiting is ended with a note on its stderr.
Input for a PTY never waits: what goes beyond the 64 MiB is dropped. A
terminal's size never waits either, and only the newest one is kept. The
master keeps up to 16 MiB of output for each `exec`. A command's `exec`
that lets more wait holds up the connection the same way; a terminal's
`exec` is cut off instead, and reconnects to its session.

Clients never prompt. An unknown host key fails with a message that names
`scriptschnell-term-remote trust`.

`exec --forward INSIDE=LOCAL` carries connections to the Unix socket `INSIDE`
on the server (or in its VM) back to the Unix socket `LOCAL` on the client
while the command runs, like `ssh -R`. scriptschnell-term uses it to let
agents on a remote machine reach the app's control socket. `exec` opens a
second channel whose program is `cmdterm-remote:relay`; the server, or the
guest agent in a VM, runs no process for it but binds `INSIDE` with mode 0600
and carries each connection as frames on that channel (`src/relay.rs`). The
socket goes away with the channel, except when the command runs in a session
(see [Sessions](#sessions)). A server without relays fails that open,
and the command runs without the forward. Up to 64 MiB may wait for a
connection that reads slowly. A connection that lets more wait is shut
down, and its reader sees a plain end of the stream, as a Unix socket
cannot end with an error; a protocol with lengths, such as HTTP, notices
the missing bytes.

### Terminal output on slow connections

`exec` asks remote machines for compressed output automatically, both for
terminals and for commands such as a Git status check. The server sends
small echoes and incompressible blocks as plain bytes. Input and socket
forwards keep their usual format. Older clients, masters and servers
continue to exchange uncompressed output.

The PTY byte in `Open` is 1 for a normal PTY and 3 when the client also
accepts compressed output. A command without a PTY keeps that byte at zero
and requests compression with bit 1 of the trailing `exit_if_ended` byte.
Earlier masters read either flag as a boolean and write it back as 1,
so they only receive messages they know.
In an `Attached` reply bit 0 of the byte after the offset accepts
`Batch` and bit 1 confirms that the machine handles compression.

`Compressed` (type 11) carries standard output and `CompressedStderr`
(type 12) carries standard error. Both have a big-endian 32-bit header.
The low 30 bits give the original length, up to 128 KiB. The two high
bits describe the payload.

| High bits | How to recover the output |
| --- | --- |
| `00` | Inflate one complete zlib stream. |
| `01` | Read a big-endian 16-bit offset and replace up to six bytes at that offset in a copy of the preceding block. |
| `10` | Inflate one complete zlib stream and XOR it with the preceding block. |
| `11` | Invalid. |

Both kinds of redraw require the immediately preceding decoded block of
the same length. Even a plain progress line can be the base for the next
update. Each attachment and each output stream has its own history.
Every `Attached` starts fresh.
Replay offsets and the master's queue limit count original bytes.
If a session client cannot decode a block it reconnects without compression
from the end of the last complete block.

With compression enabled, a visible session sends the first output right
away and groups subsequent small writes for up to 32 ms. A full 32 KiB,
the next output after input, and the last output on exit go out at once.

## Connected machines

A target `gate,box` reaches the server `box` through the server `gate`, like
`ssh -J`: `scriptschnell-term cmdterm://gate,box.dev.svc/home/cmdterm`, or
`scriptschnell-term-remote exec --target gate,box -- cmd`. Hops nest, `a,b,c`,
and each gets the default port when it names none. The client runs
`exec --target gate -- cmdterm-remote:connect box:7722` (sharing gate's
master), `gate` opens a TCP connection to `box` and carries its bytes
(`src/jump.rs`), and the client runs the handshake with `box` over that
channel. `gate` sees only ciphertext; `box` checks the client's own key
against its `authorized_keys`, and the client checks `box`'s key in
`known_hosts` under `box:7722`: `scriptschnell-term-remote trust gate,box`
fetches it through `gate`. Sessions, forwards and VMs work as on a direct
connection.

This way a Kubernetes cluster exposes one machine and reaches the others by
their Service names inside it. A server connects onwards only for keys that may
run commands on it, which could open the same connection themselves;
`"allow_jump": false` in `server.json` turns it off.

## Sessions

`exec --pty --session NAME` runs the command in a session. scriptschnell-term
starts every terminal on a remote machine or a local VM this way, with a random
name it saves with the panel. The program keeps running when the connection
drops, when `exec` exits, and when the app quits. Closing the panel ends it
with `exec --session NAME --end`, which exits with 0, or with 1 when no such
session runs.

The server keeps the newest 1 MiB of a session's output. When `exec` opens
the same name again, the server answers with the offset its replay starts at
(`Attached` in `src/proto.rs`), sends the output from there, and resizes the
PTY, so full-screen programs draw their screen again. A client that lost its
connection asks for the output after the last byte it showed, so it shows
nothing twice. A client that starts fresh, such as the app after a restart,
gets all output still kept. When the replay starts after output that is gone,
the server first sends the terminal modes the program set before (alternate
screen, mouse reporting, bracketed paste, cursor keys and visibility), and a
client that misses output in between gets a terminal reset first.

When the connection drops, `exec` says so in the terminal and reconnects,
waiting up to 15 seconds between attempts. Input typed meanwhile, up to
64 KiB, goes to the program once it is back. Both ends send TCP keepalives
after 15 seconds of silence, so a dead network ends the connection within
about half a minute. A new attach takes the session from the old one, so a
client that reconnects before the server noticed does not wait.

The clocks behind those keepalives stand still while a computer sleeps. So when
the wall clock jumps by 10 seconds or more, the client takes that for a wake and
asks the server for a sign of life at once, which ends a dead connection within
about 10 seconds. A wake also ends the wait between two attempts, and so does
another command that is connected already. Terminals of one server share one
connection: one of them dials, and when that fails the others take its error
instead of each trying in turn. A machine with several addresses is tried at the
next one after 400 ms without an answer, and an address where another machine
answers now, as on a new network, is passed over.

The program does not wait for a client that is gone. One that shows output
too slowly holds the program up, as a local terminal would, but after 5
seconds in which it takes nothing the program goes on. A client that reads
again after that starts over with a terminal reset and the output still kept.

The sockets `--forward` made for a session stay with it too
(`src/relay/kept.rs`), because a sandbox keeps the socket file it bound when
it started and never sees a new one. While no client is connected, the
server closes every connection to them at once, so programs fail quickly
instead of waiting. The next client that opens the same session and path
takes them over. They go when the session ends.

The app tells `exec` when a session's terminal is hidden (`SIGUSR1`) and when
it shows again (`SIGUSR2`): in another worktree, project or tab. `exec`
passes that on as `Batch`. For a hidden terminal the server holds output back
for up to 5 seconds, or until 128 KiB wait, and sends it as one message, so a
laptop or phone on a mobile network wakes its radio every few seconds for a
busy terminal in the background instead of for every line. Output that waits
goes out at once when the terminal shows again or the program exits. The
server announces that it takes `Batch` with a flag after the offset in
`Attached`; `exec` sends nothing to servers without it, which would end the
connection on a message they do not know.

A session belongs to the client key that started it. One key keeps at most
64; a 65th ends the one detached longest. An open attaches only when it
names the session's own VM, or no VM for a session on the host, and the key
may still use that place: a key made `vm-only` since cannot attach to its
host sessions, though `--end` still ends them.

An open that resumes a session that is gone starts nothing. When the server
still knows how the session ended, the client gets its exit; otherwise the
open fails with `session NAME no longer runs`. A client whose connection
dropped before the exit reached it then exits too, instead of running the
program a second time.

`exec --session NAME --attach` only attaches, which the app uses for the sessions it
saved. When the server does not have the session, that `exec` exits with 213 and
starts nothing, and so does one whose session is gone when it reconnects, as after the
server restarted. The app then starts the terminal again in its pane, in a new session,
and resumes the coding agent that ran in it. A server that stops drops its
connections before it ends the sessions, so their terminals wait for it with
`reconnecting…` instead of closing.

A client whose connection dropped before `Attached` arrived cannot tell
whether its open reached the server. It opens again with the `exit_if_ended`
flag, which follows everything older servers read. A running session attaches as
usual. Each `exec` picks a random run id and sends it with every open,
after the flag, and the server keeps the id with the session and its exit.
When the session ended and the server still knows the exit of the same run,
the client gets that exit and the server starts nothing. Otherwise the
program starts, also when the name ran an earlier program whose exit the
server still keeps, as when the app reuses a saved name after a restart.
Servers from before the flag skip it and start the program again when it
ended in between, and so does a master connection an older `exec` started,
which passes the open on without it. Opens without a run id, from clients
before it, behave as before.

A session ends when its program exits and the client saw the exit, on
`--end`, or after `detached_secs` in `server.json` without a client: seven
days by default, `0` for never. The local VM daemon keeps sessions the same
way and runs while any does. A server started with `scriptschnell-term
--serve` keeps them only while the app runs. Changing its settings in the app
drops the connections for a moment, but keeps the sessions and the sandboxes'
proxies. Only sessions the new settings no longer allow end: those on the host
when it is no longer offered, a linked web server's with `web_links_vm_only`,
those in VMs when the VMs' settings changed, and all of them when `vault`
changed. A server from before sessions
runs the command as a plain channel, which ends with the connection.

A channel whose program is `cmdterm-remote:sessions` runs nothing either. The
server answers with the sessions of the client's key as one JSON array,
`[{"name": "t1", "attached": false, "exited": false}]`, and exits with 0.

## CPU limits

`exec --pty --cpu UNIT:RESERVE:PERCENT:WEIGHT` starts the command or shell under a
CPU limit of scriptschnell-term's CPU modes. The open message carries it after the
session name and resume offset, where older servers stop reading, so they start the
command unlimited. The server applies it as scriptschnell-term does for its own
terminals: a systemd scope in `app-scriptschnell_term.slice` on Linux, nested job
objects on Windows.

A channel whose program is `cmdterm-remote:cpu` runs nothing and changes the limits
in the server process, which holds the terminals' job objects on Windows:

- `topology` prints `online LIST` and `efficiency LIST` (or each core's
  `capacity N C` on Linux), in the kernel's CPU list format.
- `share RESERVE PERCENT [CORES]` moves the cap of all terminals, and their cores
  when CORES is given, empty for every core.
- `scope UNIT.scope WEIGHT [CORES]` sets one terminal's weight, 1 to 10000 with 100
  the default, and its cores.

It exits with 0 when the change applied and 1 when it could not.

## Sandboxes

A client's bubblewrap sandbox runs on the server with the server's network, and so
with its abstract Unix sockets, X11's among them. On Linux the server sets
`CMDTERM_SCOPE_EXE` for the commands it starts to the program that serves as its
proxy bridge: `scriptschnell-term-proxy-bridge` when it sits next to the server's executable,
else that executable. The sandbox starts with a short `sh` script that runs it as
`PROGRAM --cmdterm-proxy-bridge --try-scope -- COMMAND...`. Where the kernel has
Landlock ABI 6 (Linux 6.12), the bridge keeps the sandbox from abstract sockets bound
outside it and from signalling processes outside it, then becomes the command.
Without the variable, as from older servers, or on an older kernel, the command
starts as it is. `scriptschnell-term-remote --cmdterm-proxy-bridge ...` is that bridge mode; it
is not meant to be run by hand. On Linux 7.0 or later the bridge also restricts io_uring
before it becomes the command, here and in sandboxes with a restricted network, whose
proxy it runs: no driver commands, no zero-copy receive (see
`crates/cmdterm-env/src/io_uring.rs`).

### The server's proxy

This is the sandbox of servers without the app. A desktop that serves from the app runs the
projects it shares in its own sandboxes, see Shared projects.

A client asks for its sandbox on the channel `cmdterm-remote:sandbox` before it
starts the first terminal of a project. It sends the project's root, the allowed and
blocked hosts, guards and blocklists, the login rules of its agents and of the
extensions turned on for this server, and the secrets of those extensions. The server
then runs one filtering proxy per client key and project, in
`$XDG_RUNTIME_DIR/sandboxes-PID-N/`, and answers with what the sandbox needs: the
proxy's address, the bridge command, variables, paths and the paths it hides. The
project's own writable and read-only folders arrive as the app's Project page lists
them; the server reads `~/` as its home directory and leaves out folders that are
missing, hold a hidden path, or lie in or hold its keys, configuration or data
directories. The
sandbox reaches the proxy through the bridge, as sandboxes on the app's own machine
do, so it gets no other network.

Sandboxes never see a real secret. They see fakes, and the proxy swaps a fake for the
real value only on a request to the hosts the secret names:

- Project secrets live in the vault. The Project page of the app's settings sets and
  deletes them; nothing reads them back.
- Agent logins: when an agent in a sandbox logs in or refreshes its token, the proxy
  keeps the tokens from the token host's answer in the vault and hands the sandbox
  fakes. A JWT's fake keeps its header and claims, so agents that read them still
  work; only the signature is made up. The client key's logins are shared by all its
  projects on this server.
- Credential files such as `~/.claude/.credentials.json` or `~/.codex/auth.json`
  get a copy in the server's data directory with fakes in place of the tokens, which
  the sandbox sees in place of the file. The file itself stays as it is.
- Variables an agent logs in with, such as `ANTHROPIC_API_KEY`, get fakes too.

The sandbox does not see the server's `XDG_RUNTIME_DIR`, with the sockets of its
session bus and agents, but an empty directory it may write. On Linux it also gets a
state directory of the project's own in place of `$XDG_STATE_HOME` or
`~/.local/state`, kept in the server's data directory. The server's entries show
through read-only, except ble.sh's `blesh`, as in sandboxes on the app's own machine.
Programs such as ble.sh do not start when they cannot write these two.

Pushes and other guarded requests wait for an answer from the app, which the server
sends on `cmdterm-remote:sandbox-events` while the app keeps that channel open. With
no app listening, they are refused. Sandboxes cannot see the server's keys directory,
its configuration directory or its data directory, where the vault is.

A server without this channel, such as an older one, leaves the sandbox as before:
with the server's network and no proxy.

### Signing

Commits and tags that git signs in a sandbox here are signed on the client, with
the user's own keys, GPG and SSH agents and security key. git runs the bridge as
`gpg` and `ssh-keygen`, as in sandboxes on the client's machine, and the server's
proxy hands the request to the client key's clients on
`cmdterm-remote:sandbox-events` instead of running anything itself. A client that
signs says so in its first line, `{"hello":{"sign":true}}`. The server then sends
every signature that waits as one line,
`{"event":"signing","jobs":[{"id":7,"project":"/srv/app","job":{...}}]}`, and the
client answers `{"signed":7,"stdout":"...","stderr":"...","code":0}` with the
output of its `gpg` or `ssh-keygen` in base64. The first answer counts. The app asks
under its own `cmdterm.git-sign` guard, so the server cannot sign without the user.
An ssh key file in the server's home directory (`user.signingKey`) is looked for at
the same place in the client's home.

A signature waits for a client for `sign_wait_secs` in `server.json`, ten minutes
by default, also while none is connected: the app connects again after its
connection drops, so a commit made while the client was offline is signed once it is
back, as long as git still waits. After that, git fails with a message that says so.
Verifying runs on the server, with its own public keys and allowed signers file.

When only clients that do not sign are connected, such as older apps, the server
signs with its own `gpg` and `ssh-keygen` after asking, as before.

Terminals on the server's own host, outside sandboxes, ask for the same with
`CMDTERM_REMOTE_FORWARD=sign` among the variables of their open. The server takes the
variable out and gives the command `gpg.program` and `gpg.ssh.program` set to the
bridge through `GIT_CONFIG_COUNT` (a script that runs it when the bridge is this
executable with a flag), and `CMDTERM_SIGN_PROXY` with the URL of a proxy of the
client key's own on loopback. That proxy allows no host and hands signatures to the
key's clients as a sandbox's proxy does. Servers from before pass the variable on and
change nothing.

A command in a sandbox of the serving app (`cmdterm-remote:sandbox-run`, see
[Shared projects](#shared-projects)) gets the same proxy with `"sign": true` in its JSON
argument. The sandbox's loopback may be its own, so `CMDTERM_SIGN_PROXY` then is
`unix:PATH`, a socket per project that the sandbox may reach. It never falls back to the
server's keys: when only clients that do not sign are connected, git fails.

### SSH agent

`CMDTERM_REMOTE_FORWARD=agent` (or `sign,agent`) gives a terminal on the host
`SSH_AUTH_SOCK` naming the client key's filtering agent,
`$XDG_RUNTIME_DIR/sandboxes-PID-N/KEY/agent.sock` with mode 0600
(`src/sandboxes/forward.rs`). It takes two requests of the agent protocol and fails
every other one, such as adding, removing or locking keys: the list of keys
(`SSH_AGENTC_REQUEST_IDENTITIES`) and a signature (`SSH_AGENTC_SIGN_REQUEST`). Both go
to clients that said `{"hello":{"agent":true}}` as
`{"event":"agent","requests":[{"id":7,"message":"..."}]}` lines, the message in base64
without its length, and come back as `{"agent":7,"message":"..."}`. The app answers
from its own SSH agent and asks before each signature
(`cmdterm_env::ssh_agent::answer_here`).

Without a client the agent answers the list of keys the last client gave, or an empty
one, and refuses logins at once, so `ssh` falls back to other keys. A signature in a
namespace (`ssh-keygen -Y sign`) waits `sign_wait_secs` like a commit's. With a
client, the list waits up to 15 seconds and a login up to two minutes.

### Signing and the SSH agent in VMs

A VM's programs cannot reach the server's loopback or sockets, so the forwards go
through the VM's vsock device (`src/guest.rs`). An open with `?vm=` and
`CMDTERM_REMOTE_FORWARD` starts the key's signing proxy and agent as for the host,
and reaches the guest agent with `CMDTERM_GUEST_FORWARD=sign,agent` (what started)
and `CMDTERM_SIGN_PROXY` in place of the request. Once the VM is up, the server
listens on `vsock.sock_7724` and `vsock.sock_7725` in the VM's directory, where
Firecracker connects the guest's vsock connections to the host's ports 7724 and 7725,
and carries them to the proxy and the agent.

The guest agent starts, once, a loopback port that it carries to port 7724 and an
agent socket (mode 0600, in its own temporary directory) that it carries to port
7725. The command gets `gpg.program` and `gpg.ssh.program` set to a script that runs
the guest agent as the proxy bridge, through the dynamic loader the image brings when
it runs that way, `CMDTERM_SIGN_PROXY` with the loopback port in place of the
server's, and `SSH_AUTH_SOCK`. A guest agent from before passes the variables on and
nothing changes. Local VMs (`vmd`) get neither.

### Vault

The vault keeps project secrets, the logins the proxy caught and the secrets of
extensions' rules, per client key. It is `vault.redb` in the data directory,
each value sealed with XChaCha20-Poly1305 under `vault.key` in the keys directory;
the row's key is the associated data, so a value moved to another row does not open.

A server can keep its vault on another server instead, as a VM host without a disk of
its own would:

```json
{ "vault": { "remote": "store.example:7722" } }
```

The store server must trust this server's key with the `storage` option:

```sh
scriptschnell-term-remote authorize --storage 'cmdterm-hybrid-v1 AAAA... vm-host'
```

The store keeps those entries apart, under the storage key's id, and a storage key
reaches no entries but its own: not the store's, and not another server's. The
storing server connects with its own host key and waits up to 20 seconds per call.

Clients with host access run as the server's Unix user, so they could read
`vault.key` from a terminal outside a sandbox. Give host access only to keys you
would trust with the vault; a vault on another server keeps its values out of reach
of the host's terminals.

## Shared projects

Without arguments, `cmdterm-remote:projects` lists the account's projects:
those its devices added on this server (`remote-projects.json` in the
state directory), and on a desktop the app's own. `add NAME ROOT VCS` adds
one (ROOT must be a folder there; `~/` is the home), and `remove ROOT`
takes one away. On a desktop serving from the app the change goes to the
app, whose sidebar shows it too. The app adds every project it opens on a
machine of its book this way, so the person's other devices list it.

Each project carries its settings as `config`: `runtime`, `jj`, `base`, the
sandbox's `writable` and `readable` folders, and `nested`, named as in
`state.json`. `configure ROOT JSON` replaces them. On a desktop they are the
project's own settings in the app. The app sends a change when it is made and takes
over the changes of other devices with the next answer. When both sides changed
while apart, the machine's win.

A desktop's app also sends `machine` with each project: those of its own settings that say
how projects run there (`default_runtime`, `jj`, `container_engine`, and the sandbox's
`network`, `restrict_network`, `allowed_hosts`, `writable`, `hidden`, `pass_env` and
`memory_percent`). Clients use them for the project in place of their own and cannot
change them. Paths in the desktop's home start with `~/`.

With `own_settings` in `machine`, the desktop keeps everything else of its projects too.
`config` then also has `compute`, the project's compute environments, and `answers`, the
guarded requests allowed or blocked for good. `vars` lists the names of the project's
variables, never their values, and `runtimes` where the desktop runs each worktree. None of
it applies on the device. Without the app, and from older desktops, all of this stays on
the device.

- A command with the variable `CMDTERM_PROJECT_VARS`, `{"project": ROOT, "worktree": PATH}`
  as JSON, gets the variables of that project in its place. The command's own win, and it
  never sees that variable.
- `cmdterm-remote:project-call` hands the JSON on its input to the app and prints the
  app's answer: `{"project": ROOT, "action": ACTION}` (`Call` in `src/projects.rs`).
  `set_var` and `remove_var` change a variable. `compute` carries a `/v1/compute` request of
  a terminal on the device and `place` asks what a compute environment has. The desktop
  connects to the environment itself, and a copy between it and the terminal does not
  pass through the device. Closing the channel stops a command.

With `own_sandboxes` in `machine`, the desktop's app starts the project's sandboxes itself.
A client then opens `cmdterm-remote:sandbox-run` with a JSON argument, the command and its
arguments: `{"project": ROOT, "worktree": PATH, "sockets": [PATH], "sign": true}`, where
`sockets` are forwarded sockets the command may reach and `sign` has commits signed on the
client (see [Signing](#signing)). The server asks the app for the sandbox a
terminal of its own would get in that worktree (`ProjectHost::sandbox`) and starts the
command in it, in a session when the client names one. The real credential files, the
extensions and the guards are those of the desktop, and so are the signing keys without
`sign`, as from older clients. The vault has no part in it. The app's questions about the project also go out on
`cmdterm-remote:sandbox-events`, and the first answer counts; `"done": true` in an answer
says the client already opened the link in question. A server without the app refuses the
program, and an older one does not find it, so nothing runs outside a sandbox.

Keys without an account see what they saw before accounts:

A channel whose program is `cmdterm-remote:projects` runs nothing. The server
answers it with the repositories in the scriptschnell-term `state.json` of its
state directory as one JSON array, `[{"name": "app", "root": "/srv/app", "vcs":
"git"}]`, and exits with 0. Only projects on the machine itself count, not those it
reaches over SSH or on other remote machines, so two machines that show each
other's projects do not pass them back and forth. scriptschnell-term asks the
machines in `remote.fused` of its settings this way and shows their projects in its
sidebar (`src/projects.rs`).

The open fails, and the client learns nothing, when the key may not use the
host or has no share of the projects: by its `vm-only` or `no-projects` option,
or, without its own option, because `server.json` sets `offer_host` or
`share_projects` to false. A server from
before shared projects tries to run the program and fails too.

## Web links

`scriptschnell-term-remote link https://web.example CODE` links this machine to a
scriptschnell-term-web server (`crates/cmdterm-web`), whose web app then reaches it from
browsers and phones. The code comes from the web app. The machine sends its
public key with it over HTTPS and gets back the web server's key and the
address machines connect to; both go into `links.json` next to the keys, mode
0600. Plain `http://` is refused except to this machine. The command prints
the web server's key fingerprint after linking: compare it with the machine
key the web app shows, or pin it beforehand with
`--fingerprint SHA3-256:...`, which refuses the link when the answer carries
another key. `scriptschnell-term-remote links` lists the links and `scriptschnell-term-remote
unlink URL` removes one.

Every server on the machine, `serve` or the app's `--serve`, reads
`links.json` at start and every ten seconds after, and keeps one connection
per link. The machine dials the web server and runs the handshake as the
client, with its host key, and refuses a web server whose key differs from
the pinned one. Then the roles turn: the machine serves channels over that
connection like to any client, under the same rules (`offer_host`, VMs,
sessions owned by the web server's key). With `web_links_vm_only: true` in
`server.json` a web link instead gets `vm-only`: its browsers can only start
VMs here, never a host shell. The server logs a warning while it serves a
link with host access. A dropped link is dialed again after 1 second, then
twice as long each time up to a minute; one that stayed up for a minute
starts over at 1 second. Errors are logged once, not on every retry.

## Containers

Each release publishes the server as an OCI image for linux/amd64 and
linux/arm64, on `ghcr.io/codefionn/scriptschnell-term-remote`,
`quay.io/codefionn/scriptschnell-term-remote` and
`docker.io/codefionn/scriptschnell-term-remote`, tagged with the version,
`<major>.<minor>` and `latest`. The image is Debian slim with bash, git,
curl, ssh and bubblewrap, and runs `serve` as `cmdterm` (uid 10000) with
keys, `server.json` and `state.json` in `/home/cmdterm/.scriptschnell-term`
(`SCRIPTSCHNELL_TERM_CONFIG_DIR`). Keep `/home/cmdterm` on a volume:

```sh
docker run -d --name box -p 7722:7722 -v box-home:/home/cmdterm \
  --security-opt systempaths=unconfined \
  ghcr.io/codefionn/scriptschnell-term-remote
docker exec box scriptschnell-term-remote authorize 'cmdterm-hybrid-v1 AAAA... me@laptop'
docker logs box                             # the host key's fingerprint
scriptschnell-term-remote trust server:7722 --fingerprint 'SHA3-256: abcd efgh ...'
```

`serve`, `keygen`, `authorize` and `trust` print fingerprints in blocks of
four, as the app's Remote machines page shows them. `--fingerprint` takes them
with or without the spaces.

The app's terminals reach the image as on any remote machine, with sessions,
the control socket (`curl` is in the image for the agents' helper) and
socket forwards. A client's bubblewrap sandbox needs an unmasked `/proc` in
the container: `--security-opt systempaths=unconfined` for Docker,
`--security-opt unmask=/proc/*` for Podman. Without it bwrap fails with
`Can't mount proc on /proc`.

Both variants of the image carry the static proxy bridges for x86_64 and
aarch64 in `/usr/local/bin` (`scriptschnell-term-proxy-bridge-x86_64`,
`-aarch64`), which run on any C library. The server copies the one for a
host's architecture to SSH hosts, and containers and pods on nodes of either
architecture can take theirs from there, also by mounting the image.

Signatures: every release has `oci-image.json`, which names the image's
digest, and its GPG signature `oci-image.json.asc` from the release key that
signs the AppImage (`packaging/oci/sign-release.sh` on a local machine). The
release workflow tags only that digest. To check an image yourself, download
both files from the release and pull by the digest it prints:

```sh
packaging/oci/verify-image.sh oci-image.json
```

## Kubernetes

`scriptschnell-term-remote operator` serves a remote machine for every
`RemoteMachine` resource (`packaging/kubernetes/crd.yaml`, group
`scriptschnell-term.codefionn.eu`). Install the CRD and the operator from a
release, with the image pinned to its signed digest:

```sh
kubectl apply -f https://github.com/codefionn/scriptschnell-term/releases/latest/download/kubernetes.yaml
```

`packaging/kubernetes/machine.yaml` is an example machine. For each one the
operator keeps:

- a Secret `NAME-host-key` with the host key it made, so the key outlives the
  pod and the machine's status shows its fingerprint, and the key of the
  server's vault (`vault.key`), added to older Secrets on the next pass;
- a ConfigMap `NAME` with `authorized_keys` from `spec.authorizedKeys` and
  `server.json` from `spec.server`, mounted with the key at
  `/etc/scriptschnell-term-remote` (`serve --server-dir`). Keys apply to the
  next login; a `server.json` change restarts the pod;
- a volume `NAME-home` for `/home/cmdterm` (`spec.storage`, 10Gi by default),
  made once and kept when the machine is deleted unless `storage.keep` is
  false;
- a Service `NAME` on port 7722 (`spec.service`: ClusterIP, NodePort or
  LoadBalancer);
- a StatefulSet `NAME` of one pod running `serve` as uid 10000.

Which nodes run the pod: `nodeSelector`, `tolerations` (to run on tainted
nodes), `affinity`, `runtimeClassName` (such as gVisor or Kata) and
`priorityClassName` go into the pod as they are, and `architectures`, such as
`[arm64]`, adds a `kubernetes.io/arch` requirement to every required node
affinity term. The image is built for amd64 and arm64.

Every object but the volume belongs to the machine and goes with it. The
status has `phase` (Ready, Pending, Suspended or Failed with a `message`),
`fingerprint`, `publicKey`, `address` and `url`:

```sh
kubectl get rmachine dev -o wide
kubectl port-forward svc/dev 7722:7722      # for a ClusterIP Service
scriptschnell-term-remote trust localhost:7722 \
  --fingerprint "$(kubectl get rmachine dev -o jsonpath='{.status.fingerprint}')"
scriptschnell-term cmdterm://localhost:7722/home/cmdterm
```

The pods get their own user namespace (`hostUsers: false`) with an unmasked
`/proc`, which bubblewrap needs for clients' sandboxes. That takes Kubernetes
1.33 or later with a runtime and kernel that support it; elsewhere set
`spec.hostUsers: true`, and terminals there cannot be sandboxed. A pod
restart, such as from a `server.json` change or a node drain, ends its
sessions, since they live in the server process.

The operator lists every machine every 30 seconds (`--resync-secs`) and
watches for changes in between, writing objects with server-side apply.
`--namespace` limits it to one namespace. Outside a cluster it runs against
`kubectl proxy` with `--api-server http://127.0.0.1:8001`. It runs one
replica, as it elects no leader.

## Firecracker VMs

The quickest way to VMs is a ready-made image, built without root:

```sh
scriptschnell-term-remote image ubuntu      # or alpine
scriptschnell-term vm://ubuntu/~/           # a VM called ubuntu or ubuntu-<anything> uses it
```

The settings' Virtual machines page has the same as a Set up button per image.
`image` downloads the firecracker binary and a Firecracker CI kernel (6.1)
into `remote/images/` of the data directory once — both pinned to an exact
version in the source with a SHA-256 that is verified after the download and
before the binary is ever run, and the base container image pinned by digest —
builds the root filesystem from it with podman or docker (`--engine`), and packs it with
`fakeroot mkfs.ext4 -d`. The guest agent goes into `/opt/cmdterm` with the
C libraries it was linked against and runs through that dynamic loader, so
it works on Alpine's musl as well as on any glibc. The image's `/sbin/init`
mounts the basics, sets DNS from `cmdterm.dns=` on the kernel command line
and starts the agent. Then `image` adds the image to `server.json`: the
binary, kernel and a disk folder if none are set, `images.<name>`,
`default_image` unless a hand-made `rootfs` is the default, and
`user_network` when pasta is installed. The first build takes about a
minute, later ones about 20 to 30 seconds.

This was checked on a real machine: Alpine and Ubuntu VMs booted and ran
their first command in about a second, git and gcc ran inside, and
`curl https://github.com` worked through the user network.

### server.json

For your own images, write the `firecracker` section of `server.json` by hand:

```json
{
  "offer_host": false,
  "share_projects": true,
  "web_links_vm_only": true,
  "allow_jump": true,
  "detached_secs": 86400,
  "sign_wait_secs": 600,
  "firecracker": {
    "binary": "/usr/local/bin/firecracker",
    "kernel": "/var/lib/cmdterm/vmlinux",
    "rootfs": "/var/lib/cmdterm/rootfs.ext4",
    "state_dir": "/var/lib/cmdterm/vms",
    "vcpus": 2,
    "mem_mib": 2048,
    "idle_secs": 1800,
    "max_vms": 8,
    "network": [
      { "tap": "fc-tap0", "guest_ip": "172.16.0.2::172.16.0.1:255.255.255.0::eth0:off" }
    ]
  },
  "vault": { "remote": "store.example:7722" }
}
```

`vault.remote` keeps the vault on another server, see [Vault](#vault).
`sign_wait_secs` is how long a signature in a client's sandbox waits for the client,
see [Signing](#signing).

`images` maps names to more root filesystems. A new VM whose name is an
image name, or an image name and a dash, starts from that image, the longest
match winning. Other VMs start from `default_image` if set, else `rootfs`.
The VM records its image in `image` next to its disk.

`offer_host: false` turns the server into a pure compute provider. A client
selects a VM with `?vm=name`. `web_links_vm_only: true` does the same for the
web servers in `links.json`, whatever `offer_host` says: a linked scriptschnell-term-web
then serves its browsers only VMs. Each client key gets its own VMs under
`state_dir/<key id>/<name>/`, and each VM starts with a copy of `rootfs` that
it keeps between boots (reflinked where the filesystem allows). The server
boots a VM on first use. Concurrent channels share the VM, and it stops after
`idle_secs` without any. The server itself needs access to `/dev/kvm`.

VMs have no network unless one of two things is set. `network` lists tap
devices the administrator created, because creating taps needs
`CAP_NET_ADMIN`. `user_network: true` needs no root: each VM's Firecracker
runs under `pasta` (from passt) in its own user and network namespace, with
a tap and a NAT inside that namespace. The guest gets 172.16.0.2 and sends
DNS to 169.254.1.1, which pasta forwards to the host's resolver. pasta runs
with `--no-map-gw`, so a VM cannot reach services that listen only on the
host's loopback; it can reach the host's network like any other program.
`pasta` sets another path to the executable.

A hand-made guest image must run the agent at boot:

```sh
scriptschnell-term-remote guest --vsock-port 7723
```

The agent serves channels over vsock without encryption, because only the
host can reach that socket.

The server does not use Firecracker's `jailer`. Run the server as its own
unprivileged user if VMs run untrusted code.

## Local VMs

The same `firecracker` section gives this machine's own user VMs, without a
server. Open `vm://name/path` in scriptschnell-term, or run
`scriptschnell-term-remote exec --local-vm name -- cmd`. `exec` talks to the local VM
daemon (`scriptschnell-term-remote vmd`) over a Unix socket in
`$XDG_RUNTIME_DIR/cmdterm-remote/`, starting it when needed. Its VMs live
under `state_dir/local/<name>/` and stop after `idle_secs` without channels;
the daemon exits once none runs, and SIGTERM stops it with its VMs. When
`server.json` changes and no VM runs, the daemon reads it again, so a new
image works without a restart. The socket directory is mode 0700, which is
the only access check.

A VM keeps its disk, but it does not see your files. Copy a project in
(`tar -c app | scriptschnell-term-remote exec --local-vm dev -- tar -x -C /root/src`)
or clone it inside if the VM has a network. Extensions can copy setup
files in with `term.copy` when the VM's project first shows
(`extensions/claude-code` does this for Claude Code).

## Tests

`cargo test -p cmdterm-remote` runs a server in-process against the real
binary. A shell script stands in for Firecracker: it serves the guest agent
on the VM's vsock socket path (`guest --unix`), which covers the boot, the
proxy and the disk lifecycle without KVM. The suite does not boot a real VM, because
that needs KVM, a kernel and an image. `cargo test -p cmdterm -- --ignored
a_ready_made_image` does: it builds the Alpine image through the app, boots
a VM and fetches a page from inside.
