# COG

### A vendor-neutral, simulation-first foundation for safer GPU sharing

COG is a Linux userspace isolation layer in development. It is designed to sit between sandboxed tenants—such as AI agents and inference jobs—and GPU drivers, mediating GPU access, tracking per-tenant memory quotas, scrubbing memory before reuse, and scheduling work in bounded slices.

**Milestone 1 is simulation-only.** The workspace includes a mock backend and does not communicate with a physical GPU. Mock tests can validate COG's own accounting and policy logic, but they cannot establish real hardware isolation, secure erasure, or kernel preemption.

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
| `cog-service` | Initial host-bound Unix-socket service and two-process mock demo. |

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

Run the initial service demo with `cargo run -p cog-service`. Its [protocol and remaining Stage 1 work](docs/SERVICE_PROTOCOL.md) are documented separately; the demo does not sandbox its child processes.

## Project status

See the [beta roadmap](docs/BETA_ROADMAP.md) for the staged plan, acceptance gates, and immediate implementation queue.

The current milestone establishes types, a mock backend, policy gateway, memory manager, scheduler, tests, and benchmark scaffolding. Linux sandbox integration, vendor GPU backends, and real-hardware evaluation are future work. No GPU driver code is included.

## Security limitations

The mock backend enforces ownership in its own in-memory API and retains freed regions so tests can check scrubbing before reuse. Real device memory, caches, firmware, and driver behavior are not represented. Similarly, simulated time slices bound the model only when execution yields at each slice boundary; a real GPU may not preempt an arbitrary long-running kernel. COG does not yet provide tenant authentication, sandboxing, side-channel resistance, or host protection.

Do not use this milestone as a production security boundary. Read [`docs/NON_GOALS.md`](docs/NON_GOALS.md) before interpreting results.

## Prior art

The initial list in [`docs/PRIOR_ART.md`](docs/PRIOR_ART.md) is intentionally limited to projects identified for review. Technical comparisons and citations remain to be verified; no unsupported claims are made.

## License

COG is licensed under Apache-2.0. See [`LICENSE`](LICENSE).
