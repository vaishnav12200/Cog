#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Backend abstraction and deterministic mock GPU implementation.

use cog_core::{AllocationId, CogError, TenantId};
use std::collections::HashMap;
use thiserror::Error;

/// Errors returned by a GPU backend.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum BackendError {
    /// Allocation is missing or is not owned by the requesting tenant.
    #[error("allocation is missing or not owned by tenant")]
    AllocationAccessDenied,
    /// A memory range is outside its allocation.
    #[error("memory range is out of bounds")]
    OutOfBounds,
    /// Backend capacity or host address space is exhausted.
    #[error("backend capacity exceeded")]
    CapacityExceeded,
    /// Identifier counter overflowed.
    #[error("backend identifier space exhausted")]
    IdentifierExhausted,
    /// Backend-specific operation failed.
    #[error("backend failure: {0}")]
    Failure(String),
}

impl From<BackendError> for CogError {
    fn from(value: BackendError) -> Self {
        Self::Backend(value.to_string())
    }
}

/// Capability and accounting information exposed by a backend.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendInfo {
    /// Human-readable backend name.
    pub name: String,
    /// Total simulated device memory.
    pub total_memory_bytes: u64,
    /// Current device memory usage.
    pub allocated_memory_bytes: u64,
    /// Cumulative simulated kernel duration.
    pub simulated_kernel_ns: u64,
}

