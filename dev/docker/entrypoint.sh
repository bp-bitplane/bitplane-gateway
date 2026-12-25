#!/bin/sh
# Starts sshd, the user-run daemon `box` and bpg-server, all but sshd as `dev`.
set -eu

home=/home/dev
runtime="$XDG_RUNTIME_DIR"

as_dev() {
	setpriv --reuid=dev --regid=dev --init-groups \
		env -i HOME="$home" USER=dev LOGNAME=dev SHELL=/bin/bash LANG=C.UTF-8 \
		XDG_RUNTIME_DIR="$runtime" PATH=/usr/local/bin:/usr/bin:/bin "$@"
}

install -d -m 700 -o dev -g dev "$runtime"

ssh-keygen -A >/dev/null
as_dev sh -c '
	set -eu
	mkdir -p ~/.ssh ~/planes ~/.bitplane/gateway ~/.bitplane-dev
	chmod 700 ~/.ssh
	[ -f ~/.ssh/id_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -f ~/.ssh/id_ed25519
	grep -qsF "$(cat ~/.ssh/id_ed25519.pub)" ~/.ssh/authorized_keys \
		|| cat ~/.ssh/id_ed25519.pub >> ~/.ssh/authorized_keys
	chmod 600 ~/.ssh/authorized_keys
	# The gateway unpacks its daemon once per version; a rebuild keeps the version but not the bits.
	rm -rf ~/.bitplane/bin
	[ -f ~/.bitplane/gateway/config.toml ] \
		|| cp /usr/local/share/bpg-dev/config.toml ~/.bitplane/gateway/config.toml
'
/usr/sbin/sshd -o PasswordAuthentication=no -o PermitRootLogin=no \
	-o SetEnv="XDG_RUNTIME_DIR=$runtime"

as_dev sh -c 'exec bitplane-sessiond --instance box serve >>"$HOME/.bitplane-dev/box.log" 2>&1' &

exec setpriv --reuid=dev --regid=dev --init-groups \
	env -i HOME="$home" USER=dev LOGNAME=dev SHELL=/bin/bash LANG=C.UTF-8 \
	XDG_RUNTIME_DIR="$runtime" PATH=/usr/local/bin:/usr/bin:/bin RUST_LOG="${RUST_LOG:-info}" \
	BPG_ALLOWED_ORIGINS="${BPG_ALLOWED_ORIGINS:-}" \
	bpg-server --listen 0.0.0.0:7420
