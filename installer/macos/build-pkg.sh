#!/bin/sh
# Builds the CollabVNC macOS installer: target/installer/CollabVNC-<version>-macos-universal.pkg
#
#   installer/macos/build-pkg.sh [path/to/CollabVNC.app] [path/to/collabvnc-server] [path/to/collabvnc]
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
if [ -z "$APP" ]; then
    (cd collabvnc-tauri && cargo tauri build --target universal-apple-darwin --bundles app)
    APP="$(ls -d target/universal-apple-darwin/release/bundle/macos/*.app | head -1)"
fi
if [ -z "$SERVER" ] || [ -z "$CLI" ]; then
    # The server and the command-line tool (scripts, AI agents), both universal.
    cargo build --release -p collabvnc-server -p collabvnc-cli --target aarch64-apple-darwin
    cargo build --release -p collabvnc-server -p collabvnc-cli --target x86_64-apple-darwin
    mkdir -p target/universal-apple-darwin/release
    SERVER=target/universal-apple-darwin/release/collabvnc-server
    CLI=target/universal-apple-darwin/release/collabvnc
    for bin in collabvnc-server collabvnc; do
        lipo -create -output "target/universal-apple-darwin/release/$bin" \
            "target/aarch64-apple-darwin/release/$bin" \
            "target/x86_64-apple-darwin/release/$bin"
    done
fi
[ -d "$APP" ] || { echo "No app at $APP" >&2; exit 1; }
[ -f "$SERVER" ] || { echo "No server at $SERVER" >&2; exit 1; }
[ -f "$CLI" ] || { echo "No command-line tool at $CLI" >&2; exit 1; }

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
pkgbuild --root "$WORK/client-root" --component-plist "$WORK/client-components.plist" \
    --identifier com.collabvnc.pkg.client --version "$VERSION" --install-location / \
    "$WORK/packages/client.pkg"

# ---- The server: a folder in /Applications with the binary and its launcher ----
SRV="$WORK/server-root/Applications/CollabVNC Server"
cp "$SERVER" "$SRV/collabvnc-server"
cp "$CLI" "$SRV/collabvnc"
cp "$HERE/Start CollabVNC Server.command" "$SRV/"
chmod 755 "$SRV/collabvnc-server" "$SRV/collabvnc" "$SRV/Start CollabVNC Server.command"
# Apple silicon refuses to run unsigned code; lipo's output needs a fresh
# ad-hoc signature (no identity, so no developer account).
codesign --force --sign - "$SRV/collabvnc-server"
codesign --force --sign - "$SRV/collabvnc"
# Before the server is installed, its options from an earlier install go:
# the option packages that follow put back the ones ticked this time.
mkdir -p "$WORK/server-scripts"
cat > "$WORK/server-scripts/preinstall" <<'PRE'
#!/bin/sh
rm -f "/Applications/CollabVNC Server/.require-password" \
      "/Applications/CollabVNC Server/.mcp" \
      "/Applications/CollabVNC Server/.allow-commands" \
      "/Applications/CollabVNC Server/.audio"
exit 0
PRE
chmod 755 "$WORK/server-scripts/preinstall"
pkgbuild --root "$WORK/server-root" --scripts "$WORK/server-scripts" \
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
