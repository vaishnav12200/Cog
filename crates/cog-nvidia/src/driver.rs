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
        self.sync()?;
        Ok(ComputeCompletion {
            elements: count,
            host_elapsed_ns: start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64,
        })
    }
}

impl Drop for NvidiaBackend {
    fn drop(&mut self) {
        // SAFETY: self uniquely owns this context. Destruction releases its
        // resources; it is NOT evidence of clearing inaccessible GPU state.
        // No automatic retry or new admission is attempted after failure.
        unsafe {
            let _ = cuCtxSetCurrent(self.context);
            let _ = cuCtxDestroy_v2(self.context);
        }
    }
}
