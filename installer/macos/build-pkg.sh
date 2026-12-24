#!/bin/sh
# Builds the CollabVNC macOS installer: target/installer/CollabVNC-<version>-macos-universal.pkg
#
#   installer/macos/build-pkg.sh [path/to/CollabVNC.app] [path/to/collabvnc-server] [path/to/collabvnc] [path/to/collabvnc-tray]
#
# Runs on a Mac (or the release workflow's macOS runner). With no arguments it
# builds both programs as universal (Apple silicon + Intel) binaries first; pass
# an already-built .app and server binary to only pack them.
#
# The package is unsigned: Gatekeeper blocks it until it's allowed in System
# Settings -> Privacy & Security ("Open Anyway"). See installer/README.md.
set -eu
CHANNEL="${CHANNEL-alpha}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -1)"
DISPLAY_VERSION="$VERSION${CHANNEL:+-$CHANNEL}"
echo "CollabVNC $DISPLAY_VERSION"

APP="${1:-}"
SERVER="${2:-}"
CLI="${3:-}"
TRAY="${4:-}"
if [ -z "$APP" ]; then
    (cd collabvnc-tauri && cargo tauri build --target universal-apple-darwin --bundles app)
    APP="$(ls -d target/universal-apple-darwin/release/bundle/macos/*.app | head -1)"
fi
if [ -z "$SERVER" ] || [ -z "$CLI" ] || [ -z "$TRAY" ]; then
    # The server, its menu bar icon and the command-line tool (scripts, AI
    # agents), all universal.
    cargo build --release -p collabvnc-server -p collabvnc-tray -p collabvnc-cli --target aarch64-apple-darwin
    cargo build --release -p collabvnc-server -p collabvnc-tray -p collabvnc-cli --target x86_64-apple-darwin
    mkdir -p target/universal-apple-darwin/release
    SERVER=target/universal-apple-darwin/release/collabvnc-server
    CLI=target/universal-apple-darwin/release/collabvnc
    TRAY=target/universal-apple-darwin/release/collabvnc-tray
    for bin in collabvnc-server collabvnc-tray collabvnc; do
        lipo -create -output "target/universal-apple-darwin/release/$bin" \
            "target/aarch64-apple-darwin/release/$bin" \
            "target/x86_64-apple-darwin/release/$bin"
    done
fi
[ -d "$APP" ] || { echo "No app at $APP" >&2; exit 1; }
[ -f "$SERVER" ] || { echo "No server at $SERVER" >&2; exit 1; }
[ -f "$CLI" ] || { echo "No command-line tool at $CLI" >&2; exit 1; }
[ -f "$TRAY" ] || { echo "No menu bar icon at $TRAY" >&2; exit 1; }

WORK="target/installer/macos-work"
rm -rf "$WORK"
mkdir -p "$WORK/client-root/Applications" "$WORK/server-root/Applications/CollabVNC Server" \
         "$WORK/packages" "$WORK/resources"

# ---- The client: CollabVNC.app in /Applications ----
ditto "$APP" "$WORK/client-root/Applications/CollabVNC.app"
# Install to /Applications every time: by default Installer "relocates" a
# bundle to wherever a copy with the same id already is (an old build in
# Downloads, say) and updates that instead.
pkgbuild --analyze --root "$WORK/client-root" "$WORK/client-components.plist"
plutil -replace BundleIsRelocatable -bool NO "$WORK/client-components.plist"
# A running CollabVNC is quit first, so the new version replaces it cleanly
# (asked to quit, then ended after 5 s if it hasn't).
mkdir -p "$WORK/client-scripts"
cat > "$WORK/client-scripts/preinstall" <<'PRE'
#!/bin/sh
APP="/Applications/CollabVNC.app/Contents/MacOS/CollabVNC"
if pgrep -f "^$APP" >/dev/null; then
    pkill -TERM -f "^$APP"
    i=0
    while pgrep -f "^$APP" >/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i + 1)); done
    pkill -KILL -f "^$APP"
fi
exit 0
PRE
chmod 755 "$WORK/client-scripts/preinstall"
pkgbuild --root "$WORK/client-root" --component-plist "$WORK/client-components.plist" \
    --scripts "$WORK/client-scripts" \
    --identifier com.collabvnc.pkg.client --version "$VERSION" --install-location / \
    "$WORK/packages/client.pkg"

