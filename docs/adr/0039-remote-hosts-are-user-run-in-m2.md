---
status: accepted
date: 2026-12-13
---

# Remote hosts are user-run in M2

A host's daemon is either **gateway-run** or **user-run**. The gateway installs, starts, restarts and updates a gateway-run host's daemon; on a user-run host the user installs and starts `bitplane-sessiond` and the gateway only connects to it. In M2 the local host is always gateway-run, on every gateway, and every host entry in `config.toml` is user-run. There is no config key for it: a key with one legal value is noise, and `transport` shows how to add one later. Bootstrapping a remote host ([How a host is bootstrapped](https://github.com/bp-bitplane/bitplane-gateway/issues/2)) moves to M3.

**The gateway treats sessiond as a black box.** It runs a host-side subcommand, reads its exit code and logs its output; every version decision lives in sessiond.
- A host connection runs `ssh -o BatchMode=yes <ssh_args> <destination> <command>`, where `command` is optional in the host entry and defaults to `bitplane-sessiond stdio --no-start`, found on the host's `PATH`. On the local host the gateway runs `<install_dir>/<version>/bitplane-sessiond stdio` as a child, unpacking its embedded binary first when it's missing.
- `stdio` lists the instances whose pidfile lock is held, newest version first, sends each a `hello` with its own protocol range on a throwaway connection, and bridges to the first one that accepts. With none it starts its own version with `setsid`, or with `--no-start` exits with its own code and "no compatible daemon running (found: <versions>)". It never installs or calls a service manager; a unit or agent the user set up still starts through socket activation.
- Every non-bridge subcommand (`restart`, `shutdown`, `version`) prints one JSON line, `{name, version, protocolVersion, minProtocolVersion}`. The gateway logs it and never interprets it. `version` replaces `--version` in the local install check.
- Compatibility everywhere is "protocol ranges overlap", which is what `hello` negotiates; "protocol major" has no meaning for a `u32` version.

**Restart and update on gateway-run hosts.** A daemon restart keeps the running version; a daemon update starts the gateway's version; nothing downgrades. The method is `gateway.hosts.restart { id, update?: boolean }`, and the gateway runs `<its version>/bitplane-sessiond restart [--update]` on the host in place of ADR 0037's `shutdown --restore`. A restart runs the running version's `shutdown --restore` and starts that version again, which restores its own `sessions.json`. An update starts the gateway's version, which hands over the still-running old instance (sessiond ADR 0035). The gateway then closes host connections with `4004` and bridges as before. `update: true` on a host that isn't behind is a plain restart, and joining a restart already starting the daemon just joins it.

**User-run hosts in cc.** `gateway.hosts.watch` reports `{ id, run: "gateway" | "user", status }`. A user-run host's Session daemon card shows the version from `hello`, no Restart or Update and no "behind" mark, with "This daemon is run on the host; restart it there"; the module-unavailable hint says the same. `gateway.hosts.restart` on a user-run host fails with that message. cc keeps retrying a user-run host with no daemon at its usual backoff, so the host comes up once the user starts one.

**Status and phases.** Host status is `idle`, `connecting`, `restarting` (gateway-run only), `ready` or `error`; unpacking the local binary counts as `connecting`. An error's phase is `ssh`, `bridge`, `install` (local only) or `shutdown`.

## Considered Options

- **Bootstrap every remote host** (gateway#2). Deferred to M3: six embedded targets, probe, upload and service setup for a personal setup where starting the daemon by hand is one command.
- **Manual setup on every host, `local` included.** Rejected: cc on the user's own machine would need setup that M1 didn't.
- **SSH socket forwarding or a networked daemon** instead of `stdio`. Rejected as in gateway#5: forwarding needs `AllowStreamLocalForwarding`, and a networked daemon needs its own auth.
- **A per-host `run` key now.** Rejected: only `"user"` would be legal for host entries in M2.
- **One restart method that always starts the gateway's version** (ADR 0037 as written). Rejected: a restart from an older gateway would downgrade a newer daemon, and with the bridge preferring a running instance the update path never replaced the old one.

## Consequences

- Amends ADR 0037 (the host-side `restart [--update]`, gateway-run hosts only) and ADR 0038 (updates only on gateway-run hosts; the bridge's instance choice is the `hello` probe above).
- Amends sessiond ADR 0022: `stdio` starts daemons only with `setsid`, and gains `--no-start`, `restart` and `version`.
- Drops from M2: the `bootstrapping` status, the `probe`, `upload`, `verify`, `service` and `linger` phases, linger, the systemd template unit and the LaunchAgent. The unit and agent templates stay documented, each pinned to one version.
- Disabling the local host is left for later.
- Decided while reviewing [Map: M2 — personal gateway over system SSH](https://github.com/bp-bitplane/bitplane-protocol/issues/44).
