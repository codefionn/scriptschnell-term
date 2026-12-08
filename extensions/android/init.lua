-- Lets sandboxed terminals build Android apps. Without it a sandbox sees the
-- Android SDK, ~/.android and Gradle's home read-only, so Gradle cannot keep
-- its caches, the Android Gradle plugin cannot install a missing platform or
-- create the debug keystore, and Google's Maven repository is not an allowed
-- host.
--
-- What a sandbox writes here, the host runs later outside the sandbox: SDK
-- tools, Gradle distributions, plugin jars. Turn parts off on the extension's
-- page of the settings (Ctrl+,) to keep their directories read-only.

local settings = term.settings()

local function env(name)
  local value = os.getenv(name)
  if value and value ~= "" then
    return value
  end
  return nil
end

local home = env("HOME") or env("USERPROFILE") or ""

-- ANDROID_SDK_ROOT is deprecated but still set on many machines. Without
-- either, the place Android Studio installs the SDK to.
local function sdk_home()
  local dir = env("ANDROID_HOME") or env("ANDROID_SDK_ROOT")
  if dir then
    return dir
  end
  if term.os == "macos" then
    return "~/Library/Android/sdk"
  elseif term.os == "windows" then
    local appdata = env("LOCALAPPDATA")
    return appdata and (appdata .. "/Android/Sdk")
  end
  return "~/Android/Sdk"
end

-- Where adb, the emulator and the Android Gradle plugin keep their files:
-- debug.keystore, adbkey, AVDs.
local function user_home()
  local dir = env("ANDROID_USER_HOME")
  if dir then
    return dir
  end
  local prefs = env("ANDROID_PREFS_ROOT") or env("ANDROID_SDK_HOME")
  if prefs then
    return prefs .. "/.android"
  end
  return "~/.android"
end

local gradle_home = env("GRADLE_USER_HOME")

-- Gradle clients find daemons through the registry in the daemon directory.
-- A sandbox gets one of its own, so it neither drops the host's daemons
-- from the shared registry nor hands a build to a daemon in another sandbox
-- or on the host. With bubblewrap, /tmp is private to each terminal, whose
-- daemons end with it.
local function daemon_dir()
  if term.os == "linux" then
    return "/tmp/gradle-daemon"
  end
  return (gradle_home or (home .. "/.gradle")) .. "/sandbox-daemon"
end

local function gradle_opts()
  local opts = env("GRADLE_OPTS")
  local own = "-Dorg.gradle.daemon.registry.base=" .. daemon_dir()
  return opts and (opts .. " " .. own) or own
end

local function parts()
  local gradle = gradle_home or "~/.gradle"
  local android = user_home()
  return {
    {
      name = "sdk",
      writable = { sdk_home() },
      hosts = { "dl.google.com", "dl-ssl.google.com" },
    },
    {
      name = "android",
      writable = { android },
      -- The key the host's adb server signs in to devices with.
      hidden = { android .. "/adbkey" },
    },
    {
      name = "gradle",
      writable = { gradle },
      hidden = { gradle .. "/daemon" },
      vars = { GRADLE_OPTS = gradle_opts() },
      hosts = {
        "dl.google.com",
        "maven.google.com",
        "repo.maven.apache.org",
        "repo1.maven.org",
        "services.gradle.org",
        "downloads.gradle.org",
        "plugins.gradle.org",
        "plugins-artifacts.gradle.org",
      },
    },
    {
      -- Kotlin/Native toolchains for Kotlin Multiplatform projects.
      name = "kotlin",
      writable = { env("KONAN_DATA_DIR") or "~/.konan" },
      hosts = { "download.jetbrains.com", "cache-redirector.jetbrains.com" },
    },
  }
end

local function append(list, item)
  for _, have in ipairs(list) do
    if have == item then
      return
    end
  end
  list[#list + 1] = item
end

local function rules()
  local off = {}
  for _, name in ipairs(settings.off) do
    off[name] = true
  end
  local rules = { hosts = {}, writable = {}, hidden = {}, vars = {} }
  for _, part in ipairs(parts()) do
    if not off[part.name] then
      for _, path in ipairs(part.writable) do
        append(rules.writable, path)
      end
      for _, path in ipairs(part.hidden or {}) do
        append(rules.hidden, path)
      end
      for _, host in ipairs(part.hosts or {}) do
        append(rules.hosts, host)
      end
      for name, value in pairs(part.vars or {}) do
        rules.vars[name] = value
      end
    end
  end
  for _, host in ipairs(settings.hosts) do
    append(rules.hosts, host)
  end
  for _, path in ipairs(settings.writable) do
    append(rules.writable, path)
  end
  return rules
end

local function apply()
  local ok, error = pcall(function()
    term.sandbox(rules())
  end)
  if not ok then
    term.notify("android: " .. tostring(error), "warning")
  end
end

apply()

-- Pick up moved homes when a worktree turns its sandbox on.
term.on("environment_ready", function(e)
  if e.kind == "sandbox" then
    apply()
  end
end)
