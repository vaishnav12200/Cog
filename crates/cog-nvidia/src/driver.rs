use cog_backend::{
    BackendError, BackendInfo, ComputeBackend, ComputeCompletion, GpuBackend, VectorAdd,
};
use cog_core::{AllocationId, TenantId};
use std::{
    cell::Cell,
    collections::HashMap,
    ffi::{c_char, c_int, c_uint, c_void, CString},
    ptr,
    time::Instant,
};

type Handle = *mut c_void;
#[link(name = "cuda")]
extern "C" {
    fn cuEventCreate(event: *mut Handle, flags: c_uint) -> c_int;
    fn cuEventRecord(event: Handle, stream: Handle) -> c_int;
    fn cuEventElapsedTime(ms: *mut f32, start: Handle, end: Handle) -> c_int;
    fn cuEventDestroy_v2(event: Handle) -> c_int;
    fn cuInit(flags: c_uint) -> c_int;
    fn cuDeviceGet(device: *mut c_int, ordinal: c_int) -> c_int;
    fn cuDeviceGetName(name: *mut c_char, len: c_int, device: c_int) -> c_int;
    fn cuCtxCreate_v2(context: *mut Handle, flags: c_uint, device: c_int) -> c_int;
    fn cuCtxSetCurrent(context: Handle) -> c_int;
    fn cuCtxDestroy_v2(context: Handle) -> c_int;
    fn cuCtxSynchronize() -> c_int;
    fn cuMemAlloc_v2(pointer: *mut u64, bytes: usize) -> c_int;
    fn cuMemFree_v2(pointer: u64) -> c_int;
    fn cuMemsetD8_v2(pointer: u64, value: u8, count: usize) -> c_int;
    fn cuMemcpyHtoD_v2(dst: u64, src: *const c_void, bytes: usize) -> c_int;
    fn cuMemcpyDtoH_v2(dst: *mut c_void, src: u64, bytes: usize) -> c_int;
    fn cuModuleLoadData(module: *mut Handle, image: *const c_void) -> c_int;
    fn cuModuleGetFunction(function: *mut Handle, module: Handle, name: *const c_char) -> c_int;
    fn cuLaunchKernel(
        function: Handle,
        gx: c_uint,
        gy: c_uint,
        gz: c_uint,
        bx: c_uint,
        by: c_uint,
        bz: c_uint,
        shared: c_uint,
        stream: Handle,
        params: *mut *mut c_void,
        extra: *mut *mut c_void,
    ) -> c_int;
}

