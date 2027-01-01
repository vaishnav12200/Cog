# COG beta roadmap

Status: proposed execution plan, 28 December 2026. This roadmap describes future work; it does not change the current simulation-only status.

## Beta objective

Ship a reproducible Linux service that lets two or more isolated client processes share one tested GPU through COG's typed API, with trusted tenant identity, enforced resource limits, allocation cleanup, and measured scheduling behavior.

Start with one host, one device, one vendor backend, and one small workload. Expand after the beta passes correctness, reliability, and performance gates. Keep the mock backend as the deterministic reference implementation.

The first hardware workload should be a fixed, host-owned compute operation over tenant buffers. Arbitrary tenant kernels, model inference frameworks, and transparent CUDA compatibility are separate projects. The existing `Launch { work_ns }` represents simulated time; hardware support needs a real operation descriptor and completion contract.

## Release sequence

| Stage | Outcome | Indicative engineering time | Exit requirement |
| --- | --- | --- | --- |
| 0: repair M1 | Reliable simulation and failure handling | 3–5 days | Regression and failure-injection tests pass |
| 1: service alpha | Trusted sessions and bounded IPC using the mock | 1–2 weeks | Separate clients cannot impersonate tenants or bypass limits |
| 2: hardware alpha | One real backend and fixed compute workload | 2–3 weeks | Reproducible correctness and cleanup on identified hardware |
| 3: beta candidate | Contention, reliability, metrics, and packaging | 1–2 weeks | Release gates below pass |
| 4: private beta | Repeated use by 2–3 pilot users | At least 2 weeks of observation | Pilot evidence supports expansion |

These are planning ranges for a developer familiar with Rust and Linux, with a GPU host available. Hardware access, driver behavior, and platform review can extend the schedule. Stages are gated by evidence rather than dates. Stage 1 can proceed while hardware access is being arranged.

## Stage 0: make the simulation a dependable baseline

Implementation status: complete; revalidated on 29 December 2026. Exact dispatch budgets, quarantine and accounting, retryable tenant teardown, bounded batch admission, duplicate rejection, and failure/regression coverage are implemented. Teardown closes the tenant permanently; synchronous scheduling retains no jobs between calls, so no persistent queue cancellation is needed. See `ARCHITECTURE.md` for the resulting contracts.

Validation on 28 December 2026: 28 workspace tests passed; `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features --offline -- -D warnings`, and the mock CLI passed. Dependency policy passed using `CARGO_HOME="$PWD/target/cargo-deny-home" target/cargo-deny-root/bin/cargo-deny --offline check`; it reported a duplicate-version warning for `syn`. The advisory check used cached data and does not establish coverage of newly published advisories. No external dependencies were added.

1. Enforce `max_dispatch_slices` inside the tenant loop. Test budgets smaller than the active tenant count and budgets ending halfway through a round.
2. Track allocations immediately after backend allocation. On scrub failure, retain ownership and charge usage until successful cleanup; quarantine the allocation so reads, writes, and launches cannot expose it. Never release unsanitized storage for reuse.
3. Add tenant cleanup that rejects new work, cancels queued jobs, and attempts every allocation cleanup even if one fails. Return a structured report of remaining resources. Test scrub and free failures independently.
4. Specify launch quotas: direct simulated launches limit total duration; scheduled jobs currently limit slice duration. Introduce explicit job admission and outstanding-work limits so a bounded dispatch run cannot admit unlimited queued work.
5. Add regression coverage for stale handles, foreign writes/frees, request quota exhaustion, invalid ranges, arithmetic boundaries, duplicate job IDs, and backend errors. Verify scrub-before-free ordering with an instrumented backend; checking zeros after reallocation alone cannot establish that ordering.

Exit: existing tests plus these regressions pass; failure paths preserve ownership and accounting; dispatch count never exceeds the configured budget. Run format, Clippy, workspace tests, and dependency policy checks.

## Stage 1: trusted service boundary

