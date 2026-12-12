# Prior Art and Related Projects

This is a starting list of project names only. It is not a literature review, feature comparison, or claim that any listed system provides the same guarantees as COG. Citations, versions, and technical details should be added only after checking primary sources.

## Projects to review

- **gVisor** — userspace application-kernel sandbox. Relationship to GPU device access and COG's threat boundary: **TO VERIFY**.
- **Kata Containers** — container runtime using lightweight virtual machines. GPU passthrough and mediation details relevant to COG: **TO VERIFY**.
- **Firecracker** — microVM technology. GPU device exposure and intended comparison with COG: **TO VERIFY**.
- **NVIDIA Multi-Instance GPU (MIG)** — NVIDIA GPU partitioning feature. Exact supported devices, isolation properties, and comparison: **TO VERIFY**.
- **NVIDIA Multi-Process Service (MPS)** — NVIDIA multi-process GPU service. Scheduling and isolation properties relevant to COG: **TO VERIFY**.
- **CRIU** — checkpoint/restore for Linux userspace processes and containers. Relevance to GPU state and COG integration: **TO VERIFY**.

## Literature review to fill in

Add verified papers, project documentation, advisories, and related implementations here after review. For each entry record:

- Full title/authors or project name and primary-source URL.
- Publication/release date and version reviewed.
- Problem addressed, threat model, and hardware/software assumptions.
- Relevant results and limitations, with exact citations or sections.
- How it differs from COG and what design lessons apply.

## Other candidate work

Not yet researched. **TO VERIFY** — do not treat candidate names or claims as established prior art until checked against primary sources.
