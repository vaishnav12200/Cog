# Local service protocol, version 1

Status: first Stage 1 implementation, 29 December 2026. `cog-service` provides a session registry, bounded Unix-stream transport, sequential client library, and executable two-process mock demo. It does not yet provide Linux sandbox isolation, a configurable production daemon, or installed audit-log collection. Stage 1 remains in progress.

## Run and validate

```sh
cargo run -p cog-service
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

The demo supervises two copies of itself, each with its own host-assigned tenant, a 1,024-byte quota, and 16 allowed request attempts. Each child queries the mock, allocates memory, attempts a foreign-handle read, and disconnects. The host waits for both children and reports cleanup. Tests require permission to exchange data over local Unix sockets; restricted execution sandboxes may reject socket IO with EPERM.

## Trust and descriptor ownership

Only trusted host code calls `Service::register(Tenant)`. Registration creates a dedicated Unix socket pair and records the tenant with the server endpoint. There is no public listening socket, tenant login message, or wire session selector. Session IDs are host-side registry keys, not authentication tokens exposed to clients.

The supervisor converts the client endpoint into owned descriptors for child stdin and stdout. All other socket descriptors created by Rust's UnixStream API retain close-on-exec behavior. Child stdout is exclusively protocol traffic; stderr is diagnostic output. Workloads must not inherit other tenants' endpoints. Possession of an endpoint grants access to its assigned session, so a sandbox is still required to prevent same-user process inspection or descriptor theft. This demo does not isolate filesystem, devices, environment, or processes.

## Framing and schema

Each message is a four-byte unsigned big-endian JSON-body length followed by exactly that many bytes. Length must be 1 through 65,536. Reject oversized headers before allocating the body buffer. No compression, recursive envelope, or negotiated version is supported.

Client envelope:

```json
{"version":1,"sequence":1,"request":{"Allocate":{"bytes":8}}}
```

Subsequent sequences must be exactly the preceding sequence plus one, without wraparound. Request uses the existing `cog-core::Request` enum. Query is encoded as `"Query"`. Unknown fields in both envelopes and request variants are rejected, including tenant, policy, and quota fields. The protocol exposes direct operations only; scheduling batches and administration are host-side APIs.

Replies contain `version`, matching `sequence`, and a Serde Result: `{"Ok": <Response>}` or `{"Err": "Quota"}`. Error categories are Session, Policy, Quota, Access, Invalid, and Backend. Internal backend error strings are not sent to clients. Protocol failures close the connection without a reply; the reserved Protocol category is not currently emitted. A client must stop using its connection after any framing, IO, version, or sequence error. Requests are never automatically replayed.

## Resource limits

| Resource | Initial ceiling |
| --- | --- |
| Frame body | 64 KiB in either direction |
| Returned read data | 4,096 bytes per request |
| Registered sessions | 16 over the service lifetime, configurable by host |
| Decoded requests waiting for the dispatcher | At most one per worker/session |
| Executing backend calls | One, protected by the service mutex |
| Frame read/reply write | Five-second absolute deadline each, configurable by host |
| Session lifetime | Five minutes from registration, configurable by host |
| Memory, operations, request attempts, launch duration | Host-provided tenant policy and Stage 0 quotas |

There is no userspace work queue. Pipelined bytes wait in bounded OS socket buffers; callers should use the sequential Client API. A frame deadline is recomputed only when beginning a new complete frame, not on each byte, so a slow sender cannot extend it indefinitely. Frame deadlines are capped by session expiry. Read requests above 4,096 bytes close the session before backend dispatch. Malformed, truncated, oversized, wrong-version, and out-of-sequence input also close the session and initiate cleanup.

Registry entries are retained as bounded tombstones: tenants cannot reconnect or reuse a tenant ID within one service instance. This intentionally simple lifetime ceiling also prevents unbounded growth in gateway tenant bookkeeping. Host configuration is trusted and must choose sensible limits.

The dispatcher is intended for the mock backend, whose calls return promptly. Mutex acquisition has no deadline or fairness guarantee. A blocking hardware backend would block administration and requires a different execution/recovery design before hardware use. Do not interpret per-frame timeouts as execution cancellation.

## Lifecycle

A newly registered session is Active. Only one worker may serve it. EOF, expiry, transport failure, or invalid input transitions it through Closing to Closed. Host revocation first changes state to Revoked and shuts down the socket, then runs tenant cleanup. Requests recheck state and expiry under the same mutex as gateway dispatch; no new dispatch can begin after revocation obtains that mutex. Already completed work is not rolled back.

Cleanup permanently closes the tenant, attempts every allocation, and returns the Stage 0 cleanup report. Failed allocations remain quarantined and charged. Host code may call revoke again to retry failed cleanup even for a disconnected session. A Closed or Revoked session cannot be served again. Expiry is enforced by a running worker's IO deadlines and dispatch checks; there is no independent timer for registered sessions that have never been served, so the supervisor must start or revoke every registered session.

## Remaining Stage 1 work

- Install structured audit collection with session, tenant, sequence, decision, duration, and error category. Gateway tracing events exist, but the demo does not install a subscriber.
- Add trusted configuration loading and explicit daemon shutdown/recovery behavior.
- Apply and document a Linux sandbox configuration; verify direct GPU-device denial and inability to access another process's endpoints/data from inside that sandbox.
- Extend process tests to hostile child workloads, floods, partial frames, and disconnects during work. Current hostile frame tests use socket peers in the test process; only the successful two-client demonstration uses child processes.
- Validate descriptor inheritance and cleanup failures through the service boundary, including repeated cleanup attempts.

The acceptance checks in SANDBOX_BOUNDARY.md are not all satisfied yet. There is still no physical GPU integration or general host-protection guarantee.
