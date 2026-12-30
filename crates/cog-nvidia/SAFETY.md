# CUDA FFI safety and operating contract

This experimental backend is opt-in (`cuda` feature). Unsafe Rust is confined to `driver.rs`; core policy, memory management, scheduling, and service crates retain their unsafe-code prohibition. The driver ABI is the Linux x86_64 CUDA Driver API. Do not enable this backend on other ABIs without reviewing declarations and types.

The host NVIDIA driver and GPU are trusted. FFI declarations use C calling convention, 32-bit result/device/flag types, 64-bit CUdeviceptr, size_t lengths, and opaque pointer handles. Every FFI call has a local safety justification. No device address, kernel pointer, module, source code, or arbitrary argument list is accepted from a tenant.

## Ownership and lifetime

The backend owns a dedicated CUDA context and a single host-authored PTX module. Opaque COG allocation IDs map to `(owner, device pointer, byte length)` records; pointers never leave the backend. Successful handles increase monotonically and are never recycled. Allocation checks byte capacity and identifier exhaustion before calling the driver. Zero-byte CUDA allocations are rejected.

All memory access validates ownership, checked ranges, and representable host lengths before FFI. Buffer slices and parameter locals remain live through submission and synchronization. The fixed kernel has three 64-bit device pointers and a 32-bit element count, matching the PTX signature. Element count is 1–65,536, corresponding to at most 256 blocks of 256 threads. Output cannot alias either input. Inputs may alias each other. The PTX guard prevents extra block threads from accessing out-of-range elements.

Host buffers and driver-returned pointer storage are correctly sized for every call. Module and function handles remain owned by the context until destruction. Every backend operation sets the owned context current to its calling thread. The manual Send implementation permits ownership transfer, not concurrent access; raw handles and Cell keep the type non-Sync. A caller must serialize access. This backend changes the caller's current CUDA context and is intended for a dedicated runtime, not embedding alongside unrelated context-dependent libraries.

## Completion and failures

Scrub, read, write, and vector compute return success only after `cuCtxSynchronize` succeeds. ComputeCompletion is a completed operation, never a submission receipt. Host duration measures submission plus synchronization. Separately owned CUDA events measure the work interval after synchronization; they are destroyed before their context. Neither timing establishes preemption granularity. Simulated `launch(duration_ns)` is explicitly unsupported.

Any failed CUDA operation conservatively latches the backend unhealthy. Further memory access, allocation, compute, scrub, and free are denied. Existing records and byte charges remain; the memory manager's failed scrubs/releases stay quarantined. Validation failures (foreign IDs, bounds, aliases, capacity) do not call the driver and do not poison a healthy device. Driver OOM and device faults are currently both conservative unhealthy outcomes; more specific recovery is future work.

Explicit close reports context destruction results and permanently disables the backend. A failed close is latched, not silently retried or reported successful later. Drop attempts close as best-effort fallback cleanup. CUDA context destruction releases context-owned resources according to the driver contract, but its result is not exposed by Rust Drop. Destruction is not a secure-erasure guarantee. A context teardown failure or ambiguous driver outcome requires operator inspection/device-specific recovery before another service is admitted. There is no automatic reset, replay, or recovery loop. Process restart is not validated as recovery from a device fault. The explicit GPU recovery test injects a CUDA error status at the status handler; it does not induce physical device loss or a hung kernel.

The memory manager performs scrub-before-exposure and scrub-before-free. Direct GpuBackend::free is a low-level release method, not a sanitizing interface; trusted callers should use MemoryManager. Managed bytes exclude CUDA context/module/driver allocations, pinned host buffers, and allocator overhead. Neither the configured byte ceiling nor one context provides a hardware security partition between tenants.

## Sources reviewed

- [NVIDIA Driver API context management](https://docs.nvidia.com/cuda/cuda-driver-api/cuda_driver_api/group__CUDA__CTX.html): context and synchronization contracts.
- [NVIDIA Driver API execution control](https://docs.nvidia.com/cuda/cuda-driver-api/cuda_driver_api/group__CUDA__EXEC.html): launch parameter storage and dimensions.
- [NVIDIA Driver API programming guide](https://docs.nvidia.com/cuda/cuda-programming-guide/03-advanced/driver-api.html): context ownership and current-context requirements.

This is implementation documentation, not independent safety certification. External review is required before using it as a security boundary.
