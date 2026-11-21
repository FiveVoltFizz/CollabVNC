#!/bin/sh
# Starts the CollabVNC server in this Terminal window. Close the window or press
# Ctrl+C to stop sharing. Extra arguments go to the server (see SERVER.md).
#
# macOS gives Screen Recording and Accessibility permission to the app that
# starts the server, here Terminal: allow both for Terminal in System Settings ->
# Privacy & Security the first time, then run this again.
DATA="$HOME/Library/Application Support/CollabVNC/Server"
mkdir -p "$DATA"
cd "$DATA" || exit 1
exec "$(dirname "$0")/collabvnc-server" --data-dir "$DATA" "$@"