struct Event(Handle);
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: this event is exclusively owned and its context outlives it.
        if !self.0.is_null() {
            unsafe {
                let _ = cuEventDestroy_v2(self.0);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Allocation {
    owner: TenantId,
    pointer: u64,
    bytes: usize,
}

/// Experimental single-context backend. A failed driver operation latches it
/// unhealthy: no further operation or implicit replay is permitted.
pub struct NvidiaBackend {
    context: Handle,
    module: Handle,
    kernel: Handle,
    allocations: HashMap<AllocationId, Allocation>,
    next: u64,
    capacity: u64,
    used: u64,
    name: String,
    healthy: Cell<bool>,
    teardown_failed: bool,
}

// SAFETY: the context is made current on the calling thread before every use.
// Only exclusive mutable access submits work; Cell makes the backend !Sync.
// Moving ownership between threads is allowed by the CUDA context API.
unsafe impl Send for NvidiaBackend {}

impl NvidiaBackend {
    /// Open one CUDA device with an explicit managed-allocation byte ceiling.
    /// The ceiling excludes CUDA context, module, driver, and host allocations.
    pub fn new(ordinal: i32, capacity: u64) -> Result<Self, BackendError> {
        let mut device = 0;
        let mut context = ptr::null_mut();
        // SAFETY: all output arguments point to valid local storage.
        unsafe {
            initial(cuInit(0))?;
            initial(cuDeviceGet(&mut device, ordinal))?;
            initial(cuCtxCreate_v2(&mut context, 4, device))?;
        }
        let mut backend = Self {
            context,
            module: ptr::null_mut(),
            kernel: ptr::null_mut(),
            allocations: HashMap::new(),
            next: 1,
            capacity,
            used: 0,
            name: "NVIDIA CUDA".into(),
            healthy: Cell::new(true),
            teardown_failed: false,
        };
        let mut name = [0i8; 256];
        let image = CString::new(include_str!("vector_add.ptx")).expect("static PTX has no NUL");
        let entry = CString::new("cog_add").expect("static entry has no NUL");
        // SAFETY: buffers are sized as passed; PTX and entry are NUL terminated
        // and stay alive for the duration of module loading/function lookup.
        unsafe {
            backend.check(cuDeviceGetName(
                name.as_mut_ptr(),
                name.len() as i32,
                device,
            ))?;
            let status = cuModuleLoadData(&mut backend.module, image.as_ptr().cast());
            backend.check(status)?;
            let status = cuModuleGetFunction(&mut backend.kernel, backend.module, entry.as_ptr());
            backend.check(status)?;
        }
        let bytes: Vec<_> = name
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        backend.name = format!("CUDA: {}", String::from_utf8_lossy(&bytes));
        Ok(backend)
    }

    /// Whether all driver operations have succeeded so far. This is a software
    /// latch, not proof of device health or isolation.
    pub fn is_healthy(&self) -> bool {
        self.healthy.get()
    }

    fn check(&self, status: c_int) -> Result<(), BackendError> {
        if status == 0 {
            Ok(())
        } else {
            self.healthy.set(false);
            Err(BackendError::Failure(format!(
                "CUDA status {status}; backend quarantined"
            )))
        }
    }
    fn current(&self) -> Result<(), BackendError> {
        if !self.healthy.get() {
            return Err(BackendError::Failure(
                "CUDA backend unhealthy; restart requires context teardown".into(),
            ));
        }
        // SAFETY: the context is owned by self and remains alive until Drop.
        self.check(unsafe { cuCtxSetCurrent(self.context) })
    }
    fn allocation(&self, tenant: TenantId, id: AllocationId) -> Result<Allocation, BackendError> {
        self.allocations
            .get(&id)
            .filter(|a| a.owner == tenant)
            .copied()
            .ok_or(BackendError::AllocationAccessDenied)
    }
    fn range(
        &self,
        tenant: TenantId,
        id: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<u64, BackendError> {
        let allocation = self.allocation(tenant, id)?;
        let end = offset.checked_add(len).ok_or(BackendError::OutOfBounds)?;
        if end > allocation.bytes as u64 {
            return Err(BackendError::OutOfBounds);
        }
        allocation
            .pointer
            .checked_add(offset)
            .ok_or(BackendError::OutOfBounds)
    }
    fn sync(&self) -> Result<(), BackendError> {
        // SAFETY: callers have made our owned context current before submission.
        self.check(unsafe { cuCtxSynchronize() })
    }
}

fn initial(status: i32) -> Result<(), BackendError> {
    if status == 0 {
        Ok(())
    } else {
        Err(BackendError::Failure(format!(
            "CUDA initialization status {status}"
        )))
    }
}

impl GpuBackend for NvidiaBackend {
    fn close(&mut self) -> Result<(), BackendError> {
        self.healthy.set(false);
        if self.context.is_null() {
            return if self.teardown_failed {
                Err(BackendError::Failure(
                    "context teardown unresolved; operator recovery required".into(),
                ))
            } else {
                Ok(())
            };
        }
        // SAFETY: exclusively owned context, no outstanding host calls. No retry
        // of an ambiguous destroy is made: failure requires process/operator recovery.
        let status = unsafe { cuCtxDestroy_v2(self.context) };
        self.context = ptr::null_mut();
        self.teardown_failed = status != 0;
        self.check(status)?;
        self.allocations.clear();
        self.used = 0;
        Ok(())
    }
    fn healthy(&self) -> bool {
        self.is_healthy()
    }
    fn max_compute_elements(&self) -> u32 {
        cog_backend::MAX_VECTOR_ELEMENTS
    }
    fn compute(
        &mut self,
        tenant: TenantId,
        job: VectorAdd,
    ) -> Result<ComputeCompletion, BackendError> {
        ComputeBackend::vector_add(self, tenant, job)
    }
    fn alloc(&mut self, tenant: TenantId, bytes: u64) -> Result<AllocationId, BackendError> {
        self.current()?;
        if bytes == 0 {
            return Err(BackendError::CapacityExceeded);
        }
        let used = self
            .used
            .checked_add(bytes)
            .filter(|n| *n <= self.capacity)
            .ok_or(BackendError::CapacityExceeded)?;
        let size = usize::try_from(bytes).map_err(|_| BackendError::CapacityExceeded)?;
        let next = self
            .next
            .checked_add(1)
            .ok_or(BackendError::IdentifierExhausted)?;
        let mut pointer = 0;
        // SAFETY: CUDA writes one device address to valid local storage.
        self.check(unsafe { cuMemAlloc_v2(&mut pointer, size) })?;
        let id = AllocationId(self.next);
        self.next = next;
        self.used = used;
        self.allocations.insert(
            id,
            Allocation {
                owner: tenant,
                pointer,
                bytes: size,
            },
        );
        Ok(id)
    }
    fn scrub(&mut self, tenant: TenantId, id: AllocationId) -> Result<(), BackendError> {
        let allocation = self.allocation(tenant, id)?;
        self.current()?;
        // SAFETY: pointer is live and size is the original allocation length.
        self.check(unsafe { cuMemsetD8_v2(allocation.pointer, 0, allocation.bytes) })?;
        self.sync()
    }
    fn free(&mut self, tenant: TenantId, id: AllocationId) -> Result<(), BackendError> {
        let allocation = self.allocation(tenant, id)?;
        self.current()?;
        // SAFETY: pointer belongs to our context and is removed only on success.
        self.check(unsafe { cuMemFree_v2(allocation.pointer) })?;
        self.allocations.remove(&id);
        self.used -= allocation.bytes as u64;
        Ok(())
    }
    fn read(
        &self,
        tenant: TenantId,
        id: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, BackendError> {
        let pointer = self.range(tenant, id, offset, len)?;
        self.current()?;
        let mut bytes = vec![0; usize::try_from(len).map_err(|_| BackendError::OutOfBounds)?];
        // SAFETY: host buffer is writable for len bytes, device range was checked.
        self.check(unsafe { cuMemcpyDtoH_v2(bytes.as_mut_ptr().cast(), pointer, bytes.len()) })?;
        self.sync()?;
        Ok(bytes)
    }
    fn write(
        &mut self,
        tenant: TenantId,
        id: AllocationId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), BackendError> {
        let pointer = self.range(tenant, id, offset, data.len() as u64)?;
        self.current()?;
        // SAFETY: slice is readable and live until synchronization; range checked.
        self.check(unsafe { cuMemcpyHtoD_v2(pointer, data.as_ptr().cast(), data.len()) })?;
        self.sync()
    }
    fn launch(&mut self, _: TenantId, _: u64) -> Result<(), BackendError> {
        Err(BackendError::Failure(
            "simulated nanosecond launches are unsupported on CUDA".into(),
        ))
    }
    fn query(&self) -> BackendInfo {
        BackendInfo {
            name: self.name.clone(),
            total_memory_bytes: self.capacity,
            allocated_memory_bytes: self.used,
            simulated_kernel_ns: 0,
        }
    }
}

impl ComputeBackend for NvidiaBackend {
    fn vector_add(
        &mut self,
        tenant: TenantId,
        job: VectorAdd,
    ) -> Result<ComputeCompletion, BackendError> {
        let bytes = job.bytes()?;
        let mut left = self.range(tenant, job.left, 0, bytes)?;
        let mut right = self.range(tenant, job.right, 0, bytes)?;
        let mut output = self.range(tenant, job.output, 0, bytes)?;
        let mut count = job.elements;
        self.current()?;
        let start = Instant::now();
        let mut begin = Event(ptr::null_mut());
        let mut end = Event(ptr::null_mut());
        // SAFETY: writable output handles; both events live through sync and are
        // destroyed before the owning context. Default stream is our context's.
        unsafe {
            self.check(cuEventCreate(&mut begin.0, 0))?;
            self.check(cuEventCreate(&mut end.0, 0))?;
            self.check(cuEventRecord(begin.0, ptr::null_mut()))?;
        }
        let mut params = [
            (&mut left as *mut u64).cast::<c_void>(),
            (&mut right as *mut u64).cast(),
            (&mut output as *mut u64).cast(),
            (&mut count as *mut u32).cast(),
        ];
        // SAFETY: kernel signature matches PTX (three u64 device addresses, u32
        // count). All ranges/owners/dimensions were validated before launch.
        // Parameter storage stays live until the driver copies it on submission.
        self.check(unsafe {
            cuLaunchKernel(
                self.kernel,
                count.div_ceil(256),
                1,
                1,
                256,
                1,
                1,
                0,
                ptr::null_mut(),
                params.as_mut_ptr(),
                ptr::null_mut(),
            )
        })?;
        // SAFETY: end event is valid and recorded after the bounded kernel.
        self.check(unsafe { cuEventRecord(end.0, ptr::null_mut()) })?;
        self.sync()?;
        let mut milliseconds = 0f32;
        // SAFETY: both events are complete; output is valid writable f32 storage.
        self.check(unsafe { cuEventElapsedTime(&mut milliseconds, begin.0, end.0) })?;
        Ok(ComputeCompletion {
            elements: count,
            host_elapsed_ns: start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64,
            device_elapsed_ns: Some((f64::from(milliseconds) * 1_000_000.0).max(0.0).round() as u64),
        })
    }
}

impl Drop for NvidiaBackend {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    #[ignore = "explicit GPU test: requires CUDA device access"]
    fn injected_status_latches_and_explicit_teardown_allows_fresh_context() {
        let mut backend = NvidiaBackend::new(0, 1024).unwrap();
        let id = backend.alloc(TenantId(1), 8).unwrap();
        backend.scrub(TenantId(1), id).unwrap();
        // Inject at the CUDA-result boundary, without destabilizing the host GPU.
        assert!(backend.check(999).is_err());
        assert!(!backend.is_healthy());
        assert!(backend.alloc(TenantId(2), 8).is_err());
        assert!(backend.scrub(TenantId(1), id).is_err());
        assert!(backend.free(TenantId(1), id).is_err());
        assert_eq!(backend.query().allocated_memory_bytes, 8);
        backend.close().unwrap();
        assert_eq!(backend.query().allocated_memory_bytes, 0);
        assert!(backend.alloc(TenantId(1), 8).is_err());
        let mut fresh = NvidiaBackend::new(0, 1024).unwrap();
        assert_eq!(fresh.query().allocated_memory_bytes, 0);
        let fresh_id = fresh.alloc(TenantId(2), 8).unwrap();
        fresh.scrub(TenantId(2), fresh_id).unwrap();
        assert_eq!(fresh.read(TenantId(2), fresh_id, 0, 8).unwrap(), vec![0; 8]);
        fresh.free(TenantId(2), fresh_id).unwrap();
        fresh.close().unwrap();
    }
}
