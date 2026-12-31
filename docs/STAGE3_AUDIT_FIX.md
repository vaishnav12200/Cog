# Audit optimization and performance qualification

31 December 2026. The audit implementation is improved and enabled by default. **Performance item 1 is not complete:** the fixed-workload 15% throughput-loss gate remains missed. This report does not replace the target with a weaker one.

## Change and preserved behavior

The previous JSON subscriber serialized fields directly into an unbuffered stderr writer, producing many small output calls per event while holding the stderr lock. The new default `buffered-audit` implementation serializes exactly one event into a byte vector, appends its newline, and calls `write_all` under the stderr lock once for a normal full write.

There is no cross-event queue, delayed batch, event sampling, event filter or background log thread. All existing events and fields remain present. Per-thread event ordering remains synchronous; no cross-thread global chronological ordering was guaranteed before this change. Partial writes retain `write_all` behavior. Existing best-effort sink-error behavior is unchanged; this is not a new durable log-storage guarantee. The stderr sink remains unbuffered and there is no new explicit fsync policy.

Serialization/allocation moves outside the stderr lock, reducing time holding that lock. Memory is one serialized record per concurrent event emission, rather than a growing event backlog. The vector is released after each event. Long-run memory/log rotation still requires the separate reliability qualification.

Tests verify byte-for-byte equality with the old JSON-plus-newline encoding, one successful normal output call, partial writes, and broken-pipe behavior. The process benchmark's real output is also checked for matching audit event identities and outcomes across variants.

## Controlled audit-writer A/B

Reproduction:

```sh
scripts/stage3_ab.py --cuda --processes --audit --audit-ab --pairs 6 --samples 100 --warmup 20 --output target/audit-writer-ab-new
```

The runner builds the streamed baseline with `--no-default-features` and the candidate with `buffered-audit`, copies them to separate read-only executable paths, records/verifies their digests, and alternates order over six pairs. Both use sandboxed clients, all audit events, identical workloads, regular-file audit sinks and explicit completion/readback/cleanup checks. Each invocation contains five direct/service repeats for both one-client and mixed-size workloads.

[Audit-writer results and compressed raw evidence](benchmarks/stage3-audit-fix/writer-ab/summary.json):

| Workload | Streamed median socket jobs/s | Single-record median socket jobs/s | Median paired throughput factor |
| --- | ---: | ---: | ---: |
| One client, 65,536 words | 1,321 | 12,200 | 9.31× |
| Mixed clients, 32 / 65,536 words | 1,437 | 16,832 | 11.61× |

All 12 invocations contained the same ledger of **9,390 audit events each**, with matching message, operation, decision, error-category and tenant/session identities. Every planned sample completed and allocation cleanup succeeded. Both workloads improved in every pair. This supports enabling the audit fix by default; it does not prove the release performance target is met.

Legacy behavior remains available for diagnosis with `--no-default-features`, or `scripts/measure-stage3.py --legacy-audit`. The framing A/B runner uses explicit features with defaults disabled so old/new audit variants cannot accidentally become identical. `--audit-ab` rejects a common `--buffered-audit` flag that would invalidate its baseline.

## Interaction with framing

[Six framing pairs with the new audit writer in both variants](benchmarks/stage3-audit-fix/framing-ab/summary.json) had median paired socket throughput changes of +12.7% for one client and +2.3% for mixed clients. Individual pairs ranged from -21.1% to +35.4%, and -4.6% to +14.7%, respectively. Every invocation's audit-event ledger matched. The gain was not consistent enough to enable coalesced framing by default; it remains opt-in.

## Longer-window qualification

Reproduction of the new default, with auditing enabled:

```sh
scripts/measure-stage3.py --cuda --processes --audit --balanced --unprofiled-only --samples 1000 --warmup 100 --output target/audit-qualification-new
```

[Qualification metadata and raw measurements](benchmarks/stage3-audit-fix/qualification/summary.json) preserve six balanced direct-first/service-first pairs for each workload. This uses 1,000 measured jobs and 100 warm-up jobs per tenant, rather than the short 100-job A/B windows. There is no optional profiling overhead. Both client isolation and the deployed JSON subscriber remain enabled.

| Workload | Socket median jobs/s | Loss vs direct median | 15% gate |
| --- | ---: | ---: | --- |
| One client, 65,536 words | 12,576 | 64.9% | Missed |
| Mixed clients, 32 / 65,536 words | 18,154 | 51.6% | Missed |

Paired losses varied substantially, and every qualification pair missed 15%. This rules out declaring the performance item finished on the basis of the audit improvement. The qualification and short A/B sets have different windows; their percentages should not be read as a time-series regression.

Evidence was recorded from the working tree based on e0645c0 on the documented RTX 3050 / NVIDIA 620.85.02 platform. GPU clock/temperature/power-state snapshots are retained by the A/B runner, but host scheduling and within-run clock changes remain uncontrolled. There is no performance claim beyond these workloads and settings.

## Verification and next work

The audit-specific tests, service/sandbox tests, formatting, all-feature Clippy, Python analysis tests and dependency-policy checks pass. Default service behavior now uses the single-record writer; policy, ownership, quotas, protocol framing, completion semantics and client isolation are unchanged. No source-level performance target, request auditing, or correctness gate was removed to improve the result.

The audit bottleneck has a measured fix. The remaining synchronous IPC/dispatch/backend interaction needs a separate profile and design investigation before item 1 can be closed. Further work must preserve auditing and the frozen workload, or explicitly agree on a new representative workload and justify it before measurement; simply making the kernel larger to hide overhead is not acceptance evidence.

No 24-hour run was started. Reliability, recovery-under-load, long-run log bounds and release packaging remain separate open gates.
