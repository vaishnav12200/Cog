# Non-goals for Milestone 1

M1 is a simulation-first foundation. It does not attempt to:

- Implement a new kernel, hypervisor, container runtime, OCI integration, or containerd shim.
- Communicate with a physical GPU or ship AMD, Intel, or NVIDIA driver code.
- Claim production-grade isolation or prove that real device memory is securely erased.
- Create hardware memory isolation, kernel preemption, or side-channel resistance in software.
- Authenticate tenants or implement a policy control plane.
- Provide weighted scheduling, priorities, deadlines, persistent job queues, or asynchronous cancellation. Basic synchronous batch admission limits are implemented.
- Guarantee real-GPU p99 latency or throughput overhead based on mock measurements.
- Replace hardware partitioning or vendor security features where silicon support is required.

These areas may be revisited in later milestones. Any hardware-dependent claim must be measured on identified hardware and documented with its limitations.
