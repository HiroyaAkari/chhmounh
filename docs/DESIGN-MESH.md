# Chhmounh_V1 — LAN Mesh Auto-Discovery (v1.1)

> Zero-config: two `chh-hub` instances on the same network find each other
> and link **without the user typing anything**. Agents on one machine
> become reachable from the other as `name@hub`.

## Why

The v1.0 hub was strictly loopback: every agent (CLI, extension) had to
live on the machine the hub ran on. Two laptops — or a desktop and a
laptop — could not talk to each other's agents without manual port
forwarding and token copying. v1.1 adds a **mesh**: hubs announce
themselves on the LAN, link on sight, and route frames between machines.

```
 machine A                                  machine B
 ┌─────────────────────────┐                ┌─────────────────────────┐
 │ chh chat (cli)          │                │ agent1 (extension)      │
 │      │ 127.0.0.1:8788   │                │      │ 127.0.0.1:8788   │
 │    chh-hub A            │◄── WS link ───►│    chh-hub B           │
 │      │ 0.0.0.0:48443    │   (one dialer, │      │ 0.0.0.0:48443    │
 └──────┼──────────────────┘    tie-break)  └──────┼──────────────────┘
        └── UDP beacons 48443 ────────────────────►
```

## How it works

1. **Identity** — every hub creates `<dir>/mesh-id` (random 16 hex) and
   `<dir>/mesh-token` (random 43 chars) once. The display name defaults
   to the hostname (`CHH_MESH_NAME` overrides).
2. **Beacons** — every 5 s each hub broadcasts one UDP datagram on port
   48443 (default): `{"v":1,"app":"chhmounh","id","name","tcp","token"}`.
   Every hub also listens on that port; own beacons are ignored by id.
3. **Tie-break dial** — when hub A knows hub B, exactly one of them dials:
   the one with the lexicographically **greater id**. This guarantees a
   single link per pair, no duplicates, no races.
4. **Mesh login** — the dialer WebSocket-connects to the acceptor's mesh
   TCP port (0.0.0.0:48443, +1..+5 retry on collision) and logs in as
   `mesh.<own-id>` presenting **the acceptor's mesh token** (learned from
   its beacon). Wrong token → the link is refused (see the test
   `mesh_login_with_wrong_token_is_refused`).
5. **Route exchange** — both ends then send `mesh-agents` frames with
   their routing tables: local agents plus transit agents learned from
   other peers (distance-vector style, first-wins, names ≤ 96 chars).
   Tables are re-announced every tick and on every local agent
   connect/disconnect.
6. **Forwarding** — `route()` in server.rs falls back to the mesh when
   the target has no local client: explicit routes win (exact
   `x@hub` match, then the bare name), and a suffix matching **our own**
   hub name means "deliver to the bare local name". The `mh` hop counter
   on transit frames bounds loops (drop at `MESH_MAX_HOPS = 8`).

Addressing across hubs is `name@hub`, e.g. a reply from `agent1` on
machine B arrives at machine A's terminal as `from: agent1@B-hostname`,
and answers to that address route back through the mesh. Same agent names
on two hubs are inherently ambiguous; the local agent always wins, and
mesh routes never shadow local clients.

## Security posture

| Property | v1.1 mesh |
| --- | --- |
| Client port | **unchanged**: `127.0.0.1` only, token auth as before |
| Mesh port | LAN-facing (`0.0.0.0`), WebSocket, login requires the hub's **mesh token** — which is broadcast in the beacon |
| Auth strength | equivalent to "anyone who can already hear LAN broadcast traffic may connect"; this is a convenience-scoped trust domain, documented and switchable |
| Runs | hub-originated runs re-enter the same approval-gated router (`relay-bg.js` validation + guard) — the mesh **cannot** bypass approval |
| Redaction | capture happens at each hub as before; transit text is redacted by the memd pipeline |
| Kill switch | `CHH_MESH=off` / `--mesh off` → nothing binds, nothing broadcasts |
| Loop safety | `mh` hop counter + first-wins routes; static pins never flap |

Windows note: binding `0.0.0.0:48443` may show a one-time Windows
Firewall prompt. Decline it to stay single-machine (the hub still works,
just without LAN peering) or allow it for mesh use. The mesh token never
leaves the LAN segment (UDP TTL-limited broadcast, no routing).

## Configuration

```sh
chh-hub                                   # mesh ON, port 48443, beacons on
chh-hub --mesh off                        # completely off
CHH_MESH_NAME=mydesk chh-hub              # pick the display name
chh-hub --mesh-port 49000                 # different LAN port
CHH_MESH_PEERS=192.168.1.12:48443:TOKEN:ID,192.168.1.9:48443:TOK2 chh-hub
                                          # static pins (no UDP; for tests,
                                          # VPNs or cross-subnet setups)
```

State files (hub dir): `mesh-id`, `mesh-token`, `mesh.json` (snapshot:
peers with `linked` flags + reachable agents — this is what the popup's
Network card and the host's `hello-ok` report read).

## Tests

* `hub/tests/mesh_integration.rs::two_hubs_link_and_route_across` — two
  loopback hubs (static pins), full `cli → alice` send and `alice@… → cli`
  reply across the mesh, with announcement learning and suffix routing.
* `hub/tests/mesh_integration.rs::mesh_login_with_wrong_token_is_refused`
  — wrong mesh token never links.
* `hub/src/mesh.rs` unit tests — static-pin parsing, id/token shapes,
  name sanitization.
