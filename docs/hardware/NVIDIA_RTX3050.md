# Stage 2 first hardware slice: RTX 3050

Status: Stage 2 complete for the supported fixed-workload/fail-stop scope, 30 December 2026. The initial smoke implementation is now connected to the gateway and sandboxed client protocol. See [the acceptance report](STAGE2_ACCEPTANCE.md) for current results. Earlier observations below describe the first hardware slice.

## Observed platform

| Item | Observation |
| --- | --- |
| GPU | NVIDIA GeForce RTX 3050 6GB Laptop GPU |
| PCI identity | 10de:25ec; 0000:01:00.0 |
| Reported device memory | 6,144 MiB |
| Kernel driver | nvidia, open kernel module 620.85.02 |
| Kernel / architecture | Linux 7.3.9-300.fc45.x86_64 / x86_64 |
| Toolchain | rustc 1.95.0 |
| Runtime interface | System libcuda.so.620.85.02, CUDA Driver API |
| Firmware | Not inventoried; no firmware-specific guarantee |
| Native toolkit | Not required for this smoke test; driver JIT loads host-authored PTX |
| Test access | Local Unix sockets and GPU device access outside the tool sandbox |
| Managed allocation ceiling | 1 MiB; excludes driver/context/module memory |

The tool sandbox hides GPU device nodes. Read-only host inventory confirmed the device with nvidia-smi and lspci. Device access is needed only for the host backend; the Stage 1 client sandbox must continue to hide GPU devices.

## Capability matrix

| Capability | First implementation | Limit |
| --- | --- | --- |
| Allocation identity and ownership | Monotonic COG IDs with owner records | Software mediation in one CUDA context; no per-tenant hardware partition |
| Accounting | Checked sum of explicitly managed buffer bytes | Driver, module, context, host, and allocator overhead excluded |
| Read/write | Checked ownership and ranges; explicit copies | Host-visible transfer only |
| Clear | Zero fill followed by context synchronization | No claim about caches, firmware, retired pages, or inaccessible memory |
| Fixed compute | u32 vector add, wrapping, 1–65,536 elements | Three whole buffers; no offsets or arbitrary code; output must be distinct |
| Completion | Return only after successful synchronization | Blocking host API; no fence/cancellation yet |
| Timing | Host submit-plus-sync measurement | No device-event timing or guaranteed slice duration |
| Preemption | Not implemented or measured | A requested nanosecond launch is unsupported |
| Readiness | Constructor checks context/module/kernel creation | Software readiness only |
| Fault state | Any CUDA failure latches unhealthy and rejects new work | No native driver fault injection or reset validation yet |
| Teardown | Memory-manager scrub/free; final context destruction attempt | Failed native cleanup requires operator recovery; no automatic replay |
| Restart recovery | Not validated | Must establish device/context recovery before re-admission |

## Reproduce

On the identified GPU host with a compatible libcuda.so linker entry:

```sh
cargo run -p cog-nvidia --features cuda --example smoke
```

Default workspace builds do not link the CUDA driver. The CUDA feature is opt-in. Clippy can check its code with `--all-features`; running the example actually requires GPU access. No mock or software-renderer fallback is used.

The first successful run checked element counts 1, 257, and 65,536, including wrapping arithmetic, invalid dimensions and output aliasing, foreign-handle denial, stale handles, scrubbed allocation readback, and zero final managed usage. Host submit-plus-sync observations were 47,219 ns, 33,513 ns, and 146,907 ns respectively. These single-run diagnostics are not performance benchmarks or latency guarantees. The test does not prove that a recycled allocation uses the same physical device memory.

A second successful run additionally exercised direct backend foreign reads/writes/frees, range and capacity rejection, stale handles, and transfer of the owned context to a worker thread and back. Validation rejections left the backend healthy. Both runs returned managed allocations to zero.

Regression validation: `scripts/validate-stages.sh` passed all 40 workspace tests, formatting, all-feature Clippy, the configured sandboxed service demo, and cached dependency policy. Physical GPU execution remains the explicitly invoked smoke example, not an automatically skipped workspace test.

## Current completion

The gateway and protocol v2 now expose quota-controlled VectorAdd, health/capabilities, synchronized completion, CUDA-event timing, and budget-overrun reporting. Five fresh two-client service runs and an explicitly invoked injected-status recovery test passed. See [STAGE2_ACCEPTANCE.md](STAGE2_ACCEPTANCE.md) for evidence and fail-stop limitations.
