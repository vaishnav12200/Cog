# Benchmarks

## Stage 3 measurement layer

The new `scripts/measure-stage3.py` builds a release tool comparing direct fixed compute with real Unix-socket clients, preserving raw per-tenant samples and host metadata. It is separate from Criterion, uses thread clients without sandboxing, and does not yet validate deployed-service overhead. See [Stage 3 status and recorded baseline](STAGE3_STATUS.md). Initial GPU results miss the roadmap's 15% throughput-loss target; no production performance claim is made.

## Available benchmark

Run the Criterion benchmark suite with:

```sh
cargo bench -p cog-bench
```

`crates/cog-bench/benches/overhead.rs` measures:

- Gateway `Query` handling, including policy checking, request accounting, mock query, and tracing call overhead.
- Scheduler execution for batches of 1, 16, and 128 tiny jobs across four tenants, reporting throughput in jobs per second.

The gateway benchmark reports time per request through Criterion's one-element throughput. The scheduler benchmark reports total elapsed benchmark time and throughput per input job; it is not yet a separately instrumented nanoseconds-per-job statistic.

## Interpretation

These are userspace simulation benchmarks, not GPU performance results. They do not include sandbox startup, driver calls, device execution, memory transfer, synchronization, firmware behavior, or real multi-tenant interference. Tracing subscriber configuration may also affect observed gateway costs.

Do not compare these figures with MIG, MPS, VFIO passthrough, or an unshared GPU. Such comparisons require hardware, a controlled workload, repeated runs, and explicit platform/version metadata.

## Planned benchmark record

When publishing results, include:

- Commit, Rust toolchain, OS/kernel, CPU, and benchmark configuration.
- Backend and device/driver/firmware details for any hardware runs.
- Tenant count, workload distribution, quotas, slice length, and warm-up/measurement duration.
- Throughput and p50/p95/p99 latency, including unshared baseline.
- Memory isolation checks and the exact tests attempted.
- Whether kernel preemption is hardware-supported and the granularity observed.

The overhead target will be set after M2 baselines and real backend measurements, not chosen from mock results.
