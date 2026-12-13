---
status: accepted
date: 2026-12-13
---

# Daemon updates are manual

A daemon update (protocol glossary) happens only when a user asks for it. Connecting to a host never updates its daemon, even when the gateway embeds a newer version: the running instance keeps serving as long as its protocol range overlaps the gateway's. The user updates from the host's Session daemon card in cc, which calls `gateway.hosts.restart` (ADR 0037). A restart always starts the gateway's version, and that new instance hands over the old one (sessiond ADR 0035).

This replaces the exact version match of [How a host is bootstrapped](https://github.com/bp-bitplane/bitplane-gateway/issues/2) with protocol compatibility, the rule cc and the gateway already follow ([How cc gets a gateway, and who owns the local daemon](https://github.com/bp-bitplane/bitplane-cc/issues/62)). With an exact match, upgrading a gateway would restart every session on every host the next time each one connects, ending agent turns and builds without asking anyone.

**The bridge.** `<gateway version>/bitplane-sessiond stdio` first bridges to a running instance whose protocol range overlaps its own, newest version first. It starts its own version only when no such instance runs. The gateway still installs its version's binaries when the bridge fails, as before, so the bridge can always run.

**Behind.** `gateway.hello` advertises `daemonVersion`, the version of the daemon it embeds. A host's daemon is behind when its `hello.daemon.version` is lower. The gateway keeps relaying host connections byte for byte and never parses the daemon's `hello`. A daemon newer than the gateway's version is not behind and gets no update.

**cc.** The Session daemon card shows the running version and, when the daemon is behind, "Update available: <version>". Its Restart button then reads **Update** and calls the same method. The confirmation is the restart confirmation (running sessions, busy agents) titled "Update restarts N sessions", and the update shows as "Restarting daemon…". A host that is behind gets a quiet mark in the host filter and on the card, never a modal or toast. `local` is no exception: cc replaces its auto-started local gateway without asking, because that no longer restarts the daemon, and the local daemon updates from its card like any other host's.

## Considered Options

- **Update automatically on connect** (ADR 0035 as written). Rejected: a gateway upgrade would silently restart every session on every host.
- **Compare builds** (`hello.daemon.build`, as cc ADR 0036 does locally). Rejected: releases bump the version, and the version is what the user reads.
- **The gateway parses the daemon `hello` and reports the version in `gateway.hosts.watch`.** Rejected: the gateway stays a byte relay on host connections, and cc already sees the `hello`.
- **A separate Update button next to Restart.** Rejected: both would call `gateway.hosts.restart`.

## Consequences

- Amended by ADR 0039: only gateway-run hosts (in M2, the local host) are updated, through `gateway.hosts.restart { id, update: true }`; user-run hosts show no "behind" mark; `stdio` picks the instance by sending `hello` to each running one, newest first.
- Amends sessiond ADR 0035: its "through the gateway this happens automatically on connect" now reads "on a daemon restart".
- Amends [How cc gets a gateway, and who owns the local daemon](https://github.com/bp-bitplane/bitplane-cc/issues/62): replacing the local gateway no longer asks "Update restarts N sessions"; the card's Update does.
- Several hosts can run different daemon versions behind one gateway.
- Not decided: a running daemon whose protocol range doesn't overlap the gateway's. It gets decided when the protocol first breaks.
- Decided in [Upgrading a host's daemon from the Session daemon card](https://github.com/bp-bitplane/bitplane-gateway/issues/8).
