# CollabVNC installers (test builds)

One installer per platform. Each asks whether to install the **client** (the
desktop app, for viewing and controlling other computers), the **server**
(shares this computer's screen), or **both**.

These builds are for testers: nothing is code-signed and there's no automatic
updating yet. To update, run a newer installer over the old one. It starts with
the parts you already have ticked and keeps your settings.

## Installing

### Windows: `CollabVNC-Setup-<version>-x64.exe`

1. Run it. SmartScreen says **"Windows protected your PC"** because the file
   isn't signed. Click **More info → Run anyway**.
2. Choose the client, the server or both. No administrator rights are needed:
   it installs to `%LOCALAPPDATA%\Programs\CollabVNC`.
3. The client needs Microsoft's WebView2 runtime. Windows 11 and up-to-date
   Windows 10 already have it; if not, the installer fetches it from Microsoft.

**Start → CollabVNC Server** puts its icon in the notification area and starts
sharing. Switch sharing on and off from the icon's menu; **Quit** stops it. The
first time it runs, Windows Firewall asks to allow it. Its data (chat, notes) is
kept in `%LOCALAPPDATA%\CollabVNC\Server`. Two more options sit under the
server:

- **Open at sign-in** opens the icon every time you sign in.
- **Full access (lock screen, Ctrl+Alt+Del)** runs the server as a Windows
  service, so viewers can use the lock screen, Ctrl+Alt+Del and UAC prompts.
  It's the one option that needs administrator rights: Windows asks. It can be
  switched on and off later from the icon's menu too. See
  [SERVER.md](../SERVER.md#full-access-on-windows-the-lock-screen-and-ctrlaltdel).

When the server is ticked, a **Server security** page follows. Everything on
it is off unless you tick it:

- **Require a password.** Type it twice. On a reinstall, leave the boxes empty
  to keep the current password, or untick the option to remove it.
- **Let AI agents connect (MCP).** The Start menu gets
  **CollabVNC Server - AI agents (MCP)**, a page with the address and the
  command to connect Claude Code. Agents use the server's password if it has
  one, and need nothing otherwise.
- **Allow commands and terminals.** For people and agents who log in with the
  password, so it needs one.

See [SERVER.md](../SERVER.md#password-ai-agents-and-commands). The
`collabvnc` command-line tool is installed with the server, as
`bin\collabvnc.exe` in the install folder.

To remove it, use **Settings → Apps → Installed apps → CollabVNC**, or
**Start → Uninstall CollabVNC**. It asks whether to delete your settings too.

### macOS: `CollabVNC-<version>-macos-universal.pkg`

One package for Apple silicon and Intel Macs.

1. Open it. macOS says it can't check the developer, because the package isn't
   signed. Open **System Settings → Privacy & Security** and click
   **Open Anyway** next to the message about the package. On macOS 14 and
   earlier you can instead Control-click the package and choose **Open**.
2. Choose the client, the server or both on the **Installation Type** step. The
   server needs macOS 12.3 or later.
3. If `CollabVNC.app` is then blocked too, allow it the same way, or run:
   ```bash
   xattr -dr com.apple.quarantine /Applications/CollabVNC.app
   ```

The **CollabVNC server** item on the **Installation Type** step has four
options under it, all off unless ticked:

- **Require a password.** CollabVNC Server asks you to choose it the first time.
- **Let AI agents connect (MCP).** The menu bar icon's **Copy the AI agent address** gives you the address. Agents need the server's password if it has one, and nothing otherwise.
- **Allow commands and terminals.**
- **Share this Mac's sound** (macOS 13 or later), ticked by default. Viewers
  hear it only after turning on the speaker in their client. Untick it to
  keep the Mac's sound private.

Installing again with a different set replaces the options, but a password,
once set, stays: remove it with `collabvnc-server --clear-password`.

The server is in **Applications → CollabVNC Server**. Open **CollabVNC Server**
in that folder: its icon appears in the menu bar and it starts sharing. Switch
sharing on and off from the icon's menu, where **Open at sign-in** is too;
**Quit** stops it. The first time, macOS asks for **Screen Recording** and
**Accessibility** permission for CollabVNC Server. Allow both, then switch
sharing off and on again (see [MACOS.md](../MACOS.md#permissions)). If the
installer asked for a password, the icon asks you to choose it first.

**Start CollabVNC Server** is still there for running it in a Terminal window
instead.

To remove it, drag `CollabVNC.app` and the `CollabVNC Server` folder from
Applications to the Bin.

### Android: `CollabVNC-<version>-android-arm64.apk`

The client only, for Android 10 or later on a 64-bit ARM phone or tablet.

1. Open the file on the phone (download it there, or copy it across).
2. Android asks to allow installing apps from your browser or file manager:
   allow it for that app, then tap **Install**.
3. To add a computer, open its server menu and choose **Connect a phone…**,
   then in the app tap **Add → Scan QR code**. Computers on the same network
   are also listed under **Add**.

Test builds that weren't signed with the project's key can't update each
other: uninstall the old one first (your connections go with it).

### Updating

Run the new installer over the old one; there's no need to quit anything
first. Both installers close what's running from the old install: the
CollabVNC app (asked to quit, then ended after 5 seconds) and the server
(its icon, and on macOS a server started from Terminal). If the server's
icon was running, it's opened again afterwards, and sharing carries on as it
was. On Windows, the installer only asks you to close something if it
couldn't (a copy another user is running, say). With full access on, the
service moves to the new version too, which needs administrator rights:
Windows asks once during the update.

## Building

### Windows

Needs Rust with the MSVC toolchain and [NSIS 3](https://nsis.sourceforge.io)
(`winget install NSIS.NSIS`). From the repository root:

```powershell
powershell -ExecutionPolicy Bypass -File installer\windows\build.ps1
```

That builds both programs in release mode and writes
`target\installer\CollabVNC-Setup-<version>-alpha-x64.exe`. Options:

- `-SkipBuild` packs the exes already in `target\release`.
- `-Channel ""` leaves the `-alpha` suffix off.
- `-Makensis <path>` uses a `makensis.exe` that isn't on PATH or in Program Files.

The installer itself is [`windows/collabvnc.nsi`](windows/collabvnc.nsi).

### macOS

On a Mac with Xcode's command-line tools, both Rust Apple targets and the
Tauri 2 CLI (see [MACOS.md](../MACOS.md#build)):

```bash
sh installer/macos/build-pkg.sh
```

That writes `target/installer/CollabVNC-<version>-alpha-macos-universal.pkg`.
The Client / Server choice is defined in
[`macos/distribution.xml`](macos/distribution.xml).

### Android

Needs the Android SDK (platform-tools, a platform and build-tools) and NDK,
Java 17, the Rust target `aarch64-linux-android` and the Tauri 2 CLI. Set
`JAVA_HOME`, `ANDROID_HOME` and `NDK_HOME`, then:

```bash
cd collabvnc-tauri
cargo tauri android build --apk --target aarch64
```

The Android project is committed under `gen/android`: the manifest, and
`MainActivity.kt` and `SessionService.kt` (the multicast lock for finding
servers, and staying connected in the background) are CollabVNC's own. Don't
re-run `cargo tauri android init` over it.

The APK under `gen/android/app/build/outputs/apk` is unsigned; sign it with
`apksigner` to install it. `cargo tauri android dev` runs it on a connected
phone instead.

### Releases

[`.github/workflows/release.yml`](../.github/workflows/release.yml) builds the
installers on GitHub's Windows and macOS runners, and the Android APK on Linux:

- **Push a version tag** (`v0.0.9-alpha`) to get a **draft pre-release** with
  the installers attached. Check it, then publish it.
- **Run it by hand** (Actions → Release installers → Run workflow) to build the
  installers as workflow artifacts only.

The repository is private, so only people with access to it can download the
release files.

The version comes from `Cargo.toml` (`[workspace.package]`); bump it there and
in `collabvnc-tauri/tauri.conf.json` before tagging.
