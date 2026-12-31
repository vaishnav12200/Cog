# Next step: attribute the Stage 3 performance gap

Status: first profiling change implemented and framing candidate tested, 30 December 2026. See [STAGE3_PROFILE_REPORT.md](STAGE3_PROFILE_REPORT.md) for results and remaining A/B/process validation. This plan does not change the 15% throughput-loss gate or claim a proven cause for the preliminary 28.4% / 49.3% losses. Preserve the original evidence under `docs/benchmarks/stage3-initial/` unchanged.

## First change: diagnostic timings and controlled comparisons

Scope: `crates/cog-service/src/lib.rs`, `crates/cog-service/src/bin/cog-measure.rs`, `scripts/measure-stage3.py`, and `docs/STAGE3_STATUS.md`. Keep the tenant protocol, policies, quotas, ownership checks, completion semantics, and normal service behavior unchanged.

1. Add an opt-in measurement hook to separate frame serialization/deserialization from socket IO. Capture client round trip, request encode/write, reply decode, server decode, service mutex wait/hold, gateway wall time, and reply encode/write. Record blocking reads separately: they include idle time, peer work, and scheduling, and are not pure codec costs.
2. Collect bounded records per worker/client, with preallocated storage and no shared collector lock or log writes in the measured path. Export after measurement. Configure and report record capacity, sampling rate, and omitted-record count. Identify records by repeat, workload, session/tenant, existing sequence number, operation, and measurement phase; never record buffer contents. Keep chronological records separately from the current sorted latency samples.
3. Restrict analysis to measured compute sequences. Exclude setup, warm-up, readback, and teardown. Join client/server records by the existing sequence; reject mismatched, duplicate, or incomplete measurements rather than silently comparing different samples. Profiling-disabled mode must remain available and serve as the authoritative throughput measurement.
4. Retain the existing five-repeat reproduction mode. Add a balanced comparison mode with six alternating direct-first/socket-first pairs per workload, running profiling both off and on and counterbalancing that order too. Keep word counts, samples, warm-up, readback, build, and subscriber configuration identical across comparisons. Preserve per-pair results and variation, alongside the existing ratio of median throughputs. Record clock/temperature observations if the host permits them; do not change host GPU settings.
5. Compare the profiling overhead separately for direct and IPC modes. If instrumentation perturbation exceeds normal run variation, reduce sampling and repeat. Confirm any suspected bottleneck using an uninstrumented controlled experiment before attributing the performance gap.

The first target is an attribution report and one evidence-backed optimization candidate, not an immediate promise to meet 15%.

## Interpret the measurements correctly

The service has one shared mutex around session checks and the gateway/backend call. The gateway does not contain another mutex. Two clients therefore wait behind serialized backend work; per-tenant wait and tail latency matter even if aggregate throughput appears acceptable.

The current service timer starts after frame decoding and includes lock wait plus gateway work. It cannot explain total client round trip. CUDA's existing host timer starts after range validation and context activation, and ends before event objects are dropped. Device-event time is nested inside backend host time; it must not be added to that host time. Gateway time minus reported CUDA host time is an unattributed residual including validation/context/event-lifetime costs, not proven policy overhead.

Client waits overlap across tenants. Their sum is not elapsed wall time or throughput loss. Inspect mixed-workload lock occupancy, idle gaps, request completion counts and per-tenant p50/p95/p99/max on a common run timeline. Do not pool percentiles across repeats or conceal unfinished tenants in aggregate throughput.

If driver overhead dominates after this first report, add a separate isolated CUDA probe for context activation, event setup/recording, kernel submission, synchronization, elapsed-time lookup, and event destruction. Keep that FFI change separate for safety review and overhead calibration.

## Verification and acceptance for the first change

- Test profiling on/off parity for outputs, request counts, denials, cleanup, and protocol bytes. Ensure disabled profiling creates no unbounded collection.
- Test record caps and omitted counts, sequence joins, chronological ordering, warm-up/readback exclusion, and rejection of incomplete or duplicate comparison pairs.
- Use a controlled blocking test backend to establish that dispatcher wait and backend execution are recorded in the correct phases and dispatch remains serialized. Assert ordering and accounting boundaries rather than brittle exact nanosecond durations.
- Run `scripts/validate-stages.sh` and short mock measurement trials. Run release CUDA trials using the new balanced mode, keeping instrumented and uninstrumented evidence. Preserve output checks and cleanup failures as hard failures.
- Publish the phase report, profiling perturbation, per-pair spread, and remaining unattributed time. Identify the next optimization only when supported by this evidence. The existing performance gate remains open until the required measurements pass.

## Following changes

Second: implement one measured optimization, independently reviewable and reversible. Possible candidates to evaluate include bounded frame-buffer reuse, fewer frame writes, or reduced duplicate bookkeeping. Selection depends on profiling; none is an established culprit yet. Keep authorization, accounting, deadlines, completed-work synchronization and client isolation intact. Compare the same balanced uninstrumented workloads before and after, including per-tenant tails and failure paths.

Third: add separate sandboxed client-process measurements with the deployed audit subscriber/sink, tiny-query control latency, balanced and mixed compute contention, and failure/starvation reporting. The current thread-client baseline cannot establish the deployed-service gate.

Then: implement and test a long-lived service/context reliability mode with bounded accounting and rotated audit output. Validate short runs first and coordinate an uninterrupted GPU window before the required 24-hour run. Finish packaging and fresh-host reproduction checks before proposing the private beta.
