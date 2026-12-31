#!/bin/bash
# Remakes every CollabVNC app icon from artwork.png (the original logo; only
# its ∞ is used). Needs a Mac (Swift, iconutil). Writes:
#   collabvnc-tauri/icons/     icon.png, 32x32.png, 128x128*.png, icon.icns, icon.ico
#   collabvnc-server/web/      favicon.ico (also the server's and the tray's
#                              Windows icon), icon.png
#   dist/favicon.ico
#   collabvnc-tauri/gen/android/app/src/main/res/mipmap-*/ic_launcher_foreground.png
#                              the Android adaptive icon's ∞ (its dark
#                              background is drawable/ic_launcher_background.xml)
#   collabvnc-tauri/Assets.car  the macOS 26+ icon (needs Xcode's actool):
#                              AppIcon.icon here, with the ∞ as its layer
# macOS gets Apple's icon grid (a rounded square of 824 in 1024, with a
# shadow), so the Dock doesn't put it on a white plate; Windows gets a tile
# that nearly fills. Under 24 px both are just the two rings.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/out" "$WORK/icon.iconset"
swift "$HERE/make-icons.swift" "$HERE/artwork.png" "$WORK/out"
for p in "16 16x16" "32 16x16@2x" "32 32x32" "64 32x32@2x" "128 128x128" "256 128x128@2x" \
         "256 256x256" "512 256x256@2x" "512 512x512" "1024 512x512@2x"; do
    set -- $p
    cp "$WORK/out/mac-$1.png" "$WORK/icon.iconset/icon_$2.png"
done
ICONS="$ROOT/collabvnc-tauri/icons"
iconutil -c icns "$WORK/icon.iconset" -o "$ICONS/icon.icns"
# .ico files hold PNGs (Windows Vista and later).
python3 -I - "$WORK/out" "$ICONS/icon.ico" "$ROOT/collabvnc-server/web/favicon.ico" <<'PY'
import struct, sys
out, app_ico, fav_ico = sys.argv[1:4]
def ico(sizes, path):
    imgs = [open(f"{out}/win-{n}.png", "rb").read() for n in sizes]
    head, off, ent = struct.pack("<HHH", 0, 1, len(imgs)), 6 + 16 * len(imgs), b""
    for n, b in zip(sizes, imgs):
        ent += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(b), off)
        off += len(b)
    open(path, "wb").write(head + ent + b"".join(imgs))
ico([16, 20, 24, 32, 40, 48, 64, 256], app_ico)
ico([16, 24, 32, 48, 64, 256], fav_ico)
PY
# macOS 26+: the layered icon, compiled.
cp "$WORK/out/glyph.png" "$HERE/AppIcon.icon/Assets/glyph.png"
mkdir "$WORK/car"
xcrun actool "$HERE/AppIcon.icon" --compile "$WORK/car" --platform macosx --minimum-deployment-target 11.0 \
    --app-icon AppIcon --output-partial-info-plist "$WORK/car/partial.plist" >/dev/null
cp "$WORK/car/Assets.car" "$ROOT/collabvnc-tauri/Assets.car"
cp "$WORK/out/mac-1024.png" "$ICONS/icon.png"
cp "$WORK/out/mac-128.png" "$ICONS/128x128.png"
cp "$WORK/out/mac-256.png" "$ICONS/128x128@2x.png"
cp "$WORK/out/win-32.png" "$ICONS/32x32.png"
cp "$WORK/out/win-192.png" "$ROOT/collabvnc-server/web/icon.png"
cp "$ROOT/collabvnc-server/web/favicon.ico" "$ROOT/dist/favicon.ico"
RES="$ROOT/collabvnc-tauri/gen/android/app/src/main/res"
for dpi in mdpi hdpi xhdpi xxhdpi xxxhdpi; do
    cp "$WORK/out/android-$dpi.png" "$RES/mipmap-$dpi/ic_launcher_foreground.png"
done
echo "Icons written."
