# Stage 3 beta candidate work

Status: started, 30 December 2026. Stage 3 is not complete and the private beta is not ready. Initial performance measurements miss the roadmap's 15% throughput-loss target. No 24-hour reliability run has been started or completed.

## Deadline and installation follow-up

An opt-in readiness-based deadline implementation and a package runtime preflight were added on 2 January 2027. Default deadline behavior is unchanged. See [STAGE3_DEADLINES_AND_PREFLIGHT.md](STAGE3_DEADLINES_AND_PREFLIGHT.md) for scope, tests and evidence. The 15% and clean-host gates remain open.

## Current execution constraint

The user explicitly deferred the 24-hour run on 2 January 2027. Keep that job pending; continue performance and installation work. No long-run evidence is claimed.

## Reliability and packaging follow-up

On 1 January 2027, a one-service/context sustained harness, bounded rotating audit/heartbeat logs, RSS/accounting budgets, controlled disconnect/revocation tests, and candidate packaging were implemented. A one-minute two-client GPU qualification passed, with zero final managed allocations and no audit errors. Unpacked mock/CUDA candidate packages passed local smoke checks and checksum corruption rejection. See [RELIABILITY_AND_PACKAGING.md](RELIABILITY_AND_PACKAGING.md) and [recorded results](qualification/2027-01-01/RESULTS.md). The real 24-hour interval and fresh-host installation remain pending; short qualification does not pass those gates.

## Audit implementation follow-up

The single-record audit writer is enabled by default after all six A/B pairs improved audited throughput and all trial event ledgers matched. Longer-window qualification still missed the 15% gate (64.9% one-client loss, 51.6% mixed loss). The audit fix is complete; performance item 1 remains open. See [STAGE3_AUDIT_FIX.md](STAGE3_AUDIT_FIX.md).

## Sandboxed process / interleaved A/B follow-up

The next procedure completed on 31 December 2026: immutable split/coalesced executable snapshots, six alternating trial pairs, sandboxed clients, real JSON audit collection, output/readback and cleanup checks. Coalescing had no consistent deployed-process win and stays disabled. Audit cost is a major issue to investigate; even separate audit-off process results missed the 15% gate. See [STAGE3_PROCESS_REPORT.md](STAGE3_PROCESS_REPORT.md) for all evidence and remaining release requirements.

## Profiling follow-up

Bounded optional phase profiling, strict client/server sequence joins, six-pair balanced comparisons, and a one-in-16 sampled hardware run are implemented. A single-frame-write candidate is available behind the `coalesced-frames` feature, disabled by default. It reduced measured write phases but has not established the 15% end-to-end gate. See [the profiling report](STAGE3_PROFILE_REPORT.md) for raw evidence, perturbation, variation and next decisions.

## Implemented first slice

`cog-measure` compares the identical fixed u32 vector-add backend operation invoked directly and through the real Unix-socket service. It supports mock and explicit CUDA execution, five repeats, configurable warm-up/sample counts, and one-client and mixed-size two-client workloads. It checks output bytes, completion counts, and allocation cleanup. Per-tenant p50/p95/p99/max latencies and sorted sample durations are preserved in JSON lines. CUDA requests never silently fall back to mock.

The initial clients are threads, not separate sandboxed processes. This isolates direct-versus-IPC overhead for diagnosis; it does not meet the final deployed-service benchmark gate. Audit tracing has no subscriber in this harness. Device buffers are resident for measured requests: allocation, initial transfer, readback, and cleanup are outside the timed interval. All clients complete warm-up before measurement begins. Readback waits for every tenant's measured workload to finish, preventing verification traffic from affecting contention latency.

The direct mixed baseline executes the same aggregate job counts serially, interleaving tenants. The socket case uses concurrent client threads sharing the service's single dispatcher. The reported throughput uses aggregate completed jobs divided by the common-start-to-last-client-completion interval. It does not include sandbox launch, connection setup, driver/context startup, or model/framework overhead. Raw samples are sorted latency distributions, not chronological traces.

## Reproduce

Run on the documented GPU host with local socket permissions and available offline Cargo dependencies:

```sh
scripts/measure-stage3.py --cuda --samples 100 --warmup 10 --output target/stage3-baseline-new
```

Use a new output directory; the script refuses to overwrite existing evidence. It builds the release measurement executable, enforces a five-minute subprocess limit, and records commit, dirty-tree status, UTC time, CPU, kernel, Rust version, GPU/driver, subscriber configuration, raw measurements, and comparison summaries. Run without `--cuda` for a mock harness check; mock results cannot establish hardware performance.

The benchmark has 30-second coordination deadlines and the existing service's frame/session limits. Failures abort the measurement command; they are never counted as successful samples. Configured samples are bounded to 1–10,000 per tenant per repeat, and warm-up to at most 1,000. The allocation ceiling is 2 MiB of managed buffers per backend instance. Do not rebuild the same executable while running it.

## Initial observations

Evidence: [metadata and summary](benchmarks/stage3-initial/summary.json), [raw runs](benchmarks/stage3-initial/runs.jsonl). Recorded from the working tree based on commit 82bb964, with the new measurement code uncommitted. This is preliminary evidence, not a tagged release benchmark.

| Workload | Direct median jobs/s | Socket median jobs/s | Throughput loss | Initial 15% target |
| --- | ---: | ---: | ---: | --- |
| One tenant, 65,536 words | 21,566 | 15,434 | 28.4% | Missed |
| Two tenants, 32 / 65,536 words | 39,551 | 20,061 | 49.3% | Missed |

Each plan has five repeats with 10 warm-up and 100 measured jobs per tenant. Every planned sample completed and cleanup checks passed. Performance targets have not been relaxed to match these results. These tiny fixed workloads may be dominated by control costs; increasing work merely to hide overhead is not evidence of meeting the intended workload target. Freeze representative workloads and report control latency separately before optimizing or changing budgets.

Validation: 41 existing regression tests, formatting, all-feature Clippy with warnings denied, mock sandbox demo, and cached dependency-policy checks pass. The GPU measurement set completed all 20 direct/socket reports with correct readback and cleanup.

## Remaining execution queue

1. Profile serialization, lock wait, request handling, synchronization, and measurement overhead. Preserve this baseline while evaluating optimizations. Add request-level timing with bounded trace volume.
2. Add sandboxed client-process measurements with the same buffers/job counts and subscriber settings used in deployment. Add tiny-query latency and balanced/mixed contention plans. Repeat at least five times and report per-tenant starvation/failure outcomes.
3. Add a sustained reliability mode within one long-lived service/context. Current service configuration caps sessions at five minutes and request attempts at 100,000; a 24-hour run must deliberately define and validate longer-lived resource bounds rather than restart the service repeatedly and call that sustained reliability.
4. Validate the sustained mode with short runs first, including periodic allocation/free, disconnect/revocation, failure injection, and monitoring of live allocations, host memory, queue depth, and recovery results. Configure bounded/rotated audit logs.
5. Run the required 24 hours on a dedicated/available GPU, preserving heartbeat and final evidence. A completed short run or a scheduled job is not a passed 24-hour gate. Coordinate the uninterrupted host/GPU window before starting it.
6. Produce release build/packaging artifacts and fresh-host setup validation, rerun correctness/recovery checks, and publish the gate report. Leave every unmeasured/failed gate open.

Stage 3 remains blocked on the performance target, the actual 24-hour sustained GPU interval, and clean-host installation/release sign-off. Process-level benchmarks, a short sustained qualification, and locally tested candidate packaging are now available. The Stage 2 fixed-compute/fail-stop limits remain in effect.
