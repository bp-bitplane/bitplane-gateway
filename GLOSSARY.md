# bitplane-gateway

Reaches hosts and routes clients to each host's session daemon by host id.

## Language

**Host**:
A bitplane host, used exactly as bitplane defines it: a place planes live (your machine, a server, a container).
_Avoid_: Realm, machine, node

**Gateway**:
One running `bpg-server`, reached at a stable URL; a client may use several, such as one on your machine and one on a remote server.
_Avoid_: Server (on its own), proxy, router

**Local gateway**:
A gateway on the client's own machine.
_Avoid_: Embedded gateway

**On-demand gateway**:
A local gateway that cc started itself; it exits once no client has used it for a while, and cc may replace it with its own version.
_Avoid_: Auto gateway, managed gateway

**Remote gateway**:
A gateway on another machine, which its user runs and configures.
_Avoid_: Hosted gateway, cloud gateway

**Host list**:
The hosts one gateway can reach, as written in its config.
_Avoid_: Registry, host registry, inventory

**Host entry**:
One host in a host list: its host id and how to reach it.
_Avoid_: Host record, host config

**Host id**:
The name a gateway knows a host by; unique within that gateway's host list, so the same host may carry different ids on different gateways.
_Avoid_: Host name, alias

**Local instance**:
A host on the gateway's own machine, listed in its host list, whose daemon the gateway starts under the host id as instance name and stops when it exits; a gateway may run any number, or none.
_Avoid_: Local host, localhost, self

**Gateway-run host**:
A host whose daemon the gateway installs, starts, restarts and updates; exactly the local instances are.
_Avoid_: Managed host, provisioned host

**User-run host**:
A host whose daemon the user installs and starts, and which the gateway only connects to; it is never restarted or updated through the gateway.
_Avoid_: Unmanaged host, external host, attached host

**Gateway connection**:
A client's connection to the gateway itself, used to learn the gateway's identity and its host list; it never reaches a daemon.
_Avoid_: Control connection, admin connection

**Host connection**:
A client's connection to one host's session daemon through a gateway; the gateway passes it through unchanged.
_Avoid_: Tunnel, channel, session (a session is a terminal)
