# Stage 3 profiling and first framing experiment

Status: profiling implemented and an opt-in optimization tested, 30 December 2026. The performance gate remains open. The original baseline under `benchmarks/stage3-initial/` is unchanged. These measurements still use thread clients over real Unix sockets, not sandboxed client processes, and no tracing subscriber is installed.

## Implementation

- `profile::Capture` owns preallocated per-worker records with a validated maximum capacity of 4,096, an explicit sample interval, sequence window, and eligible/sampled-out/omitted counters. It has no shared collector lock. Capture buffers are allocated before timed workloads. Records are exported after the run, never added to tenant protocol messages, and contain no payload bytes.
- `Client::request_profiled` and `Service::serve_profiled` separate JSON codec time from socket IO/wait time. Server records include dispatcher wait, lock hold, gateway wall time, backend-reported host/device durations, and common-origin timestamps. Profiling-disabled paths do not allocate capture record buffers or perform the optional phase clock reads.
- Each measured client/server record is joined by session, tenant, and sequence. The analyzer checks chronological ordering, sample windows/counts, omission accounting, duplicate/incomplete records, pair coverage, completed requests, and cleanup. Setup, warm-up, readback and teardown are excluded. Profiles retain chronological records alongside the existing sorted latency distributions.
- `--balanced` runs six direct/socket pairs per workload, alternating which runs first. Both profiling modes are exercised with three on-first and three off-first orders; those orders are not perfectly correlated with direct/socket order. The original five-repeat mode remains available.
- The optional Cargo feature `coalesced-frames` copies the existing length header and serialized body into one bounded frame and calls `write_all` once. It keeps the same bytes, validation, deadlines, authorization, accounting, synchronization and flush semantics. It adds a bounded allocation/copy and remains disabled by default. Partial writes and transport failures still use `write_all` semantics.

## Reproduce sequentially

```sh
scripts/measure-stage3.py --cuda --balanced --samples 1000 --warmup 100 --profile-every 16 --output target/profile-split-new
scripts/measure-stage3.py --cuda --balanced --coalesced-frames --samples 1000 --warmup 100 --profile-every 16 --output target/profile-coalesced-new
```

Use different output paths. Set `--profile-every 1` for full sampling and `--profile-capacity` for a smaller hard cap (1–4,096). Sampling reduces optional timing on client/server requests; the direct path retains its outer call-duration measurement for every job and stores selected detailed records. Each report declares sampling/capacity/counters. Samples beyond capacity are counted and omitted, not silently treated as recorded. The output schema is now 2. Unprofiled throughput remains the authoritative performance observation.

## Evidence

Each directory includes metadata and compressed raw JSON lines (`gzip -dc runs.jsonl.gz`):

- [Full-rate, 200 samples / 20 warm-up](benchmarks/stage3-profile/full-rate/summary.json).
- [One-in-16 sampled split framing, 1,000 samples / 100 warm-up](benchmarks/stage3-profile/sampled-split/summary.json).
- [Same sampled workload with coalesced framing](benchmarks/stage3-profile/sampled-coalesced/summary.json).

Each controlled set has 48 complete reports, covering two workloads, six repeats, two profiling settings and direct/socket execution. Raw records are preserved beside the summaries. They were collected from the uncommitted implementation based on 329ef71; this is diagnostic working-tree evidence, not a tagged release benchmark.

## Findings

Full-rate instrumentation was material: socket median throughput changed by -12.5% for one client and -26.4% for mixed clients relative to its unprofiled runs. We therefore repeated with one-in-16 sampling. In the larger sampled set, socket profiling-on/off throughput differed by roughly +2.4% / +2.6%, while direct throughput also varied. This does not imply profiling improves execution; it shows that host/device variation remains material and a precise profiling overhead cannot be separated from noise using these runs alone.

Sampled phase medians for split framing:

| Phase | One client | Mixed: short tenant | Mixed: large tenant |
| --- | ---: | ---: | ---: |
| Client round trip | 51.5 µs | 69.4 µs | 69.1 µs |
| Client request JSON encoding | 0.32 µs | 0.31 µs | 0.34 µs |
| Server request JSON decoding | 0.81 µs | 0.97 µs | 0.90 µs |
| Server dispatcher wait | 0.07 µs | 13.2 µs | 12.7 µs |
| Gateway wall time | 25.8 µs | 29.8 µs | 29.0 µs |
| Server reply JSON encoding | 0.93 µs | 0.90 µs | 0.89 µs |
| Server reply write/flush | 7.34 µs | 6.90 µs | 6.96 µs |

The phase medians must not be summed into a synthetic request latency. Blocking frame reads include idle/peer time. Gateway wall time includes session bookkeeping and nested GPU execution. Backend host time does not include all validation/context/event destruction costs, and device time is nested within backend time. Records do not establish that JSON or policy checking is the dominant cost. Mixed-client dispatcher wait is visible and substantial.

## Controlled candidate: coalesced frame writes

The one-client server write median fell from 7.34 to 3.61 µs, and the client write median from 3.78 to 2.37 µs. These phase observations support fewer frame writes as a useful candidate. They do not establish an equivalent end-to-end improvement.

| Unprofiled measurement | Split frames | Coalesced frames |
| --- | ---: | ---: |
| One-client median socket jobs/s | 16,913 | 17,744 |
| One-client throughput loss vs its direct median | 54.6% | 49.5% |
| Mixed-client median socket jobs/s | 22,691 | 25,480 |
| Mixed-client throughput loss vs its direct median | 40.3% | 21.5% |

The split and coalesced sets were separate runs, not interleaved A/B versions. Their direct medians also changed (especially in the mixed workload), so differences cannot all be attributed to framing. Pair-to-pair losses are wide and retained in the summaries. Neither set establishes the 15% gate. Do not interpret a single favorable pair, or the earlier smaller full-rate experiment's mixed median, as acceptance.

## Verification

Tests cover profiling on/off wire and error parity, bounded sampling/omission accounting, sequence joins and missing/duplicate/wrong-phase rejection, controlled blocking backend dispatch, exact wire framing with one-byte partial writes, transport failure and oversized outbound frame rejection. The default regression suite and the service tests with coalesced framing enabled pass; Python analysis tests pass. Clippy checks all features with warnings denied. Measurement commands check all outputs and cleanup and reject incomplete sets.

## Subsequent procedure

The planned interleaved A/B and sandboxed-process procedure is now implemented and executed. See [STAGE3_PROCESS_REPORT.md](STAGE3_PROCESS_REPORT.md). It did not establish a framing win or pass the release performance gate.

## Next decision

Keep the optimization off by default. Add an interleaved split/coalesced A/B runner using separately named immutable binaries, enough warm-up and longer windows to quantify variability, and explicit GPU clock/temperature observations when available. Then carry the same workloads into the sandboxed-process harness with deployed audit collection and verify per-tenant tails, failures and tiny-query costs. Promote coalesced framing only if repeated uninstrumented comparisons confirm the improvement without correctness/fairness regressions. Driver timing probes are a separate safety-reviewed change if substantial backend residual remains.

The 24-hour sustained reliability run and release packaging gates are still unfulfilled. No long-running GPU task was started by this profiling work.
