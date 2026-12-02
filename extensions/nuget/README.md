# nuget

Gives sandboxed terminals NuGet's package cache and your feed logins, without the real
passwords.

## What it does

- Makes `~/.nuget/packages` and `~/.local/share/NuGet` writable in sandboxes.
- Rewrites `NuGet.Config` (`~/.nuget/NuGet/NuGet.Config` or
  `~/.config/NuGet/NuGet.Config`) with fake `ClearTextPassword` values. Encrypted
  passwords stay as they are, since only Windows can decrypt them.
- The proxy puts the real password into requests to the feed it belongs to.
- Adds a `nuget.push` guard for your feeds other than nuget.org, which already has the
  proxy's own guard.

It applies its rules when the app starts and again whenever a sandbox comes up. Press
Reload extensions after you change a login.
The Registry logins page under Accounts (Ctrl+, then Accounts, then Registry logins) lists where it
reads logins and the hosts it found logins for.

## On remote machines

The manifest says `server = true`, so the Project page of a project on a
scriptschnell-term remote machine can turn this extension on for that machine. The
extension still runs here and reads the NuGet configuration files on this machine. The server gets the real
values once, keeps them in its vault and gives its sandboxes the same fakes, which its
proxy swaps on the way out. The stand-in files go into the sandbox in the server's home
directory. Turn it on only for servers you would trust with these logins.

## Permissions

`env`, `filesystem`, `sandbox`, `secrets`, `guards`. A shipped copy has them from the start;
Revoke on its page of the settings (Ctrl+,) takes them away.

## Files

- `init.lua`: the extension.
- `manifest.toml`: its description and permissions.

scriptschnell-term replaces these files when a new version ships, unless you changed them.
