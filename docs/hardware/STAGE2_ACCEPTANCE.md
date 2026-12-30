# Stage 2 acceptance: bounded fixed compute on NVIDIA

Completed 30 December 2026 for the supported RTX 3050 configuration in [the platform inventory](NVIDIA_RTX3050.md). This closes the hardware-alpha stage for a fixed host-owned operation and fail-stop recovery. It is not a production security certification or a promise of GPU preemption.

## Reproduce

Run these sequentially on the GPU host (the shared service executable must not be rebuilt concurrently while its supervisor is launching children):

```sh
scripts/validate-stages.sh
scripts/validate-hardware.sh
```

Hardware validation requires NVIDIA libcuda.so, GPU device access for the host, bubblewrap, and Linux namespace support. The application sandbox still denies direct GPU access to clients. The CUDA feature is explicit; the hardware command never falls back to mock execution. Default workspace tests run without requiring CUDA.

## Evidence

| Gate | Observed result |
| --- | --- |
| Backend/driver inventory | RTX 3050 6GB laptop GPU, NVIDIA 620.85.02, dedicated CUDA context; see platform inventory |
| Fixed workload | Host-authored u32 vector addition; smoke tests validate 1, 257, and 65,536 elements with wrapping arithmetic |
| Two isolated clients | Five service runs, each with two bubblewrap clients; ten GPU completions and correct readback |
| Policy and quotas | Compute allowlist, request-count and memory quotas, and per-tenant word ceiling checked before submission; missing compute quota defaults to zero |
| Ownership and bounds | Manager/backend tests reject foreign, stale, invalid and aliased output handles; references never expose device addresses |
| Completion | Return only after context synchronization; response includes host duration, CUDA-event duration, and observed budget-overrun flag |
| Clear and cleanup | Zero-fill plus synchronization before exposure/release; all six service allocations released per run; smoke managed usage returns to zero |
| Readiness | Query exposes health latch and maximum words; unhealthy backends reject new session registration and new gateway work |
| Failure handling | Injected CUDA result 999 latches unhealthy, rejects allocation/scrub/free, and retains charged allocations until explicit teardown |
| Recovery | Recovery test explicitly destroys context and verifies a fresh empty context can allocate/read zeros/free; no request replay |
| Shutdown | Supervisor revokes sessions, collects cleanup reports, and explicitly finalizes backend; unresolved context destruction remains an error |
| Regression | 41 default workspace tests, format, Clippy with all features and warnings denied, mock sandbox demo, and cached cargo-deny checks pass |

The native recovery test is GPU-dependent and is explicitly run by `validate-hardware.sh` using `--ignored`; it is not part of the portable default suite. The acceptance run executed it successfully with no ignored tests in that invocation. Injection occurs at the CUDA status-handling boundary without actually faulting the host GPU. Actual device loss, driver reset, or hung-kernel recovery is not established by that test.

The ten four-element client operations had host submit-plus-sync observations of 58,219–1,667,715 ns and CUDA-event observations of 5,120–39,936 ns. All ten exceeded the sample configuration's deliberately tight 1,000 ns budget and reported `budget_overrun=true`. These are diagnostics from a small correctness run, not latency percentiles or performance targets. Event measurements have finite resolution; see [NVIDIA event API documentation](https://docs.nvidia.com/cuda/cuda-driver-api/cuda_driver_api/group__CUDA__EVENT.html).

## Supported behavior and limits

Compute is bounded by words, not by forced execution-time preemption. The nanosecond budget is an observation threshold for hardware compute; an overrun does not mean submission failed and must not trigger replay. The existing simulated Launch operation remains unsupported by CUDA. Device-event elapsed time is separate from host synchronization duration. No arbitrary kernels, cancellation, deadlines, or hardware time slicing are exposed.

Recovery is fail-stop: once a CUDA call fails, no further tenant work is accepted by that backend. Cleanup failures remain visible. Explicit finalization attempts context destruction and invalidates all handles in that context; context destruction does not establish secure erasure. Failed destruction remains an error on subsequent close calls and requires operator intervention. There is no automatic device reset or restart/replay loop. After a real GPU/driver fault, an operator must establish platform health before starting another service; this stage does not claim transparent recovery from such faults.

The context is shared behind software ownership checks, not a per-tenant hardware partition. Memory accounting excludes context/module/driver overhead. Clearing tests do not establish cache/firmware erasure or reuse of identical physical pages. Firmware-specific guarantees, hostile-kernel testing, device-fault injection, independent FFI review, and production isolation remain outside these results.

Stage 3 should measure representative workloads and contention, set realistic latency budgets, exercise long reliability runs, and keep the documented unsupported recovery paths fail-closed.
