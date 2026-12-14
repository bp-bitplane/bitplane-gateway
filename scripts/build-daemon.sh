#!/bin/sh
# Builds the bitplane-sessiond the gateway embeds and prints its path, for
# BPG_DAEMON. Builds ../bitplane-sessiond when SESSIOND_SRC=local, a checkout
# at SESSIOND_SRC when set, else the rev in sessiond.rev fetched into target/.
set -eu
cd "$(dirname "$0")/.."

locked=--locked
case "${SESSIOND_SRC:-}" in
local)
	# Its own gitignored [patch] may point at a local protocol checkout.
	src="$(cd ../bitplane-sessiond && pwd)"
	locked=
	;;
"")
	rev="$(cat sessiond.rev)"
	src=target/sessiond-src
	if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null || true)" != "$rev" ]; then
		rm -rf "$src"
		mkdir -p "$src"
		git -C "$src" init --quiet
		git -C "$src" fetch --quiet --depth 1 https://github.com/bp-bitplane/bitplane-sessiond.git "$rev"
		git -C "$src" -c advice.detachedHead=false checkout --quiet FETCH_HEAD
	fi
	src="$(cd "$src" && pwd)"
	;;
*) src="$(cd "$SESSIOND_SRC" && pwd)" ;;
esac

out="$(pwd)/target/daemon"
(cd "$src" && scripts/build-env.sh cargo build --quiet $locked --release --bin bitplane-sessiond) >&2
mkdir -p "$out"
cp "$src/target/release/bitplane-sessiond" "$out/"
echo "$out/bitplane-sessiond"