# ---- The server: a folder in /Applications with the binary and its launchers ----
SRV="$WORK/server-root/Applications/CollabVNC Server"
cp "$SERVER" "$SRV/collabvnc-server"
cp "$CLI" "$SRV/collabvnc"
cp "$HERE/Start CollabVNC Server.command" "$SRV/"
chmod 755 "$SRV/collabvnc-server" "$SRV/collabvnc" "$SRV/Start CollabVNC Server.command"
# Apple silicon refuses to run unsigned code; lipo's output needs a fresh
# ad-hoc signature (no identity, so no developer account).
codesign --force --sign - "$SRV/collabvnc-server"
codesign --force --sign - "$SRV/collabvnc"
# CollabVNC Server.app: the menu bar icon (no Dock icon), which runs the
# server next to it. macOS asks for Screen Recording and Accessibility for
# this app, rather than for Terminal.
TRAY_APP="$SRV/CollabVNC Server.app"
mkdir -p "$TRAY_APP/Contents/MacOS" "$TRAY_APP/Contents/Resources"
cp "$TRAY" "$TRAY_APP/Contents/MacOS/collabvnc-tray"
chmod 755 "$TRAY_APP/Contents/MacOS/collabvnc-tray"
cp collabvnc-tauri/icons/icon.icns "$TRAY_APP/Contents/Resources/icon.icns"
# macOS 26+ draws the icon from Assets.car (CFBundleIconName); see
# collabvnc-tauri/icons/source/make-icons.sh.
cp collabvnc-tauri/Assets.car "$TRAY_APP/Contents/Resources/Assets.car"
cat > "$TRAY_APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>CollabVNC Server</string>
    <key>CFBundleDisplayName</key><string>CollabVNC Server</string>
    <key>CFBundleIdentifier</key><string>com.collabvnc.server</string>
    <key>CFBundleExecutable</key><string>collabvnc-tray</string>
    <key>CFBundleIconFile</key><string>icon</string>
    <key>CFBundleIconName</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>12.3</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# macOS remembers Screen Recording and Accessibility by the app's designated
# requirement. An ad-hoc signature's default one is its exact hash, so every
# build (every update) would lose both and ask again; naming just the bundle
# identifier keeps them across updates.
codesign --force --sign - -r='designated => identifier "com.collabvnc.server"' "$TRAY_APP"
# Before the server is installed, its options from an earlier install go:
# the option packages that follow put back the ones ticked this time.
mkdir -p "$WORK/server-scripts"
# A running server is quit first: the menu bar icon (its server stops with
# it), and a server started from Terminal. The icon is opened again after,
# for whoever is signed in, if it was running.
cat > "$WORK/server-scripts/preinstall" <<'PRE'
#!/bin/sh
DIR="/Applications/CollabVNC Server"
TRAY="$DIR/CollabVNC Server.app/Contents/MacOS/collabvnc-tray"
STATE=/private/tmp/com.collabvnc.server-tray-was-running
rm -f "$STATE"
if pgrep -f "^$TRAY" >/dev/null; then
    : > "$STATE"
    pkill -TERM -f "^$TRAY"
fi
pkill -TERM -f "^$DIR/collabvnc-server" 2>/dev/null
i=0
while pgrep -f "^($TRAY|$DIR/collabvnc-server)" >/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i + 1)); done
pkill -KILL -f "^($TRAY|$DIR/collabvnc-server)" 2>/dev/null
rm -f "/Applications/CollabVNC Server/.require-password" \
      "/Applications/CollabVNC Server/.mcp" \
      "/Applications/CollabVNC Server/.allow-commands" \
      "/Applications/CollabVNC Server/.audio"
exit 0
PRE
chmod 755 "$WORK/server-scripts/preinstall"
cat > "$WORK/server-scripts/postinstall" <<'POST'
#!/bin/sh
STATE=/private/tmp/com.collabvnc.server-tray-was-running
[ -f "$STATE" ] || exit 0
rm -f "$STATE"
USER_NOW=$(stat -f %Su /dev/console)
[ -n "$USER_NOW" ] && [ "$USER_NOW" != root ] || exit 0
launchctl asuser "$(id -u "$USER_NOW")" sudo -u "$USER_NOW" \
    open "/Applications/CollabVNC Server/CollabVNC Server.app"
exit 0
POST
chmod 755 "$WORK/server-scripts/postinstall"
# CollabVNC Server.app stays in the folder, next to the server it runs (see
# the client above).
pkgbuild --analyze --root "$WORK/server-root" "$WORK/server-components.plist"
plutil -replace 0.BundleIsRelocatable -bool NO "$WORK/server-components.plist"
pkgbuild --root "$WORK/server-root" --component-plist "$WORK/server-components.plist" \
    --scripts "$WORK/server-scripts" \
    --identifier com.collabvnc.pkg.server --version "$VERSION" --install-location / \
    "$WORK/packages/server.pkg"

# ---- The server's options: each a marker file next to the start script ----
for opt in password:.require-password mcp:.mcp commands:.allow-commands audio:.audio; do
    name="${opt%%:*}"
    marker="${opt#*:}"
    root="$WORK/opt-$name-root/Applications/CollabVNC Server"
    mkdir -p "$root"
    : > "$root/$marker"
    pkgbuild --root "$WORK/opt-$name-root" \
        --identifier "com.collabvnc.pkg.opt.$name" --version "$VERSION" --install-location / \
        "$WORK/packages/opt-$name.pkg"
done

# ---- The combined installer, with the Client / Server choice ----
sed -e "s/@VERSION@/$VERSION/g" -e "s/@DISPLAY_VERSION@/$DISPLAY_VERSION/g" \
    "$HERE/distribution.xml" > "$WORK/distribution.xml"
sed -e "s/@DISPLAY_VERSION@/$DISPLAY_VERSION/g" "$HERE/welcome.html" > "$WORK/resources/welcome.html"
OUT="target/installer/CollabVNC-$DISPLAY_VERSION-macos-universal.pkg"
productbuild --distribution "$WORK/distribution.xml" --package-path "$WORK/packages" \
    --resources "$WORK/resources" "$OUT"
echo "Built $OUT"
