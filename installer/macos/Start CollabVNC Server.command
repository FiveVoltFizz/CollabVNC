#!/bin/sh
# Starts the CollabVNC server in this Terminal window. Close the window or press
# Ctrl+C to stop sharing. Extra arguments go to the server (see SERVER.md).
#
# macOS gives Screen Recording and Accessibility permission to the app that
# starts the server, here Terminal: allow both for Terminal in System Settings ->
# Privacy & Security the first time, then run this again.
#
# The installer's server options leave marker files next to this script:
#   .require-password  ask for a password the first time (then it's kept)
#   .mcp               let AI agents connect (MCP)
#   .allow-commands    allow commands and terminals
#   .audio             offer this Mac's sound (macOS 13 or later); without it
#                      the server runs with --no-audio
DATA="$HOME/Library/Application Support/CollabVNC/Server"
HERE="$(cd "$(dirname "$0")" && pwd)"
SERVER="$HERE/collabvnc-server"
mkdir -p "$DATA"
cd "$DATA" || exit 1

if [ -f "$HERE/.require-password" ] && [ ! -f "$DATA/login.json" ]; then
    echo "This server is set up to require a password. Choose it now:"
    echo "everyone connecting is asked for it, once per connection."
    "$SERVER" --data-dir "$DATA" --set-password || exit 1
    echo
fi

set -- --data-dir "$DATA" "$@"
if [ -f "$HERE/.mcp" ]; then
    set -- "$@" --mcp
    echo "AI agents (MCP): http://$(hostname):8080/mcp"
    if [ -f "$DATA/login.json" ]; then
        echo "  with the server's password, in the header  Authorization: Bearer <password>"
    else
        echo "  no password needed"
    fi
    echo
fi
if [ -f "$HERE/.allow-commands" ]; then
    set -- "$@" --allow-commands
fi
if [ -f "$HERE/.audio" ]; then
    echo "Offering this Mac's sound to viewers who turn it on (port 5903)."
    echo
else
    set -- "$@" --no-audio
fi
exec "$SERVER" "$@"
