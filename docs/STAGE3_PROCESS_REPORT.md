# Stage 3 interleaved A/B and sandboxed process measurements

Completed procedure, 31 December 2026. The profiling work reviewed by the user was committed as `ca9eccd`. This follow-up implements and executes the next measurement procedure; it does not complete the beta release gates.

## What changed

`cog-measure --processes` runs clients as separate bubblewrap processes with the same private device/process/filesystem profile as the service demo. Clients probe common GPU paths and unintended inherited socket descriptors before running. Each gets a dedicated tenant endpoint plus an isolated filesystem-backed benchmark control socket; no tenant protocol or production service behavior changes.

The control socket is mounted only into its owning sandbox. It coordinates Ready, Go, Done and Verify phases outside the tenant request API. All buffers are allocated, populated and warmed before Go. Clients report Done before waiting for Verify, so no output readback can interfere with another client's measured compute. The host records the common Go-to-last-Done interval, including control-marker IO/scheduling, and collects individual RPC latencies afterward. All output buffers are checked before sample reports are accepted. This control-marker overhead is explicitly part of process throughput, rather than an unreported estimate of wall time from independent client clocks.

Sample reports are bounded by the existing 64 KiB frame limit and by a 4,096-sample process-mode ceiling. Control IO, startup and child exit have 30-second deadlines; the service's frame/session limits still apply. Failed clients, incomplete reports, cleanup failures and malformed control phases fail the run. Error paths revoke sessions, shut down control sockets, kill/reap remaining children and finalize the backend.

`--audit` installs the real JSON stderr subscriber in the host. Audit output is captured to regular files by the runner; untrusted child stderr is discarded. This records the actual deployed subscriber cost rather than assuming logging is free. These finite benchmark logs do not establish 24-hour log rotation or storage bounds.

## Reproduction

```sh
scripts/stage3_ab.py --cuda --processes --audit --pairs 6 --samples 100 --warmup 20 --output target/process-ab-new
scripts/measure-stage3.py --cuda --processes --samples 100 --warmup 20 --output target/process-audit-off-new
```

The A/B runner builds release split/coalesced variants first, copies them to distinct read-only executable paths, and records SHA-256 digests and features. Every invocation checks its digest. No builds occur during the interleaved trials, and children execute the same copied image as their host. This prevents Cargo's shared artifact path from changing while a supervisor launches children.

Six pairs alternate split-first/coalesced-first order. Each variant invocation runs the original five repeats for one-client and mixed two-client plans, comparing direct execution against the service for identical aggregate fixed-compute jobs. GPU clock, temperature and power-state snapshots are taken before and after each invocation when available. They are context observations, not continuous telemetry or clock controls. The runner never changes GPU settings.

## Evidence and results

[Full A/B metadata and results](benchmarks/stage3-process-ab/summary.json) includes all 12 successful trial invocations. Compressed raw JSON lines and audit logs are preserved beside it. Each invocation has 20 complete reports; the procedure collected 240 reports, with correct output and successful allocation cleanup. Binaries remain under the target evidence directory rather than being checked into source; their digests/features are in the metadata. Source was the working tree based on ca9eccd, not a release tag.

Coalesced-versus-split socket throughput change, paired across six trial pairs:

| Workload | Median paired change | Observed pair range |
| --- | ---: | ---: |
| One tenant, 65,536 words | -1.1% | -46.5% to +16.5% |
| Two tenants, 32 / 65,536 words | -0.07% | -35.7% to +2.4% |

There is no consistent deployed-process win supporting enabling coalesced framing by default. Retain it as an opt-in experiment. The earlier thread-only write-phase improvement does not establish a deployed throughput improvement.

Audited split trials had median socket rates of about 917 jobs/s for one client and 1,217 jobs/s for mixed clients. Median per-trial throughput losses against direct execution were about 97.1% and 96.3%, respectively. These are short fixed-workload results with the JSON subscriber writing to regular files, not general GPU-inference performance claims.

The separate [audit-off diagnostic set](benchmarks/stage3-process-ab/audit-off/summary.json), using the **exact same split binary digest**, observed about 15,137 / 14,103 socket jobs/s and 34.4% / 26.4% throughput losses. Audit enablement is the deliberate configuration difference. The runs were not a fully counterbalanced audit-on/off experiment, so clock/scheduling variation remains a confounder; nevertheless, the large change makes audit cost a priority to investigate. Even audit-off results do not pass the 15% gate.

## Verification

47 Rust regression tests pass, including process benchmark completion and invalid-mode rejection; six Python analyzer tests pass. Formatting, all-feature Clippy with warnings denied, sandboxed service demo and cached dependency policy checks pass. Process report parsing explicitly selects its transport and rejects cross-transport or incomplete comparison sets. No profiling-enabled process benchmark is silently accepted: process mode requires unprofiled-only operation when balanced pairing is requested.

## Audit follow-up

The candidate audit-record change described below has now been implemented, tested and enabled by default. See [STAGE3_AUDIT_FIX.md](STAGE3_AUDIT_FIX.md). It improves audited throughput but does not meet the release performance target.

## Remaining work and release decision

Stage 3 remains open. Do not disable audit collection or relax the 15% target to label these results successful. The next targeted optimization should measure bounded audit-record serialization/buffering while preserving every required allow/deny decision, error outcome and flush/durability contract. Evaluate that independently with interleaved audit configurations and the same process workloads. The current subscriber streams JSON fields directly to stderr; reducing per-record output calls is a candidate, not an implemented or validated fix.

A sustained long-lived service/context mode, short reliability qualification, actual 24-hour contention run, bounded/rotated long-run logs, failure/recovery evidence under load and fresh-host release packaging remain required. None of this procedure's fresh-process trials counts as a 24-hour sustained run. The GPU was used only for bounded short trials; no background soak job was started.
