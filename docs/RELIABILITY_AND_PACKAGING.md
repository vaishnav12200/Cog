# Sustained reliability and candidate packaging

Implementation started 1 January 2027. The new tools address open Stage 3 reliability and packaging work. They do not waive the failed performance gate or establish 24-hour success from short tests.

## One-context sustained harness

`cog-soak` creates one backend and one service for the entire requested interval. Two bubblewrap clients keep their sessions, using 32-word and 65,536-word fixed workloads. Neither the service nor CUDA context is restarted between iterations. Device paths and unintended inherited sockets are probed inside each sandbox before workload execution.

Each client is rate limited to at most the configured rounds per second (default 20). It verifies output at both ends of the buffer every round. Every 64 completed rounds it reads the whole output, frees its buffers, tests stale-handle rejection, allocates fresh buffers, checks zeroed output endpoints and populates inputs again. It disconnects with live buffers at normal completion to exercise host cleanup.

The parent observes progress and snapshots once per second, with fixed-size per-client statistics, a bounded 16-message control channel, and no accumulating latency sample arrays. It checks:

- Both clients make progress; ten seconds without a heartbeat fails the run.
- At most six managed allocation records and 786,816 managed bytes are live.
- The backend stays healthy and the audit sink reports no IO errors.
- Host RSS stays within an explicit growth budget after clients finish setup (default 64 MiB). Missing RSS observations fail qualification. This is a test budget, not a claim to account for all GPU resources.
- Both clients complete the requested active interval, exit successfully, and leave zero managed bytes/allocations after teardown.

The harness supports 1–86,400 seconds and 1–1,000 rounds/second per tenant. It deliberately sets finite duration/rate-derived request quotas and session lifetime for this qualification rather than loosening ordinary `Config` limits. The normal service retains its five-minute configuration ceiling. Hardware work remains synchronous; a wedged driver call can still prevent administration from obtaining the dispatcher lock. This harness does not make unsupported GPU recovery safe.

## Bounded records and failure evidence

Audit and heartbeat streams rotate **between complete JSON records**. Each stream retains a configured number of files (default three), each at most the configured size (default 1 MiB). Oversized records and sink errors are failures. Retention ages out old files; it does not preserve a full 24-hour event archive. Monotonic record/rotation counters and audit IO-failure counters remain visible in heartbeats and the final summary.

Rotation is synchronous, with no unbounded event queue or delayed batching. Local writes are not fsync-certified durable records. Output paths must be fresh; startup never overwrites an earlier run. Audit failure observability is tested with an unavailable rotation destination. The harness fails rather than counting a run with sink errors as successful.

`--fault disconnect` closes one client after three completed rounds. `--fault revoke` revokes its host session after one second. Both must produce a failed run while still releasing resources; they are short recovery checks, not successful reliability intervals. Existing native CUDA injected-status tests remain separate; physical GPU loss and reset recovery are not established.

## Reproduction

```sh
scripts/qualify-reliability.py --seconds 3 --rate 30 --output target/mock-qualification-new
scripts/qualify-reliability.py --cuda --seconds 60 --rate 20 --output target/gpu-qualification-new
```

The wrapper builds a locked release executable, copies it to a separate read-only path, records its SHA-256 digest, commit/dirty state, toolchain, kernel, GPU/driver and run options, then runs that pinned image. Rebuilding other workspace binaries does not replace it. All stdout, stderr, rotating streams and final metadata are under the new output directory. Default execution is foreground; no detached job is silently started.

After short qualification and agreement on an uninterrupted host/GPU window, the full interval is:

```sh
scripts/qualify-reliability.py --cuda --seconds 86400 --rate 20 --output target/gpu-24h-new
```

The wrapper's `hardware_24h_gate` can be true only for successful CUDA execution of the full 86,400-second interval with no injected fault. That flag is interval evidence, not a complete beta-release decision. A mock run, short run, queued job, interrupted run or repeated fresh-context benchmark cannot satisfy it. Suspend, driver faults and host restarts must be reviewed alongside the evidence; no automatic replay/recovery is performed.

## Candidate packaging

```sh
scripts/package-candidate.py --output target/candidate-new
# Optional CUDA-linked package:
scripts/package-candidate.py --cuda --output target/candidate-cuda-new
```

The script builds all three service/measurement/reliability executables with locked offline dependencies. It bundles sample configuration, documentation, the project license, a dependency-license inventory and available license/notice files, executable/toolchain/runtime metadata, file checksums and an archive checksum. System drivers and libraries are not redistributed; `ldd` records required host libraries and missing libraries fail packaging. Only known sample configuration files are copied, and dependency license paths are constrained to their crate directory.

Packages are always labelled `candidate_not_beta`. The manifest leaves performance and fresh-host gates open and does not assert a 24-hour pass. The dependency inventory is a workspace-resolution superset and needs review before distribution. Reproducible commands are provided; bit-for-bit build reproducibility is not established.

After unpacking, run `./check-package.sh` to verify checksums, run the sandboxed mock demo, and perform a short reliability check in temporary storage. `--hardware` additionally requests a short CUDA run and fails if unsupported. Even mock runs of a CUDA-linked package require the host CUDA driver library. Validated runtime assumptions include x86_64 Linux, `/usr/bin/bwrap`, permitted user namespaces, Unix sockets, and the documented `/usr` plus library-symlink layout.

Unpacking and testing on the build host checks packaging paths; it is **not fresh-host validation**. A second clean host/image still needs to pass the bundled check and hardware qualification on the supported platform.

## Release status

Short reliability checks and local package smoke results are recorded separately from the original performance measurements. The 15% performance gate remains open. A 24-hour GPU run, review of its resource trends/recovery evidence, and clean-host installation still remain before private beta.
