# Architecture

## Milestone 1 boundary

COG is a userspace Linux runtime design, not a new kernel. The first milestone builds a Rust workspace around a mock backend so policy, accounting, and scheduling behavior can be exercised without a GPU. The default mock backend does not open a GPU device or call a vendor driver. The experimental Stage 2 `cog-nvidia` backend does so only when explicitly enabled; it is exposed through protocol v2 fixed compute when explicitly enabled. Stage 1 adds the Unix-socket service and bubblewrap supervisor described in [SERVICE_PROTOCOL.md](SERVICE_PROTOCOL.md).

```text
Tenant request
     |
     v
cog-gateway -- policy + request quota + decision log
     |
     +-- cog-mem -- per-tenant byte accounting + scrub-before-free
     |       |
     |       v
     |   cog-backend::GpuBackend
     |       |
     |       +-- MockBackend (M1 only)
     |
     +-- cog-sched -- equal-share, bounded simulated slices
```

## Crates

| Crate | Responsibility |
| --- | --- |
| `cog-core` | Tenant identity, policies, quotas, request/response types, shared errors. |
| `cog-backend` | Safe `GpuBackend` trait and deterministic in-memory `MockBackend`. |
| `cog-mem` | Per-tenant memory quotas, ownership bookkeeping, mandatory scrubbing before backend release. |
| `cog-gateway` | Deny-by-default policy checks, request quota enforcement, dispatch, and `tracing` audit decisions. |
| `cog-sched` | Equal-share round-robin scheduler with a configured maximum simulated slice length. |
| `cog-cli` | Runs a small two-tenant mock scenario and prints its results. |
| `cog-bench` | Criterion benchmarks for gateway query handling and scheduler work per request. |

## Request path and trust assumptions

Every operation represented by the typed request API is checked against an explicit operation allowlist. The gateway counts attempted requests, including denied ones. Allocation sizes and individual launch durations are checked against tenant quotas. Memory access is checked by the backend against the allocation owner; the allocation handle is not treated as authorization by itself.

M1 passes a `Tenant` object directly to the gateway. That is a test seam, not tenant authentication. A future host integration must derive tenant identity and policy from trusted runtime state, not tenant-controlled request data. The proposed M2 identity contract is documented in [`SANDBOX_BOUNDARY.md`](SANDBOX_BOUNDARY.md); its Stage 1 implementation is validated for the Linux configuration in [STAGE_VALIDATION.md](STAGE_VALIDATION.md).

## Memory lifecycle

`cog-mem` tracks `(tenant, allocation, size)` records and current per-tenant usage. On allocation, it scrubs the acquired region before exposing its handle to a tenant. Freeing an allocation first checks the recorded owner, then asks the backend to scrub the allocation, then releases it. If scrubbing fails, free is not attempted; if scrub-on-allocation fails, the handle is withheld, but ownership and usage remain recorded. Failed scrub or free operations leave storage quarantined until a successful cleanup retry. Quarantined allocations reject reads/writes, and a tenant with quarantined storage cannot launch work. The mock backend retains freed buffers for reuse so tests verify both scrub-on-free and scrub-on-reuse.

`Gateway::cleanup_tenant` permanently closes the tenant before attempting every allocation cleanup in handle order. It returns released counts, per-allocation failures, and remaining charged bytes. Repeated calls retry remaining resources; a closed tenant cannot submit new requests, even after successful cleanup. Tenant IDs cannot be reopened in the same gateway. Memory-manager cleanup remains available independently of tenant request quotas and policies.

Real backends will need to define what “scrubbed” means for the device and whether that operation covers all relevant memory paths. A successful userspace API call alone is not proof of physical erasure.

## Scheduling model

The scheduler groups pending jobs by tenant and gives each active tenant at most one slice per round. No dispatched slice exceeds `max_slice_ns`. Gateway scheduling also takes a dispatch-count budget and returns unfinished job IDs, allowing an effectively endless workload to be observed without making the simulation itself unbounded. The dispatch budget is checked before every slice, including within a round. Duplicate job IDs are rejected before dispatch, and time overflow is checked before issuing work that cannot be accounted for.

Gateway batches have configurable `ScheduleLimits`: by default at most 1,024 jobs and `u64::MAX` requested nanoseconds per tenant. Collection is incremental, so an endless iterator is rejected after at most the job ceiling plus one items (assuming each iterator step returns). Work totals use checked arithmetic. Admission errors dispatch no work, though earlier request admissions still consume request quota. Duplicate tenant records are rejected. The raw scheduler remains a trusted simulation utility and does not apply gateway admission limits.

Direct `Launch` requests limit total duration using `max_kernel_ns_per_request`. Scheduled jobs may span multiple slices; that same quota limits each configured slice, while the separate batch work ceiling limits requested total work per tenant.

Scheduling is synchronous and retains no queue between calls. Unfinished job IDs are diagnostic: their remaining work is discarded, and the report cannot resume execution. Teardown therefore has no retained jobs to cancel. Backend errors stop the batch; earlier dispatched work is not rolled back. Weighted shares, queue priorities, deadlines, persistent queues, and asynchronous cancellation remain future work.

The scheduler's execution bound is conditional on a backend returning control at each slice boundary. A real kernel may run longer than the requested interval if the GPU cannot preempt it. The mock benchmark and tests therefore describe scheduler overhead and simulated behavior only.

## Backend contract

`GpuBackend` covers allocation, free, scrub, reads/writes, launch of one bounded work unit, and capability/accounting query. Allocation failures must not leak acquired resources; successful handles must be fresh. Scrub success requires completed clearing. Scrub/free failures retain ownership and allow safe retries; ambiguous hardware outcomes require backend quarantine. The memory manager relies on this contract and cannot enforce device behavior itself. The optional `test-support` feature exposes a mock fixture with one-shot failures and ordered backend-attempt events; it is enabled only through development dependencies in the workspace. The policy and backend-trait interfaces use safe Rust. The opt-in `cog-nvidia` hardware crate confines unsafe driver FFI to its implementation; see its [safety contract](../crates/cog-nvidia/SAFETY.md). Other runtime crates forbid unsafe code. Hardware integration is experimental and requires independent review before security use.

AMD and Intel implementations remain future work; NVIDIA has an initial hardware-only smoke implementation. One trait does not imply that vendors expose equivalent memory isolation, scheduling, or preemption guarantees.