/// Minimal GPU interface used by COG's userspace runtime.
///
/// Allocation errors must not leave an acquired resource behind. Successful
/// allocation returns a fresh handle, never an alias of a live allocation.
/// Scrub success means the clear is complete before returning. Scrub errors
/// must retain ownership; free errors must retain a valid, owned allocation
/// that can be scrubbed and freed again. Free success invalidates the handle.
/// Backends unable to resolve an ambiguous device outcome must keep storage
/// quarantined rather than report successful release. These are backend
/// obligations, not guarantees the manager can establish for arbitrary devices.
pub trait GpuBackend {
    /// Explicit final context/resource teardown. No work may be replayed.
    fn close(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    /// Readiness latch; false requires explicit recovery before admission.
    fn healthy(&self) -> bool {
        true
    }
    /// Supported maximum words, zero for unsupported backends.
    fn max_compute_elements(&self) -> u32 {
        0
    }
    /// Complete fixed compute synchronously; unsupported by default.
    fn compute(
        &mut self,
        _tenant: TenantId,
        _job: VectorAdd,
    ) -> Result<ComputeCompletion, BackendError> {
        Err(BackendError::Failure("fixed compute unsupported".into()))
    }
    /// Allocate memory for a tenant and return its opaque handle.
    fn alloc(&mut self, tenant: TenantId, bytes: u64) -> Result<AllocationId, BackendError>;
    /// Scrub all bytes in an allocation before reuse or release.
    fn scrub(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), BackendError>;
    /// Release an allocation back to the backend.
    fn free(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), BackendError>;
    /// Read bytes from an allocation, checking tenant ownership.
    fn read(
        &self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, BackendError>;
    /// Write bytes into an allocation, checking tenant ownership.
    fn write(
        &mut self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), BackendError>;
    /// Run one bounded unit of simulated kernel work.
    fn launch(&mut self, tenant: TenantId, duration_ns: u64) -> Result<(), BackendError>;
    /// Query backend capabilities and counters.
    fn query(&self) -> BackendInfo;
}

struct Allocation {
    owner: TenantId,
    bytes: Vec<u8>,
}

/// Deterministic in-memory backend for tests, benchmarks, and examples.
///
/// It models ownership and memory scrubbing, but is not a GPU emulator and
/// does not establish security properties of real hardware or drivers.
pub struct MockBackend {
    capacity_bytes: u64,
    allocated_bytes: u64,
    next_id: u64,
    allocations: HashMap<AllocationId, Allocation>,
    recycled_regions: Vec<Vec<u8>>,
    simulated_kernel_ns: u64,
}

impl MockBackend {
    /// Construct a mock backend with a fixed memory capacity.
    pub fn new(capacity_bytes: u64) -> Self {
        Self {
            capacity_bytes,
            allocated_bytes: 0,
            next_id: 1,
            allocations: HashMap::new(),
            recycled_regions: Vec::new(),
            simulated_kernel_ns: 0,
        }
    }

    fn allocation(
        &self,
        tenant: TenantId,
        allocation: AllocationId,
    ) -> Result<&Allocation, BackendError> {
        self.allocations
            .get(&allocation)
            .filter(|entry| entry.owner == tenant)
            .ok_or(BackendError::AllocationAccessDenied)
    }

    fn allocation_mut(
        &mut self,
        tenant: TenantId,
        allocation: AllocationId,
    ) -> Result<&mut Allocation, BackendError> {
        self.allocations
            .get_mut(&allocation)
            .filter(|entry| entry.owner == tenant)
            .ok_or(BackendError::AllocationAccessDenied)
    }
}

impl GpuBackend for MockBackend {
    fn max_compute_elements(&self) -> u32 {
        MAX_VECTOR_ELEMENTS
    }
    fn compute(
        &mut self,
        tenant: TenantId,
        job: VectorAdd,
    ) -> Result<ComputeCompletion, BackendError> {
        ComputeBackend::vector_add(self, tenant, job)
    }
    fn alloc(&mut self, tenant: TenantId, bytes: u64) -> Result<AllocationId, BackendError> {
        let new_total = self
            .allocated_bytes
            .checked_add(bytes)
            .ok_or(BackendError::CapacityExceeded)?;
        if new_total > self.capacity_bytes {
            return Err(BackendError::CapacityExceeded);
        }
        let size = usize::try_from(bytes).map_err(|_| BackendError::CapacityExceeded)?;
        let id = AllocationId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(BackendError::IdentifierExhausted)?;
        let mut region = self.recycled_regions.pop().unwrap_or_default();
        if region.len() != size {
            region = Vec::new();
            region
                .try_reserve_exact(size)
                .map_err(|_| BackendError::CapacityExceeded)?;
            region.resize(size, 0);
        }
        self.allocated_bytes = new_total;
        self.allocations.insert(
            id,
            Allocation {
                owner: tenant,
                bytes: region,
            },
        );
        Ok(id)
    }

    fn scrub(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), BackendError> {
        let entry = self.allocation_mut(tenant, allocation)?;
        entry.bytes.fill(0);
        Ok(())
    }

    fn free(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), BackendError> {
        let existing = self
            .allocations
            .get(&allocation)
            .ok_or(BackendError::AllocationAccessDenied)?;
        if existing.owner != tenant {
            return Err(BackendError::AllocationAccessDenied);
        }
        let entry = self
            .allocations
            .remove(&allocation)
            .ok_or(BackendError::AllocationAccessDenied)?;
        self.allocated_bytes = self
            .allocated_bytes
            .checked_sub(entry.bytes.len() as u64)
            .ok_or_else(|| BackendError::Failure("allocation accounting underflow".to_owned()))?;
        self.recycled_regions.push(entry.bytes);
        Ok(())
    }

    fn read(
        &self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, BackendError> {
        let entry = self.allocation(tenant, allocation)?;
        let start = usize::try_from(offset).map_err(|_| BackendError::OutOfBounds)?;
        let length = usize::try_from(len).map_err(|_| BackendError::OutOfBounds)?;
        let end = start.checked_add(length).ok_or(BackendError::OutOfBounds)?;
        entry
            .bytes
            .get(start..end)
            .map(ToOwned::to_owned)
            .ok_or(BackendError::OutOfBounds)
    }

    fn write(
        &mut self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), BackendError> {
        let entry = self.allocation_mut(tenant, allocation)?;
        let start = usize::try_from(offset).map_err(|_| BackendError::OutOfBounds)?;
        let end = start
            .checked_add(data.len())
            .ok_or(BackendError::OutOfBounds)?;
        let target = entry
            .bytes
            .get_mut(start..end)
            .ok_or(BackendError::OutOfBounds)?;
        target.copy_from_slice(data);
        Ok(())
    }

    fn launch(&mut self, _tenant: TenantId, duration_ns: u64) -> Result<(), BackendError> {
        self.simulated_kernel_ns = self
            .simulated_kernel_ns
            .checked_add(duration_ns)
            .ok_or_else(|| BackendError::Failure("simulated time counter overflow".to_owned()))?;
        Ok(())
    }

    fn query(&self) -> BackendInfo {
        BackendInfo {
            name: "mock".to_owned(),
            total_memory_bytes: self.capacity_bytes,
            allocated_memory_bytes: self.allocated_bytes,
            simulated_kernel_ns: self.simulated_kernel_ns,
        }
    }
}

/// Instrumented mock backend for downstream failure and ordering tests.
#[cfg(feature = "test-support")]
pub mod test_support;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_and_identifier_failures_preserve_live_accounting() {
        let mut backend = MockBackend::new(8);
        let tenant = TenantId(1);
        backend.alloc(tenant, 1).unwrap();
        assert_eq!(
            backend.alloc(tenant, u64::MAX),
            Err(BackendError::CapacityExceeded)
        );
        assert_eq!(backend.query().allocated_memory_bytes, 1);
        backend.next_id = u64::MAX;
        assert_eq!(
            backend.alloc(tenant, 1),
            Err(BackendError::IdentifierExhausted)
        );
        assert_eq!(backend.query().allocated_memory_bytes, 1);
    }

    #[test]
    fn simulated_time_overflow_keeps_previous_counter() {
        let mut backend = MockBackend::new(0);
        backend.launch(TenantId(1), u64::MAX).unwrap();
        assert!(backend.launch(TenantId(1), 1).is_err());
        assert_eq!(backend.query().simulated_kernel_ns, u64::MAX);
    }
}

/// Maximum elements in the initial fixed work unit (256 KiB per buffer).
pub const MAX_VECTOR_ELEMENTS: u32 = 65_536;

/// Host-owned unsigned 32-bit vector addition, using little-endian buffer words.
/// Output must be a distinct allocation; inputs may be the same allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VectorAdd {
    /// First input allocation, starting at byte zero.
    pub left: AllocationId,
    /// Second input allocation, starting at byte zero.
    pub right: AllocationId,
    /// Output allocation, starting at byte zero.
    pub output: AllocationId,
    /// Non-zero word count, bounded by `MAX_VECTOR_ELEMENTS`.
    pub elements: u32,
}

impl VectorAdd {
    /// Validate work dimensions and reject output aliasing before submission.
    pub fn bytes(self) -> Result<u64, BackendError> {
        if self.elements == 0
            || self.elements > MAX_VECTOR_ELEMENTS
            || self.output == self.left
            || self.output == self.right
        {
            return Err(BackendError::Failure(
                "invalid vector dimensions or output alias".into(),
            ));
        }
        Ok(u64::from(self.elements) * 4)
    }
}

/// Synchronous completion; this is never returned for submission alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ComputeCompletion {
    /// Number of output words confirmed complete.
    pub elements: u32,
    /// Measured host time including submission and completion synchronization.
    pub host_elapsed_ns: u64,
    /// Device event duration, absent for the mock backend.
    pub device_elapsed_ns: Option<u64>,
}

