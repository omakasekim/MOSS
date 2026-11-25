#!/bin/sh
# Configure the ordinary login account for MOSS seat access.
# This helper changes group membership only for the seatd profile.
set -eu

usage() {
    echo "Usage: $0 seatd|elogind USER" >&2
    exit 2
}

[ "$#" -eq 2 ] || usage
profile=$1
account=$2
[ "$account" != root ] || { echo "MOSS must run as an ordinary user, not root." >&2; exit 1; }
id "$account" >/dev/null 2>&1 || { echo "Unknown account: $account" >&2; exit 1; }

case "$profile" in
    seatd)
        [ "$(id -u)" -eq 0 ] || { echo "Run as root to adjust account groups." >&2; exit 1; }
        if ! getent group seat >/dev/null 2>&1; then
            groupadd --system seat
        fi
        usermod -aG seat "$account"
        echo "Added $account to seat. Log out and back in before testing MOSS."
        echo "Keep moss, moss-hud, moss-launch, and mossctl free of setuid bits and file capabilities."
        ;;
    elogind)
        echo "No video/input group change was made for elogind."
        echo "Configure MOSS/libseat to use the active elogind session and verify device access from that local session."
        echo "Do not add broad device groups unless your tested BLFS setup proves they are required."
        ;;
    *) usage ;;
esac
