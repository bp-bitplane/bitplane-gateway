#!/bin/sh
# Runs a command with BPG_DAEMON set to a freshly built daemon:
# `scripts/with-daemon.sh cargo test`. SESSIOND_SRC as in build-daemon.sh.
set -eu
BPG_DAEMON="$("$(dirname "$0")/build-daemon.sh")"
export BPG_DAEMON
exec "$@"