Implementation status: complete for the tested Linux mock service alpha on 29 December 2026. The configured supervisor uses bubblewrap isolation, strict versioned IPC, trusted sessions, bounded dispatch, JSON audit collection, and retryable shutdown cleanup. All 39 workspace tests and the configured two-client sandbox demo pass. See [STAGE_VALIDATION.md](STAGE_VALIDATION.md) for acceptance evidence and platform limits, and [SERVICE_PROTOCOL.md](SERVICE_PROTOCOL.md) for the implemented contract.

Build a small host daemon and client library around the current gateway. Keep policy and quota configuration in the trusted daemon.

- Use a local Unix-domain connection for beta IPC. Have the supervisor launch each client with a dedicated inherited connection bound to its tenant. Do not accept tenant identity, policy, or quota from request payloads. Document descriptor inheritance and close unintended descriptors.
- Maintain a trusted session registry with active, revoked, and closing states. Revoke before cleanup; reject subsequent messages from that connection.
- Version the protocol and bound message size, read length, outstanding requests, queue depth, and connection count. Define timeouts and malformed-message handling before accepting untrusted traffic.
- Keep gateway/backend state under one bounded dispatcher initially. Do not hold unrelated administrative operations behind unbounded backend work.
- Apply one documented Linux sandbox configuration that denies direct GPU device access and access to other clients' connections and data. Verify this from inside the client sandbox.
- Install a tracing subscriber; record session, tenant, request, operation, decision, duration, and error category without recording buffer contents or credentials.
- Add integration tests using separate processes: identity tampering, unknown/revoked sessions, disconnect cleanup, request floods, and attempted direct device access.

Exit: a scripted two-client mock demonstration passes all identity checks in `SANDBOX_BOUNDARY.md`, including teardown. Publish the tested host and sandbox configuration. This validates that configuration, not a general sandbox guarantee.

## Stage 2: one real GPU backend

Implementation status: complete on 30 December 2026 for bounded fixed compute on the documented NVIDIA platform, with fail-stop recovery. Five two-client sandboxed hardware runs, the explicit recovery test, and 41 portable regression tests passed. See [Stage 2 acceptance](hardware/STAGE2_ACCEPTANCE.md) for evidence and unsupported behavior. Hardware time budgets are observed, not enforced by preemption.

First inventory the GPU host available to the team. Record device model, driver, firmware where available, kernel, runtime, and required privileges. Select the initial backend based on that available test platform; a vendor decision is not a prerequisite for Stage 0.

Before implementation, write a capability matrix covering allocation ownership, context isolation, synchronization, clearing, reset behavior, execution timing, and preemption. Mark unsupported or unknown capabilities explicitly.

1. Extend the backend contract with fixed operation descriptors, completion/fence semantics, capability reporting, and typed failures. Distinguish submission success from execution completion.
2. Implement allocation, transfer, synchronization, explicit clearing, and release. Charge driver-visible resource usage conservatively and document resources outside the quota.
3. Implement a small host-owned operation, such as vector addition, with known expected results. Validate every buffer reference, ownership, range, and work dimension before submission.
4. Clear memory and wait for clear completion before exposure or release. Quarantine on failure. Test byte patterns across tenant reuse and stale handles; document the memory paths the test actually covers.
5. Execute bounded work units where supported. Measure actual elapsed device and host time. A requested time interval is not hardware preemption; report overruns and supported granularity.
6. Add readiness, unhealthy-device handling, and a recovery policy. Do not automatically replay operations whose completion is ambiguous. On restart, resolve or invalidate old device resources before admitting new clients.

Exit: two client processes produce correct results through the daemon, foreign buffer access fails, quotas and teardown work, and the hardware test report is reproducible. If the platform cannot support the selected isolation or scheduling objective, narrow the supported behavior before continuing.

## Stage 3: beta release gates

Reliability/packaging update, 1 January 2027: the sustained harness passed a one-minute GPU check and controlled failure cleanup. Candidate bundles passed local unpack/checksum/hardware smoke checks. Actual 24-hour execution and a clean-host installation remain pending. See [qualification evidence](qualification/2027-01-01/RESULTS.md). The performance gate is still open.

Implementation status: started on 30 December 2026. The initial direct-versus-socket GPU measurement harness is implemented and its five-repeat baseline is recorded. Initial losses of 28.4% (one client) and 49.3% (mixed two-client) miss the 15% target. Sustained reliability and release packaging remain unvalidated. See [STAGE3_STATUS.md](STAGE3_STATUS.md) for evidence and the next work queue.

