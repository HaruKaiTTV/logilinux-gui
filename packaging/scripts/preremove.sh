#!/bin/sh
set -e

if command -v systemctl >/dev/null 2>&1; then
  systemctl --global disable logilinux-daemon.service || true
fi

pkill -TERM -f "logilinux-gui.*--daemon" >/dev/null 2>&1 || true
