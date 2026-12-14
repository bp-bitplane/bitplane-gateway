# syntax=docker/dockerfile:1.7
# A dev gateway: bpg-server with a local instance and a user-run host reached
# over ssh, built from the plane's sibling checkouts. The build context is the
# plane root; see README.md.

FROM rust:1-bookworm AS build
ARG ZIG_VERSION=0.15.2
ARG RUST_TOOLCHAIN=1.98.1
RUN apt-get update \
	&& apt-get install -y --no-install-recommends xz-utils \
	&& rm -rf /var/lib/apt/lists/*
RUN arch="$(uname -m)" \
	&& curl -fsSL "https://ziglang.org/download/${ZIG_VERSION}/zig-${arch}-linux-${ZIG_VERSION}.tar.xz" \
	| tar -xJ -C /opt \
	&& ln -s "/opt/zig-${arch}-linux-${ZIG_VERSION}/zig" /usr/local/bin/zig
RUN rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal -c rustfmt -c clippy

WORKDIR /src
COPY bitplane-protocol bitplane-protocol
COPY bitplane-sessiond bitplane-sessiond
COPY bitplane-cli bitplane-cli
COPY bitplane-gateway bitplane-gateway

# The vendored ghostty comes from the host checkout (scripts/vendor-ghostty.sh
# there); each repo's gitignored .cargo/config.toml points at the sibling protocol.
ENV CARGO_TARGET_DIR=/target \
	GHOSTTY_SOURCE_DIR=/src/bitplane-sessiond/vendor/ghostty
RUN --mount=type=cache,target=/usr/local/cargo/registry \
	--mount=type=cache,target=/usr/local/cargo/git \
	--mount=type=cache,target=/root/.cache/zig \
	--mount=type=cache,target=/target \
	set -eu; \
	test -f "$GHOSTTY_SOURCE_DIR/build.zig" \
		|| { echo "run bitplane-sessiond/scripts/vendor-ghostty.sh on the host first" >&2; exit 1; }; \
	mkdir -p /out; \
	(cd bitplane-sessiond && cargo build --release --bin bitplane-sessiond); \
	cp /target/release/bitplane-sessiond /out/; \
	(cd bitplane-cli && cargo build --release --bin bp); \
	cp /target/release/bp /out/; \
	(cd bitplane-gateway && BPG_DAEMON=/out/bitplane-sessiond cargo build --release --bin bpg-server); \
	cp /target/release/bpg-server /out/

FROM debian:bookworm-slim
RUN apt-get update \
	&& apt-get install -y --no-install-recommends \
		bash ca-certificates git less openssh-client openssh-server procps tini vim-tiny \
	&& rm -rf /var/lib/apt/lists/* \
	&& useradd -m -s /bin/bash -u 1000 dev \
	&& mkdir -p /run/sshd
# No systemd login: sessiond's sockets and pidfiles go here, for exec'd shells too.
ENV XDG_RUNTIME_DIR=/run/user/1000
COPY --from=build /out/ /usr/local/bin/
COPY bitplane-gateway/dev/docker/config.toml /usr/local/share/bpg-dev/config.toml
COPY bitplane-gateway/dev/docker/entrypoint.sh /usr/local/bin/bpg-dev-entrypoint
EXPOSE 7420
# -g: `docker stop` reaches the hand-started daemon too, so it saves its sessions.
ENTRYPOINT ["tini", "-g", "--", "bpg-dev-entrypoint"]
