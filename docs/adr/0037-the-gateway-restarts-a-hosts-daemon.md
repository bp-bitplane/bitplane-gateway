---
status: accepted
date: 2026-12-13
---

# The gateway restarts a host's daemon

A daemon restart (protocol glossary) goes through the gateway: a client calls `gateway.hosts.restart { id }` on its gateway connection, and the gateway stops the host's daemon and starts it again itself. It is the first daemon lifecycle method on the gateway; M3 extends the same `gateway.hosts.*` namespace with starting and stopping daemon instances.

**The sequence.** The host's status becomes `restarting` in `gateway.hosts.watch`. The gateway runs `<its version>/bitplane-sessiond shutdown --restore` on the host, over system SSH or directly for `local`, so it needs no daemon protocol client. Once that returns it closes the host's host connections with `4004` and opens a `stdio` bridge, which starts the daemon (`connecting` → `ready`). The call resolves on `ready`, or fails with the host's `error { phase, message }`.

**Edge cases.**
- On an `idle` or `error` host there is nothing to stop, and the restart starts the daemon, bootstrapping as on any connect.
- A restart requested while one is running joins it and resolves with it.
- The gateway always starts its own version; a daemon of another version still running is handed over (sessiond ADR 0035), so a restart also upgrades.
- `shutdown --restore` gets 30 s. On a timeout or a non-zero exit the host goes to `error { phase: shutdown }` and the call fails. The gateway never kills the daemon: that could lose the `sessions.json` write, and the user can retry.

**sessiond.** `stdio` auto-start waits up to 5 s while the version's pidfile lock is held with no socket behind it, so a connect during the old instance's exit doesn't fail with `AlreadyRunning`.

**cc.** The restart is offered on each host's Session daemon card in Settings, keyed by (gateway URL, host id), and from a hint wherever a module shows as unavailable. Both ask through the existing confirmation listing running sessions and busy agents. Every client, not only the one that asked, shows "Restarting daemon…" from the `restarting` status and the `4004` close, reconnects without backoff, and reattaches as on a new `instance`.

## Considered Options

- **`daemon.shutdown { restore: true }` over the host connection**, with the client's reconnect starting the daemon through `stdio`. No new gateway method, but M3 needs gateway-side lifecycle methods anyway, other clients would see only an unexplained drop, and a connect racing the old instance's exit would fail.
- **`gateway.hosts.{start,stop,restart}` in M2.** Rejected: M2 has no use for a bare start or stop; M3 adds them under the same namespace.
- **The gateway speaks the daemon protocol to stop it.** Rejected: the `shutdown --restore` subcommand already exists (sessiond ADR 0035), and the gateway stays a byte relay on host connections.

## Consequences

- Amended by ADR 0039: the gateway runs the host-side `bitplane-sessiond restart [--update]` instead of `shutdown --restore`, a restart keeps the running version and only `update: true` starts the gateway's, and only gateway-run hosts (in M2, the local host) can be restarted.
- Amends "the gateway never retries" from [What cc sees when a host's connection drops](https://github.com/bp-bitplane/bitplane-gateway/issues/6): after a restart the user asked for, the gateway starts the daemon itself.
- Adds the `restarting` host status, the `shutdown` error phase and close code `4004` to [How the gateway reaches a host's daemon over system SSH](https://github.com/bp-bitplane/bitplane-gateway/issues/5) and [What cc sees when a host's connection drops](https://github.com/bp-bitplane/bitplane-gateway/issues/6).
- `bpg` offers no restart in M2 (it has no CLI), and modules are still probed only at daemon start (sessiond ADR 0023).
- Decided in [Restarting a host's daemon from a client](https://github.com/bp-bitplane/bitplane-protocol/issues/31).
