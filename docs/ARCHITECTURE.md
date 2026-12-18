# Architecture

## Milestone 1 boundary

COG is a userspace Linux runtime design, not a new kernel. The first milestone builds a Rust workspace around a mock backend so policy, accounting, and scheduling behavior can be exercised without a GPU. No crate in this milestone opens a device or calls a vendor driver.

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

M1 passes a `Tenant` object directly to the gateway. That is a test seam, not tenant authentication. A future host integration must derive tenant identity and policy from trusted runtime state, not tenant-controlled request data. The proposed M2 identity contract is documented in [`SANDBOX_BOUNDARY.md`](SANDBOX_BOUNDARY.md); it is design-only and does not imply sandbox support exists.

## Memory lifecycle

`cog-mem` tracks `(tenant, allocation, size)` records and current per-tenant usage. On allocation, it scrubs the acquired region before exposing its handle to a tenant. Freeing an allocation first checks the recorded owner, then asks the backend to scrub the allocation, then releases it. If scrubbing fails, free is not attempted; if scrub-on-allocation fails, the handle is withheld (a real backend must quarantine or otherwise account for that failed allocation). The mock backend retains freed buffers for reuse so tests verify both scrub-on-free and scrub-on-reuse.

Real backends will need to define what “scrubbed” means for the device and whether that operation covers all relevant memory paths. A successful userspace API call alone is not proof of physical erasure.

## Scheduling model

The scheduler groups pending jobs by tenant and gives each active tenant at most one slice per round. No dispatched slice exceeds `max_slice_ns`. Gateway scheduling also takes a dispatch-count budget and returns unfinished job IDs, allowing an effectively endless workload to be observed without making the simulation itself unbounded. The model is deterministic and equal-share; weighted shares, queue priorities, deadlines, cancellation, and admission control are not part of M1.

The scheduler's execution bound is conditional on a backend returning control at each slice boundary. A real kernel may run longer than the requested interval if the GPU cannot preempt it. The mock benchmark and tests therefore describe scheduler overhead and simulated behavior only.

## Backend contract

`GpuBackend` covers allocation, free, scrub, reads/writes, launch of one bounded work unit, and capability/accounting query. The interface is safe Rust and the current workspace forbids unsafe code. Future hardware integrations may require carefully isolated unsafe code in a separate backend crate, with explicit safety justification and review; they are not included here.

AMD, Intel, and NVIDIA implementations remain future work. One trait does not imply that vendors expose equivalent memory isolation, scheduling, or preemption guarantees.
