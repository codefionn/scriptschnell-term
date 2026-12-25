# claude-code

Sets up Claude Code in devcontainers, VMs and remote machines.

## What it does

When a worktree's environment comes up (a devcontainer, VM or remote machine; SSH hosts
are off by default) and `claude` is missing there, it installs Claude Code with the
official script.

Into devcontainers on this machine and local VMs it also copies your Claude Code setup from
`~/.claude`: `settings.json`, `CLAUDE.md`, `agents`, `commands`, `skills`, `hooks`,
`output-styles` and `plugins`. Caches, logs and lock files stay behind.

Remote machines and SSH hosts use the `~/.claude` they have. Nothing is copied to them or
into devcontainers that run on them.

The palette command "Claude Code: set up this environment" (`claude-code.setup`) does the
same for the active worktree on demand.

Your login is not copied unless you turn on "Copy login credentials". Copying it gives everything
that runs in the environment your Claude account. Without it, run `claude` once inside
and log in there.

## Bring files to a remote machine

To move part of your setup to a remote machine, add the machine as a compute environment
(Ctrl+,, Compute environments) and copy what you want through the control socket, or ask
an agent in a terminal on this machine to do it. For a compute environment named `box`:

```sh
control=~/.local/share/cmdterm/control
sh $control compute push box ~/.claude/CLAUDE.md '~/.claude'
sh $control compute push box ~/.claude/skills '~/.claude'
```

Quote the destination, so this machine's shell does not expand its `~`. A copied file
replaces the one the machine has.

## Settings

Change them on the extension's page of the settings (Ctrl+,, Extensions, claude-code).
They are saved under `extension_settings.claude-code` in `settings.json`.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `kinds` | list | `devcontainer`, `vm`, `remote` | Environment types to set up when they start; `ssh` is the fourth |
| `copy` | list | `settings.json`, `CLAUDE.md`, `agents`, `commands`, `skills`, `hooks`, `output-styles`, `plugins` | Files in `~/.claude` to copy into devcontainers and VMs on this machine |
| `credentials` | bool | false | Also copy `~/.claude/.credentials.json` there |
| `install` | bool | true | Run the official install script where `claude` is missing |

## Permissions

`env`, `filesystem`, `copy`, `run`. A shipped copy has them from the
start; Revoke on its page of the settings (Ctrl+,) takes them away.

## Files

- `init.lua`: the extension.
- `manifest.toml`: its description and permissions.

scriptschnell-term replaces these files when a new version ships, unless you changed them.
