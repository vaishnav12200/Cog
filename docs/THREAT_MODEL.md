# COG Threat Model (Simulation-First Draft)

**Status:** initial design. This document describes intended boundaries and test assumptions; it is not a security certification or a claim of real GPU isolation.

## Scope and security objectives

COG is a Linux userspace mediation layer between tenant workloads and GPU backends. Milestone 1 implements only a deterministic mock backend. The design goals are:

1. Prevent a tenant from reading or modifying another tenant's allocations through COG's mediated interface.
2. Enforce per-tenant memory, request, and individual simulated launch quotas.
3. Bound scheduler delay in a cooperative simulation by limiting the length of each dispatched slice and giving active tenants round-robin opportunities.
4. Minimize the GPU interface presented to tenants and record allow/deny decisions.

These are goals for the COG-controlled path. They do not imply isolation against a malicious kernel driver, firmware, GPU, or host administrator.

## Assets

- Tenant data in host-visible or device memory.
- Allocation ownership and per-tenant memory accounting.
- GPU time, service availability, and latency budgets.
- Host kernel, driver, and runtime integrity.
- Policy and audit records used to explain decisions.

## Trust boundaries and assumptions

- The host administrator, COG process, and the code/configuration that creates tenant policies are trusted.
- A caller cannot choose or forge the tenant identity assigned by the trusted host-side integration. The library accepts a trusted `Tenant` value directly. Stage 1 binds host-owned tenant records to dedicated sockets and applies the documented bubblewrap boundary; see `STAGE_VALIDATION.md` for the tested configuration.
- A tenant may submit malformed, unauthorized, oversized, or high-volume requests, and may request very long kernel work.
- The mock backend is trusted as test code. It models allocation ownership, byte access, scrubbing, and elapsed work; it does not model a real device driver, device memory hierarchy, concurrency, firmware, or side channels.
- The scheduler's bound applies to the modeled execution slices. It assumes the backend can return control after each slice.

## Attacker capabilities in scope

- Request an operation not present in the tenant's allowlist.
- Attempt allocations exceeding the tenant memory quota or backend capacity.
- Attempt to read, write, or free another tenant's allocation if its opaque allocation ID is known.
- Attempt to reuse stale allocation handles.
- Submit launch requests exceeding the per-request simulated duration quota.
- Submit a large but quota-compliant work item to test whether round-robin scheduling gives other active tenants a turn.

## Threats and current treatment

| Threat | Milestone 1 treatment | Remaining limitation |
| --- | --- | --- |
| Cross-tenant memory leakage, including stale bytes analogous to the LeftoverLocals class of concern | Mock backend checks allocation ownership; memory manager scrubs before release; tests verify bytes are zero after region reuse. | A software mock cannot demonstrate that physical GPU memory, caches, firmware, or vendor drivers are scrubbed correctly. No LeftoverLocals exploit is reproduced or claimed blocked. |
| Denial of service through huge allocations | Per-tenant memory quota plus mock backend capacity checks. | Does not model fragmentation, pinned host memory, driver allocations, or all backend resource pools. |
| Denial of service through long kernels | Scheduler splits modeled work into slices and serves active tenants round-robin. Individual gateway launch duration is quota-limited. Scheduled batches have job-count and per-tenant total-work admission ceilings; scheduled duration quotas apply per slice. | A real GPU may not preempt arbitrary kernels. Long non-preemptible work can exceed any userspace latency bound. |
| Driver attack surface | Gateway provides a small typed operation set; tenant API has no direct driver calls in this milestone. | A bubblewrap sandbox is validated for the mock service; real driver integration is absent. The driver still remains trusted and exposed to the COG process. |
| Side channels (timing, caches, shared execution units, power, contention) | Not addressed by the mock. | No side-channel confidentiality guarantee. Hardware partitioning and platform-specific investigation may be required. |
| Host compromise from a malicious tenant | Future design goal is to keep tenants from accessing the host driver directly. | Stage 1 isolates client filesystem, PID, and device visibility using the documented bubblewrap profile. It is not a general host-hardening or kernel-vulnerability defense. |

## What software cannot guarantee

COG software cannot create hardware-enforced memory isolation, prevent every device side channel, guarantee secure erasure from inaccessible caches, or force preemption when the silicon, firmware, and driver do not support it. A correct userspace policy layer also cannot protect against a compromised host, a malicious or vulnerable driver, faulty firmware, or incorrect hardware behavior.

Before making a platform-specific security claim, COG must identify the exact GPU, firmware, driver, kernel, and runtime versions; state which isolation primitives are hardware-enforced; and run reproducible tests. Where those primitives are absent, documentation must say that COG reduces exposure at most and does not eliminate the risk.

## Out of scope for M1

- A real GPU backend or device-driver interaction.
- Tenant authentication, authorization control-plane, and policy distribution.
- Kernel or firmware vulnerabilities, malicious host administrators, and physical attacks.
- Confidential-computing claims and resistance to all microarchitectural side channels.
- A guarantee that p99 latency stays below a bound on GPUs without matching preemption support.

## Validation required before stronger claims

- Property tests for ownership, memory accounting, and scheduler slice/fairness invariants.
- Reproducible simulation tests with published workload parameters.
- On hardware, cross-tenant data-leakage tests, hostile kernel/driver testing, and p99 measurements under contention.
- Independent review of the threat model, gateway surface, and vendor-specific behavior.