/// Optional fixed-compute extension; arbitrary tenant kernel code is not accepted.
pub trait ComputeBackend: GpuBackend {
    /// Validate all references before mutation and wait for actual completion.
    /// Addition wraps modulo 2^32. On ambiguous execution failure the backend
    /// must reject further work and keep allocations owned for quarantine.
    fn vector_add(
        &mut self,
        tenant: TenantId,
        job: VectorAdd,
    ) -> Result<ComputeCompletion, BackendError>;
}

impl ComputeBackend for MockBackend {
    fn vector_add(
        &mut self,
        tenant: TenantId,
        job: VectorAdd,
    ) -> Result<ComputeCompletion, BackendError> {
        let bytes = job.bytes()?;
        let left = self.read(tenant, job.left, 0, bytes)?;
        let right = self.read(tenant, job.right, 0, bytes)?;
        if self.allocation(tenant, job.output)?.bytes.len() < bytes as usize {
            return Err(BackendError::OutOfBounds);
        }
        let mut output = Vec::with_capacity(bytes as usize);
        for (a, b) in left.chunks_exact(4).zip(right.chunks_exact(4)) {
            let a = u32::from_le_bytes(a.try_into().expect("four-byte word"));
            let b = u32::from_le_bytes(b.try_into().expect("four-byte word"));
            output.extend(a.wrapping_add(b).to_le_bytes());
        }
        self.write(tenant, job.output, 0, &output)?;
        Ok(ComputeCompletion {
            elements: job.elements,
            host_elapsed_ns: 0,
            device_elapsed_ns: None,
        })
    }
}
