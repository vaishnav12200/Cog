# COG

### A vendor-neutral, simulation-first foundation for safer GPU sharing

COG is a Linux userspace isolation layer in development. It is designed to sit between sandboxed tenants—such as AI agents and inference jobs—and GPU drivers, mediating GPU access, tracking per-tenant memory quotas, scrubbing memory before reuse, and scheduling work in bounded slices.

**The default service is simulation-only.** Milestones 0/1 use the mock backend. Stage 2 adds an opt-in NVIDIA backend with quota-controlled fixed compute through sandboxed tenant sessions. Mock tests validate accounting and policy logic, and cannot establish real hardware isolation, secure erasure, or kernel preemption.

> Software cannot create isolation that a GPU's silicon, firmware, and driver do not provide. COG's guarantees must be stated per platform and threat model.

## Design goals

- **Narrow mediation:** requests pass through an explicit, deny-by-default policy gateway.
- **Tenant memory accounting:** enforce per-tenant allocation quotas and scrub memory before it is released for reuse.
- **Bounded scheduling:** give active tenants round-robin opportunities with a configured maximum slice in the simulation.
- **Vendor-neutral boundary:** keep runtime policy separate from a `GpuBackend` trait so future vendor backends can expose their differences honestly.
- **Auditable behavior:** emit a tracing decision for each allowed or denied gateway request.

## Workspace

| Crate | Purpose |
| --- | --- |
| `cog-core` | Tenant, policy, quota, request/response, and error types. |
| `cog-backend` | `GpuBackend` trait and deterministic in-memory `MockBackend`. |
| `cog-gateway` | Policy and request-quota checks, request dispatch, decision logs. |
| `cog-mem` | Per-tenant memory quota, ownership accounting, scrub-before-free lifecycle. |
| `cog-sched` | Equal-share round-robin scheduler with bounded simulated slices. |
| `cog-cli` | Two-tenant mock scenario. |
| `cog-bench` | Criterion gateway and scheduler benchmarks. |
| `cog-service` | Host-bound Unix-socket service, bubblewrap supervisor, and JSON audits. |
| `cog-nvidia` | Experimental opt-in CUDA driver backend and fixed-compute hardware smoke test. |

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the request path and [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md) for security boundaries and limitations.

## Quick start

Run the simulation:

```sh
cargo run -p cog-cli
```

Run tests and benchmarks:

```sh
cargo test --workspace
cargo bench -p cog-bench
```

The CLI prints whether a cross-tenant read and over-quota allocation were denied, plus simulated p99 latency and the maximum scheduler slice. These are model results—not hardware benchmarks or real-GPU security claims.

Run the initial service demo with `cargo run -p cog-service`. Its [protocol and sandbox profile](docs/SERVICE_PROTOCOL.md) are documented separately. The demo requires bubblewrap and user-namespace support.

Stage 3 beta validation has [started](docs/STAGE3_STATUS.md). GPU measurements still miss the performance target. A [short sustained GPU qualification and candidate packaging](docs/RELIABILITY_AND_PACKAGING.md) now pass local checks; the actual 24-hour interval and clean-host installation remain pending.

## Project status

See the [beta roadmap](docs/BETA_ROADMAP.md) for the staged plan, acceptance gates, and immediate implementation queue.

Stages 0 and 1 are validated for the documented Linux mock configuration: policy, accounting, scheduling, host-bound IPC sessions, bubblewrap clients, and audit output. See the [validation report](docs/STAGE_VALIDATION.md). Stage 2 passed [fixed-compute hardware acceptance](docs/hardware/STAGE2_ACCEPTANCE.md) on the documented NVIDIA platform. Hardware execution remains opt-in and uses fail-stop recovery.

## Security limitations

The mock backend enforces ownership in its own in-memory API and retains freed regions so tests can check scrubbing before reuse. Real device memory, caches, firmware, and driver behavior are not represented. Similarly, simulated time slices bound the model only when execution yields at each slice boundary; a real GPU may not preempt an arbitrary long-running kernel. The mock service binds host-configured tenants to dedicated socket capabilities and applies a tested bubblewrap profile. It does not provide general tenant login, side-channel resistance, or platform-independent host protection.

Do not use this milestone as a production security boundary. Read [`docs/NON_GOALS.md`](docs/NON_GOALS.md) before interpreting results.

## Prior art

The initial list in [`docs/PRIOR_ART.md`](docs/PRIOR_ART.md) is intentionally limited to projects identified for review. Technical comparisons and citations remain to be verified; no unsupported claims are made.

## License

COG is licensed under Apache-2.0. See [`LICENSE`](LICENSE).
