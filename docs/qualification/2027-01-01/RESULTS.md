# Reliability and packaging qualification — 1 January 2027

These results qualify short runs and candidate packaging, not the complete Stage 3 release gate. The 15% performance target is still missed. No 24-hour run is claimed.

## Sustained GPU check

[GPU 60-second metadata and summary](gpu-60s.json) records a pinned CUDA executable on the documented RTX 3050 / NVIDIA 620.85.02 host, with one service/context and two sandboxed clients.

- Requested and completed active interval: 60 seconds.
- Completed rounds: 1,199 for the 32-word client and 1,188 for the 65,536-word client.
- Each client completed 18 buffer churn cycles with full output readback, free/reallocate, stale-handle rejection and fresh-buffer endpoint clearing checks.
- Maximum observed managed allocation count: six; observed managed bytes: 786,816.
- Observed host RSS after setup: 185,144 KiB; sampled peak: 185,272 KiB. This short observation is not a long-term leak guarantee.
- Audit records: 24,661; audit rotations: 246; observed sink errors: zero.
- Heartbeat records: 59. The retained heartbeat files are included here; audit retention intentionally keeps only the bounded recent window.
- Final managed allocations and bytes after tenant cleanup: zero. Successful run status also required explicit backend finalization. The accounting snapshot precedes final context teardown.
- `hardware_24h_gate` and `full_24_hour_interval`: false, correctly reflecting a short qualification.

Earlier [three-second mock](mock-3s.json) and [ten-second GPU](gpu-10s.json) checks also passed. They are preliminary checks; the 60-second record contains the final RSS/rotation-counter qualification.

## Controlled failure checks

[Injected client disconnect](gpu-disconnect.json) and [host revocation](gpu-revoke.json) both produced failed GPU runs, as required. Both released all managed allocations and returned managed bytes to zero. These are controlled application/session failures, not induced GPU loss or driver-reset validation. No failed or interrupted run is converted into a passed reliability interval.

## Package checks

The mock candidate was unpacked into temporary storage outside the repository, verified and exercised on the build host: [mock package smoke](package-mock-smoke.json).

The CUDA candidate passed the same checksum/demo check and a three-second GPU reliability smoke after unpacking. Appending bytes to a copied executable then caused the checksum check to fail before execution: [CUDA package smoke and corruption rejection](package-cuda-smoke.json).

These checks establish local unpacking/path behavior. They do not establish fresh-host installation, cross-distribution ABI compatibility, dependency-license completeness for a public release, or beta readiness. The archives and complete checksum/license inventories remain under `target/package-mock-candidate` and `target/package-cuda-final`; binaries are not checked into source.

## Regression verification

54 Rust tests and 10 Python tests pass, including bounded record rotation, observable audit-sink failure, short sustained runs, disconnect/revocation cleanup, tool argument guards, and all existing policy/ownership/protocol/sandbox tests. Formatting and all-feature Clippy with warnings denied pass. Dependency policy passed with cached advisory data and the existing duplicate-version warning; newly published advisories require an updated database before release.

## Remaining gates

1. Meet the documented performance target without reducing auditing or client isolation.
2. Complete and inspect the actual 86,400-second GPU interval and resource trends; it requires an uninterrupted host/GPU window.
3. Validate the candidate on a second clean supported host/image and complete release review/packaging sign-off.

No background GPU job was started by these qualification steps.