Treat the following numbers as initial release targets, not existing measurements. Freeze workload sizes and acceptance budgets before optimizing. If a target proves unsuitable, record the measured reason and revise it explicitly.

| Area | Required evidence |
| --- | --- |
| Correctness | All unit, property, process-boundary, and hardware integration tests pass on the supported configuration |
| Identity | Forged, revoked, and unknown sessions never dispatch backend work |
| Memory | Tenant quotas hold; foreign/stale handles fail; failed scrubs quarantine resources; successful teardown returns active allocations to baseline |
| Admission | Message, queue, outstanding-job, and dispatch limits hold under hostile input |
| Scheduling | In simulation, exact dispatch limits and fairness invariants hold; on hardware, report observed work-unit duration and interference without asserting unsupported preemption |
| Reliability | A 24-hour contention run completes without daemon crash, deadlock, unbounded queue growth, or unexplained growth in live allocations |
| Recovery | Client disconnect, daemon restart, backend failure, and failed cleanup have tested outcomes; unresolved resources are visible and unavailable for reuse |
| Performance | Publish throughput and p50/p95/p99 latency over at least five measured runs, with warm-up, workload, host, software versions, and tracing configuration recorded |
| Performance budget | Initial target: at most 15% throughput loss versus the same backend operation invoked directly, for the chosen representative workload; separately report IPC/control latency for tiny requests |
| Reproducibility | A fresh supported host can build, run the demo, run validation, and generate the benchmark report from documented commands |

Compare both single-tenant COG against direct execution and multi-tenant COG against the same aggregate workload. Publish per-tenant outcomes so aggregate throughput cannot conceal starvation. Include a long-running tenant alongside a short-job tenant. Report unfinished jobs and failures alongside latency percentiles.

Release artifacts: tagged source, daemon/client binaries or reproducible builds, sample host policy, sandbox configuration, validation script, platform support matrix, benchmark report, threat-model update, and known limitations.

## Stage 4: learn from a small private beta

Recruit 2–3 pilot users with workloads that fit the fixed operation API. Collect setup failures, correctness failures, latency under contention, quota denials, cleanup failures, and recovery time. Keep deployment to the supported single-host configuration during this observation period.

Expand only after the release gates remain satisfied over at least two weeks, pilot workloads complete reliably, no unresolved identity or cross-tenant access defect remains, and measured performance fits the agreed budget. A second environment should reproduce the results before broad platform claims.

Then prioritize based on evidence:

1. Broader workload support and client ergonomics if the fixed API is the main adoption barrier.
2. A second vendor backend if portability is blocking users; run the same conformance suite and publish platform-specific differences.
3. Weighted scheduling, priorities, and cancellation if measured contention requires them.
4. Multi-device placement and fleet integration after single-host resource lifecycle and recovery are stable.
5. Wider public beta after external review of the session boundary, backend implementation, and documented claims.

Transparent framework integration, arbitrary kernel execution, multi-node orchestration, and strong hardware isolation claims each require their own design and validation work. Do not bundle them into the first beta.

## Immediate work queue

Start with these small, reviewable changes in order:

| Order | Deliverable | Completion check |
| --- | --- | --- |
| 1 | Fix scheduler dispatch budget | Two active tenants with budget one produce exactly one dispatch |
| 2 | Add backend failure-injection test fixture | Tests can independently fail allocation, scrub, free, and launch |
| 3 | Preserve accounting and quarantine after scrub failure | Failed allocation scrub cannot leak usable handles or evade accounting |
| 4 | Add tenant teardown and retryable cleanup reports | Partial cleanup failure preserves remaining records and allows safe retry |
| 5 | Specify protocol, session lifecycle, and admission limits | Written contract maps directly to process integration tests |
| 6 | Build daemon and two-client mock integration | Trusted session binding and disconnect cleanup work end to end |
| 7 | Record available GPU platform and capability matrix | Initial hardware backend scope is explicit and testable |

Items 1–4 are implemented as part of Stage 0. Continue with item 5. Each change should include focused validation and update the relevant architecture or boundary documentation when behavior changes.
