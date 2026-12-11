# COG

### An open-source, vendor-neutral isolation layer for sharing GPUs safely

COG is a runtime concept for sharing GPUs among workloads that may not trust one another. It aims to put a small, auditable control layer between tenants and GPU hardware, so workloads can use a shared accelerator without directly sharing unrestricted access to the host driver.

> **Project scope:** COG is intended to reduce the security and fairness risks of multi-tenant GPU use. Software cannot provide protections that a GPU’s hardware and firmware do not support; COG’s guarantees must be evaluated against each platform and its threat model.

---

## Why COG?

AI agents, inference services, and customer workloads increasingly run side by side on GPU servers. Giving every workload a whole GPU can be wasteful, while ordinary containers still share the host kernel and GPU driver. Hardware partitioning can help, but available mechanisms vary by vendor and may be coarse-grained.

A shared accelerator also raises two important questions:

- **Isolation:** Can one tenant access another tenant’s data or affect the host?
- **Fairness:** Can one tenant monopolize GPU time and degrade other tenants’ service?

COG explores a common, vendor-neutral runtime layer for enforcing workload boundaries, GPU access policy, memory hygiene, and bounded scheduling.

## Design

A workload runs in a sandbox and requests GPU operations through a mediation gateway. The gateway applies policy and quotas before handing work to a vendor-specific adapter. COG also tracks tenant GPU use and aims to scrub tenant memory before it is reused.

```mermaid
flowchart TB
    A[Agent sandbox] --> C[COG runtime]
    B[Inference tenant] --> C
    D[Customer job] --> C
    subgraph C[COG layer]
        E[Sandbox boundary]
        F[Mediation gateway]
        G[Memory protection and scrubbing]
        H[Bounded scheduler and quotas]
        E --> F
        F --> G
        F --> H
    end
    C --> I[AMD adapter]
    C --> J[Intel adapter]
    C --> K[NVIDIA adapter]
    I --> L[GPU hardware and firmware]
    J --> L
    K --> L
```

### 1. Workload sandbox

Run each workload inside a lightweight isolation boundary, such as a microVM or a gVisor/Kata-style sandbox. Workloads should not access the host GPU driver directly; GPU operations are exposed through the COG-controlled interface.

### 2. Mediation gateway

Route GPU requests through a narrow interface that checks permissions and quotas. Keeping the exposed operation set small is intended to reduce the amount of driver functionality reachable by an untrusted workload and make the policy boundary easier to audit.

### 3. Memory protection

Give tenants separate GPU memory regions where the platform allows it, and scrub memory before reassignment. The strength of this protection depends on what the GPU, firmware, and driver actually enforce.

### 4. Bounded scheduling

Track GPU time per tenant and schedule work in bounded slices where possible. The goal is to limit monopolization and make fairness and latency behavior measurable, including on hardware with limited preemption support.

### 5. Vendor adapters

Keep policy and runtime concepts separate from vendor-specific GPU interfaces. The project is intended to explore adapters for AMD, Intel, and NVIDIA hardware, while documenting the differences and limitations of each platform rather than assuming identical guarantees.

## Security goals and limitations

COG is designed around three goals:

1. **Data isolation:** prevent a tenant from observing another tenant’s data.
2. **Resource fairness:** prevent a tenant from consuming unbounded GPU time at the expense of others.
3. **Host protection:** prevent a compromised workload from reaching the host through unrestricted GPU-driver access.

These are goals to validate, not blanket guarantees for every GPU. Software cannot create memory isolation, preemption, or protection boundaries that silicon and firmware do not provide. Where a platform lacks those capabilities, COG may reduce exposure but cannot eliminate the risk. The threat model and test results should state those limits explicitly.

## Initial research and development plan

| Stage | Focus |
| --- | --- |
| 1 | Review related work, including gVisor, Kata Containers, and GPU isolation research; write the threat model. |
| 2 | Establish baseline measurements for containers, MIG, MPS, and VFIO passthrough. |
| 3 | Prototype a sandbox and mediation gateway on one GPU platform. |
| 4 | Add memory scrubbing and per-tenant quotas. |
| 5 | Implement bounded scheduling and measure p99 latency under multi-tenant load. |
| 6 | Prepare a public release, OCI/containerd integration, and a write-up of results and attacks tested. |

## How success will be measured

Evaluation should compare shared-GPU behavior with an unshared baseline and report:

- Which known cross-tenant leakage tests are blocked, and on which hardware and software versions.
- The effect of sharing on p99 latency under a stated workload and tenant mix.
- Throughput overhead versus the unshared baseline.
- Scheduling fairness and the maximum observed delay between a tenant’s GPU time slices.
- The exact security limitations imposed by each vendor’s hardware, firmware, and driver.

The acceptable throughput-overhead target should be chosen after the baseline measurements, not assumed in advance.

## Project status

COG’s architecture and evaluation plan are the focus: the security model, supported platforms, and measured guarantees need to be established through implementation and testing. Claims about isolation should be tied to reproducible results on specific hardware and software configurations.

## Contributing

Contributions are welcome in areas such as threat modeling, prior-art research, prototype implementation, platform adapters, benchmarks, and security testing. Please include the relevant hardware and software configuration with platform-specific findings so results can be interpreted and reproduced.
