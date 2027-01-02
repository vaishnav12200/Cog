# Deadline experiment and candidate runtime checks

2 January 2027. The user explicitly deferred the 24-hour run. No long-run job is started by this work. Performance and fresh-host acceptance remain open.

## Experimental socket deadline implementation

The `poll-deadlines` feature makes each server socket nonblocking once, then attempts IO directly. When the socket would block, it waits through rustix's safe readiness API using the remaining time until the existing absolute deadline. Interrupted waits recompute remaining time. EOF/errors return through the existing frame parser and cleanup lifecycle. There is no configured busy-spin mode.

The default path remains the previous socket-timeout implementation. Neither path changes frame limits, JSON/wire bytes, version checks, sequence checks, policy, quotas, allocation ownership, completed-work synchronization, client isolation or audit collection. Session lifetime continues to cap IO deadlines. As before, these are IO wait bounds, not CPU scheduling or GPU preemption guarantees.

Tests cover fragmented input that cannot finish by repeatedly extending a deadline, peer close/EOF, write backpressure, revocation, and all existing service/sandbox boundaries. The implementation uses the already-resolved rustix dependency through an optional event feature; unsafe code is not added to the service crate.

Reproduce the explicitly opt-in experiment with audited sandboxed GPU clients:

```sh
scripts/stage3_ab.py --cuda --processes --audit --buffered-audit --deadline-ab --pairs 6 --samples 200 --warmup 50 --output target/deadline-ab-new
```

The runner requires the same improved audit writer in both variants and refuses to combine independent audit/deadline A/B selections. It copies and verifies separate executable snapshots, alternates order, retains GPU snapshots and raw reports, validates outputs/cleanup, and compares audit-event ledgers. A nominal throughput percentage is not a release-performance pass when direct baselines are unstable.

## Observed trial results

[The complete results](benchmarks/stage3-poll-deadlines/summary.json) preserve 12 successful audited GPU invocations and all compressed raw reports/logs. Each invocation produced 20 direct/service reports. Every trial had the same 15,240-event audit ledger, and all planned outputs and cleanup checks passed.

Median paired poll-versus-timeout socket throughput changes were -5.2% for one client and -14.7% for mixed clients. Pair ranges were -54.2% to +22.3% and -38.5% to +84.9%. There is no consistent improvement supporting default enablement.

The direct-execution median rates ranged from 429 to 18,853 jobs/s for the one-client workload and 440 to 27,239 jobs/s for mixed workloads—a 44× / 62× variation. Some nominal loss percentages look favorable only because direct execution slowed too. This instability prevents a release-performance conclusion; the recorded GPU snapshots and raw rates must be retained. No host power/clock settings were changed, and no definitive cause of the baseline swings has been established. Future performance qualification needs a quiet, controlled baseline before choosing another optimization.

The experiment remains opt-in. The existing timeout implementation, buffered audit writer, workloads and 15% gate remain unchanged. Regression verification passed 56 Rust tests and 13 Python tests; the poll feature also passed its explicit service suite. Cached dependency checks, formatting and all-feature Clippy passed. No 24-hour run was started; package checks use only a short mock smoke qualification.

## Runtime preflight

`scripts/check-runtime.py` checks Linux, the expected architecture, bubblewrap namespace startup and checksum tooling. With `--manifest MANIFEST.json`, it also checks the build's libc requirement numerically and the packaged executables' dynamic-library resolution. Loader output uses the C locale so missing-library detection does not depend on the operator's language. Missing tools, unresolved libraries, unsupported architecture or failed namespaces produce a nonzero result.

```sh
scripts/check-runtime.py --manifest target/package-cuda-final/cog-candidate/MANIFEST.json --output target/runtime-check-new.json
```

The preflight never installs packages, changes host GPU settings, adjusts namespace/security policy, or starts a soak run. It does not claim that the machine is fresh or that the GPU driver/device is isolated correctly. Tests check failure on an unsupported architecture or namespace error and ensure the result's scope remains preflight-only.

Candidate packages now include `check-runtime.py`; their `check-package.sh` verifies checksums before invoking it, then exercises the sandboxed demo and short mock/hardware qualification. Candidate building is explicitly limited to the currently validated x86_64 Linux target. A failed ABI check on another host requires rebuilding for an agreed supported baseline, not bypassing the check.

The actual clean-host gate still needs a second supported host/image. Passing preflight on this build host or unpacking into another directory does not establish that gate.


## Candidate check result

The updated candidate was built, unpacked outside the repository, and passed checksum verification, its packaged runtime preflight, the sandboxed demo and a two-second mock smoke. [The local result](benchmarks/stage3-poll-deadlines/package-local-smoke.json) explicitly records same-host scope. [The separate preflight record](benchmarks/stage3-poll-deadlines/runtime-preflight.json) confirms current architecture/libc/loader/profile checks. Neither result closes the clean-host gate. The generated candidate is at `target/package-runtime-preflight/cog-candidate.tar.gz` and remains labelled `candidate_not_beta`.
