# android

Lets sandboxed terminals build Android apps with Gradle. Without it a sandbox sees the
Android SDK, `~/.android` and Gradle's home read-only, and only the hosts you allowed.
So `./gradlew assembleDebug` fails: Gradle cannot write its caches or start a daemon,
the Android Gradle plugin cannot create `debug.keystore` or install a missing platform,
and `dl.google.com`, where Google's Maven repository lives, is not allowed.

## What it does

For each part below it makes the directories writable in sandboxes and allows the hosts
when the sandbox network is limited to allowed hosts. A variable moves a directory: with
`ANDROID_HOME` set, that directory becomes writable instead of the default.

| Part | Writable | Hosts |
| --- | --- | --- |
| `sdk` | `$ANDROID_HOME` or `$ANDROID_SDK_ROOT` (`~/Android/Sdk`, `~/Library/Android/sdk` on macOS, `%LOCALAPPDATA%\Android\Sdk` on Windows) | dl.google.com, dl-ssl.google.com |
| `android` | `$ANDROID_USER_HOME` (`~/.android`), except `adbkey`, which sandboxes cannot read | |
| `gradle` | `$GRADLE_USER_HOME` (`~/.gradle`), except `daemon`, which sandboxes cannot read | dl.google.com, maven.google.com, repo.maven.apache.org, repo1.maven.org, services.gradle.org, downloads.gradle.org, plugins.gradle.org, plugins-artifacts.gradle.org |
| `kotlin` | `$KONAN_DATA_DIR` (`~/.konan`) | download.jetbrains.com, cache-redirector.jetbrains.com |

Gradle distributions come from GitHub releases, which the default allowed hosts already
cover.

Gradle in a sandbox keeps its daemons apart from the host's. The extension adds
`-Dorg.gradle.daemon.registry.base` to `GRADLE_OPTS` in sandboxes: `/tmp/gradle-daemon`
on Linux, where every terminal has its own `/tmp` and its daemons end with it, and
`~/.gradle/sandbox-daemon` on macOS and Windows. A sandboxed build therefore never hands
its work to a daemon on the host, which would run it outside the sandbox, and does not
drop the host's daemons from the registry they share. The first build in each terminal
starts a daemon.

Directories that do not exist when a sandbox starts stay missing inside it. Install the
SDK and run one Gradle build outside the sandbox first, or create `~/.android` and
`~/.gradle` yourself.

It applies its rules when the app starts and again whenever a sandbox comes up.

## Devices and emulators

A sandbox has no USB devices, no `/dev/kvm` and, unless you turn on windows for
sandboxes, no display. Run the emulator and the adb server on this machine, outside the
sandbox, and forward the adb server's port into the worktree's sandbox:

```sh
sh ~/.local/share/cmdterm/control expose-host 5037
```

Then `adb devices`, `./gradlew installDebug` and `adb logcat` in the sandbox use the
host's server, its devices and its emulators. `control unexpose-host 5037` stops that. A
sandbox with the forwarded port can install apps on and run shell commands on every
device the host's adb server knows, so forward it only to worktrees you trust with them.
If `adb` already started a server of its own in the sandbox, run `adb kill-server`
there first.

## Trade-off

The host runs what a sandbox writes into these directories: SDK tools such as `adb`,
Gradle distributions, plugin and dependency jars in Gradle's caches, `gradle.properties`
and init scripts in Gradle's home. A process in the sandbox could replace one of them,
and you would run it outside the sandbox later. Turn a part off to keep its directories
read-only.

## Settings

On the extension's page of the settings (Ctrl+,):

- Disabled parts: `sdk`, `android`, `gradle` or `kotlin`. Their directories stay
  read-only and their hosts are not added.
- Additional hosts: repositories your builds use besides the ones above, such as
  `jitpack.io` or a company Maven server.
- Additional writable paths: extra directories sandboxes may write to, such as an SDK
  that a project's `local.properties` names. Paths may start with `~/`.

## On remote machines

The manifest says `server = true`, so the Project page of a project on a
scriptschnell-term remote machine can turn this extension on for that machine. Its hosts
apply to the server's proxy, and its directories in the home become writable in the
server's home, where they exist there. Directories outside the home stay read-only on
servers, and the `GRADLE_OPTS` change applies only to sandboxes on this machine.

## Permissions

`env` and `sandbox`. A shipped copy has them from the start; Revoke on its page of the
settings (Ctrl+,) takes them away.

## Files

- `init.lua`: the extension.
- `manifest.toml`: its description, permissions and settings.

scriptschnell-term replaces these files when a new version ships, unless you changed them.
To change the behavior, copy the directory under another name and turn this one off.
