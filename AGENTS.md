# bitplane-gateway

Host registry and router (`bpg-server`): runs the `bitplane-sessiond` daemon on its own machine, reaches daemons on other hosts over ssh, and relays clients to each by host id.

## Agent skills

### Issue tracker

GitHub issues across the `bp-bitplane` repos, collected on org Project #1; cross-cutting work goes in `bitplane-protocol`. See `docs/agents/issue-tracker.md`.

### Domain docs

The docs and glossary are in `bitplane-docs`; ADRs are in `docs/adr/`. See `docs/agents/domain.md`.

### User docs

Concepts, guides and reference live under `docs/gateway/` in [bitplane-docs](https://github.com/bp-bitplane/bitplane-docs). Each reference page carries a status admonition under its `# ` heading: `:::implemented`, `:::in-progress` (body names what is missing) or `:::not-implemented`.

A change in behaviour includes a `bitplane-docs` PR that updates its page and the page's admonition.

## Building against local checkouts

`bitplane-protocol` is a git dependency pinned by `rev`. To build against the plane's sibling checkout, create the gitignored `.cargo/config.toml`:

```toml
[patch."https://github.com/bp-bitplane/bitplane-protocol"]
bitplane-protocol = { path = "../bitplane-protocol/crates/bitplane-protocol" }
```

The patch rewrites `Cargo.lock`; never commit that version.

## The embedded daemon

`bpg-server` embeds the `bitplane-sessiond` its local instances run, named by `BPG_DAEMON` at build time; without it every local instance fails with `error { phase: install }`. `scripts/with-daemon.sh cargo test` builds the daemon at the rev in `sessiond.rev` and runs the command with `BPG_DAEMON` set; `SESSIOND_SRC=local` builds `../bitplane-sessiond` instead. Building the daemon needs Zig 0.15.2 (see sessiond's `docs/build.md`).

## Tests

The tests drive a real `bpg-server` over its WebSocket surface (`tests/harness`): a temporary `HOME` (the `BITPLANE_HOME_DIR`) and runtime dir, `config.toml` written per test, `/ws` and `/ws/hosts/<id>` spoken to by a WS client. They need `BPG_DAEMON`.
