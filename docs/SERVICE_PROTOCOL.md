# Local service protocol, version 2

Status: Stage 1 service alpha validated on the configuration recorded in [STAGE_VALIDATION.md](STAGE_VALIDATION.md), 29 December 2026. `cog-service` provides a session registry, bounded Unix-stream transport, sequential client library, configured sandboxed supervisor, and JSON audit collection. This remains a mock service alpha.

## Run and validate

```sh
cargo run -p cog-service -- --config config/mock-service.json
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

The demo supervises two copies of itself, each with its own host-assigned tenant, a 1,024-byte quota, and 16 allowed request attempts. Each child queries the mock, allocates memory, attempts a foreign-handle read, and disconnects. The host waits for both children and reports cleanup. Tests require permission to exchange data over local Unix sockets; restricted execution sandboxes may reject socket IO with EPERM.

## Trust and descriptor ownership

Only trusted host code calls `Service::register(Tenant)`. Registration creates a dedicated Unix socket pair and records the tenant with the server endpoint. There is no public listening socket, tenant login message, or wire session selector. Session IDs are host-side registry keys, not authentication tokens exposed to clients.

The supervisor converts the client endpoint into owned descriptors for child stdin and stdout. All other socket descriptors created by Rust's UnixStream API retain close-on-exec behavior. Child stdout is exclusively protocol traffic. Child stderr is discarded so workloads cannot inject records into the trusted host audit stream. Workloads must not inherit other tenants' endpoints. Possession of an endpoint grants access to its assigned session, so a sandbox is still required to prevent same-user process inspection or descriptor theft. The supervisor always applies the bubblewrap profile below and fails if sandbox startup fails. There is no automatic unsandboxed fallback.

## Framing and schema

Each message is a four-byte unsigned big-endian JSON-body length followed by exactly that many bytes. Length must be 1 through 65,536. Reject oversized headers before allocating the body buffer. No compression, recursive envelope, or negotiated version is supported.

Client envelope:

```json
{"version":2,"sequence":1,"request":{"Allocate":{"bytes":8}}}
```

Subsequent sequences must be exactly the preceding sequence plus one, without wraparound. Request uses the existing `cog-core::Request` enum. Query is encoded as `"Query"`. Unknown fields in both envelopes and request variants are rejected, including tenant, policy, and quota fields. Protocol v2 adds `VectorAdd { left, right, output, elements }`, mapping to the Compute allowlist operation, and adds health/capabilities to DeviceInfo. Tenant quota `max_compute_elements_per_request` defaults to zero when absent. Protocol v1 peers are rejected; there is no implicit downgrade. Compute dimensions are 1–65,536 u32 words, with distinct output and validated owned ranges. Scheduling batches and administration remain host-side APIs.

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

## Validated sandbox and host operation

The executable uses `/usr/bin/bwrap` with new user, mount, PID, network, IPC, UTS, and cgroup namespaces (`--unshare-all`), a new session, `--die-with-parent`, and all capabilities dropped. It constructs an otherwise empty filesystem with read-only `/usr`, library symlinks, a private `/proc`, synthetic `/dev`, private tmpfs `/tmp`, and the selected client binary mounted read-only at `/cog-client`. The host home, configuration, temporary files, GPU nodes, and sibling sandbox filesystems are not mounted. Environment variables are cleared. `/usr` is part of the trusted runtime image and must not contain tenant secrets.

Every child probes that common GPU paths cannot be opened, only its own socket descriptors survive exec, and host/sibling process listings are absent from its private PID namespace. Integration tests also create a host-only temporary file and require that sandboxed children cannot open it. These checks validate this mount/process configuration; the test host has not established hardware GPU isolation or driver security. No GPU driver is used by the mock.

The host configuration file is limited to 64 KiB and 16 unique tenants, at most 64 MiB mock capacity, 100,000 request attempts per tenant, 30-second frame deadlines, and five-minute lifetimes. See `config/mock-service.json` for the schema. A trusted administrator supplies the path with `--config`; clients cannot replace host configuration through the wire. The default executable runs the same sample two-tenant configuration.

`Service::shutdown` atomically disables registrations and revokes all sessions before attempting cleanup. It returns each cleanup report, including failures; repeat to retry. The executable calls it on normal completion and on spawning, child execution, or worker errors, terminates surviving children, and waits for workers. A supervisor deadline bounds client execution. An abrupt host process termination does not persist or replay sessions: a new mock process starts empty, with new socket capabilities. `--die-with-parent` terminates sandbox workloads when the supervisor dies. Graceful OS-signal handling is not implemented; the mock's host memory is reclaimed by process exit, and real-device restart/recovery remains Stage 2 work.

The host installs a tracing subscriber that emits JSON records on stderr. The default writer serializes one whole record before acquiring the stderr lock and immediately writes that record; it does not delay, sample or batch events across requests. Service decisions contain session, tenant, sequence, operation, allow/deny decision, error category, and duration. Transport/protocol closure and cleanup records are also emitted. Buffer contents and client-controlled diagnostic strings are not logged. Log retention, shipping, and protection from a hostile host remain deployment responsibilities.

Run `scripts/validate-stages.sh` on a Linux host with bubblewrap, user namespaces, a Rust toolchain, cached dependencies, and cargo-deny. The script fails on missing sandbox support, failing tests, or dependency-policy failures. It uses offline advisory data; CI runs the normal dependency-policy check. The boundary tests include sandboxed tampering, quota floods, partial frames, disconnect cleanup, unknown/revoked/expired sessions, replay rejection, service cleanup failure/retry, and descriptor/process visibility probes. There are no skipped sandbox tests.

The CUDA service is explicitly enabled with `cargo run -p cog-service --features cuda -- --config config/cuda-service.json --scenario compute`. Computed responses include elements, host_elapsed_ns, optional device_elapsed_ns, and budget_overrun. CUDA returns only after synchronization; the per-request nanosecond budget reports overruns and cannot force preemption. The host finalizes the context after shutdown. [Hardware acceptance](hardware/STAGE2_ACCEPTANCE.md) defines the supported fail-stop behavior.

The mock service supports promptly returning simulated operations; hardware calls remain synchronous. Real GPU access, secure erasure, hardware preemption, arbitrary workload hosting, operational fleet management, and platform-wide sandbox guarantees remain outside Stage 1.
