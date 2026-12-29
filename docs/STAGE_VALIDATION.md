# Stage 0 and Stage 1 acceptance report

Validated 29 December 2026 in the current working tree. Stage 0 and Stage 1 are complete within the simulation and Linux mock service alpha scope. No hardware security or performance claim follows from this result.

## Reproduction

Run `scripts/validate-stages.sh`. Required: a Rust toolchain with rustfmt/Clippy, bubblewrap at `/usr/bin/bwrap`, permission to use Linux user namespaces and Unix sockets, Cargo dependencies available offline, and cargo-deny with its advisory database. CI installs bubblewrap and runs the workspace tests and dependency policy checks. Failure to create a sandbox fails tests; tests do not silently skip isolation checks.

This run used bubblewrap 0.13.1, Linux 7.3.9-300.fc45.x86_64 on x86_64, and rustc 1.95.0. Tool-sandbox restrictions initially prevented local socket IO, so validation ran with local socket and namespace permissions outside that tool sandbox. The workloads themselves ran inside the application bubblewrap profile.

Results: 39 tests passed (28 Stage 0/core tests and 11 service boundary tests), no failures or ignored tests; format and Clippy with warnings denied passed; the configured two-tenant sandbox demo passed and released both allocations. Cargo-deny passed advisories, bans, licenses, and sources checks using cached advisory data, with a duplicate-version warning for `syn`. This offline check does not cover advisories newer than the cache. No new third-party package versions were added to the lockfile; service dependencies reuse existing workspace resolutions.

## Stage 0 gates

| Requirement | Evidence |
| --- | --- |
| Exact dispatch budget | Scheduler tests cover zero, small, and mid-round budgets |
| Allocation accounting on scrub failure | Failure fixture verifies withheld handle, retained charge, and denied access/launch |
| Quarantine and retry | Scrub/free failures retain allocation ownership; cleanup retries successfully |
| Tenant teardown | Permanent close rejects new requests; cleanup attempts remaining allocations after individual failures |
| Job admission | Incremental job-count limit rejects endless input; per-tenant work and overflow checks precede dispatch |
| Regression coverage | Foreign reads/writes/frees, stale handles, ranges, arithmetic, request-count exhaustion, duplicate jobs, and backend failures pass |
| Scrub ordering | Instrumented backend verifies scrub attempts precede free and failed scrubs never issue free |

Scheduling remains synchronous; no queued jobs survive a call. Unfinished IDs are diagnostic and cannot resume execution. There is therefore no retained queue for teardown to cancel.

## Stage 1 gates

| Requirement | Evidence |
| --- | --- |
| Trusted identity | Dedicated host-created sockets; hostile child identity fields fail parsing; no tenant/policy/quota wire selector |
| Unknown/revoked/expired sessions | Registry tests and instrumented backend prove no dispatch for those sessions |
| Host policy and quota | Sandboxed children verify denied writes and oversized allocations; floods reach host request quota |
| Bounded transport | 64 KiB frames, 4 KiB reads, one decoded request per session, finite registrations, sequence checks, absolute frame/session deadlines |
| Host configuration | Bounded file parsing and unique tenant validation; executable loads sample host policy |
| Sandbox/device boundary | Every sandboxed child probes absent GPU paths, private PID view, and socket descriptors; test host-only file cannot be opened |
| Separate clients | Two sandboxed child processes complete query/allocation checks and reject foreign handles |
| Malformed clients | Sandboxed tampering, partial-frame, and flood scenarios pass; replay cannot allocate twice; partial input times out with peer still connected |
| Teardown/recovery | Disconnect releases allocations; shutdown atomically revokes sessions; injected cleanup failures survive for retry and prevent reopening |
| Audit collection | Installed tracing subscriber emits JSON; process tests parse records and check session, tenant, sequence, decision, duration, and error-category fields |
| Repeatability | Script, sample configuration, protocol/profile documentation, and CI dependency setup are checked in with the implementation |

## Limits of completion

This validates one bubblewrap runtime profile on one host configuration. The host had no tested physical GPU backend: denial checks establish that GPU device paths are absent from the sandbox's constructed device filesystem, not isolation properties of a GPU. The private process/filesystem and descriptor checks cover the documented probes, not all possible kernel attacks.

The service executable is a bounded mock supervisor with fixed client scenarios and a reusable client/service library. It is not a general GPU workload runtime or fleet daemon. Backend calls must return promptly; a stuck hardware backend could block the dispatcher and administration. Real-device timeout, reset, and recovery belong to Stage 2.

Host config, runtime binaries, kernel, bubblewrap, and supervisor are trusted. `/usr` must not contain tenant secrets. No security claim is made for a compromised host, malicious kernel, side channels, or arbitrary physical GPU access. Stronger platform claims require identified hardware tests and independent review.

Graceful OS-signal handling is not included. Normal/error exits invoke service shutdown; abrupt host exit discards mock state, and bubblewrap's parent-death behavior terminates clients. No session or request is replayed after restart. Production persistence, log rotation, resource cgroups, broader runtime integration, and hardware restart safety require later milestones.
