#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Per-tenant memory accounting and mandatory scrubbing before release.

use cog_backend::{BackendError, GpuBackend};
use cog_core::{AllocationId, CogError, TenantId};
use std::collections::{HashMap, HashSet};

/// A failed cleanup attempt; the allocation remains owned and charged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CleanupFailure {
    /// Allocation requiring a later retry.
    pub allocation: AllocationId,
    /// Reason this cleanup attempt failed.
    pub error: CogError,
}

/// Outcome of a tenant cleanup pass, including resources still held.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CleanupReport {
    /// Number of allocations released during this pass.
    pub released_allocations: usize,
    /// Remaining allocations and their cleanup errors, ordered by handle.
    pub failures: Vec<CleanupFailure>,
    /// Bytes still charged to the tenant after this pass.
    pub remaining_bytes: u64,
}

/// Memory manager owning all allocation calls to one backend.
pub struct MemoryManager<B> {
    backend: B,
    allocations: HashMap<AllocationId, (TenantId, u64)>,
    usage: HashMap<TenantId, u64>,
    quarantined: HashSet<AllocationId>,
    closed: HashSet<TenantId>,
}

impl<B: GpuBackend> MemoryManager<B> {
    /// Create a memory manager around a backend.
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            allocations: HashMap::new(),
            usage: HashMap::new(),
            quarantined: HashSet::new(),
            closed: HashSet::new(),
        }
    }

    /// Allocate and scrub memory if doing so would stay within `quota_bytes`.
    pub fn allocate(
        &mut self,
        tenant: TenantId,
        bytes: u64,
        quota_bytes: u64,
    ) -> Result<AllocationId, CogError> {
        self.ensure_open(tenant)?;
        let used = self.usage.get(&tenant).copied().unwrap_or_default();
        let requested_total = used
            .checked_add(bytes)
            .ok_or_else(|| CogError::QuotaExceeded("memory accounting overflow".to_owned()))?;
        if requested_total > quota_bytes {
            return Err(CogError::QuotaExceeded(format!(
                "tenant {tenant:?} requested {bytes} bytes with {used}/{quota_bytes} bytes in use"
            )));
        }
        let allocation = self.backend.alloc(tenant, bytes).map_err(CogError::from)?;
        // Record ownership before any fallible operation on acquired storage.
        self.allocations.insert(allocation, (tenant, bytes));
        self.usage.insert(tenant, requested_total);
        self.quarantined.insert(allocation);
        self.backend
            .scrub(tenant, allocation)
            .map_err(CogError::from)?;
        self.quarantined.remove(&allocation);
        Ok(allocation)
    }

    /// Scrub and release an allocation, updating tenant usage only on success.
    pub fn free(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), CogError> {
        let (owner, bytes) = self
            .allocations
            .get(&allocation)
            .copied()
            .ok_or(CogError::AllocationAccessDenied)?;
        if owner != tenant {
            return Err(CogError::AllocationAccessDenied);
        }
        let usage = self.usage.get(&tenant).copied().unwrap_or_default();
        let updated = usage
            .checked_sub(bytes)
            .ok_or_else(|| CogError::Backend("memory accounting underflow".to_owned()))?;
        self.quarantined.insert(allocation);
        self.backend
            .scrub(tenant, allocation)
            .map_err(CogError::from)?;
        self.backend
            .free(tenant, allocation)
            .map_err(CogError::from)?;
        self.allocations.remove(&allocation);
        self.quarantined.remove(&allocation);
        if updated == 0 {
            self.usage.remove(&tenant);
        } else {
            self.usage.insert(tenant, updated);
        }
        Ok(())
    }

    /// Read owned, active storage; the backend also enforces ownership.
    pub fn read(
        &self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, CogError> {
        self.ensure_access(tenant, allocation)?;
        self.backend
            .read(tenant, allocation, offset, len)
            .map_err(map_backend_error)
    }

    /// Write owned, active storage; the backend also enforces ownership.
    pub fn write(
        &mut self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), CogError> {
        self.ensure_access(tenant, allocation)?;
        self.backend
            .write(tenant, allocation, offset, data)
            .map_err(map_backend_error)
    }

    /// Return memory currently accounted to one tenant.
    pub fn usage(&self, tenant: TenantId) -> u64 {
        self.usage.get(&tenant).copied().unwrap_or_default()
    }

    /// Launch a bounded unit of work through the wrapped backend.
    pub fn launch(&mut self, tenant: TenantId, duration_ns: u64) -> Result<(), CogError> {
        self.ensure_open(tenant)?;
        if self
            .allocations
            .iter()
            .any(|(id, (owner, _))| *owner == tenant && self.quarantined.contains(id))
        {
            return Err(CogError::Quarantined(tenant));
        }
        self.backend
            .launch(tenant, duration_ns)
            .map_err(CogError::from)
    }

    /// Count of live owned records, including quarantined allocations.
    pub fn allocation_count(&self) -> usize {
        self.allocations.len()
    }

    /// Final backend teardown after closing all tenant sessions.
    pub fn close_backend(&mut self) -> Result<(), CogError> {
        self.backend.close().map_err(CogError::from)
    }

    /// Backend readiness and fixed-compute capability.
    pub fn capabilities(&self) -> (bool, u32) {
        (self.backend.healthy(), self.backend.max_compute_elements())
    }

    /// Validate active owned buffers before fixed compute submission.
    pub fn compute(
        &mut self,
        tenant: TenantId,
        job: cog_backend::VectorAdd,
    ) -> Result<cog_backend::ComputeCompletion, CogError> {
        self.ensure_access(tenant, job.left)?;
        self.ensure_access(tenant, job.right)?;
        self.ensure_access(tenant, job.output)?;
        job.bytes()
            .map_err(|e| CogError::InvalidRequest(e.to_string()))?;
        self.backend.compute(tenant, job).map_err(map_backend_error)
    }

    /// Permanently close a tenant and attempt every allocation cleanup.
    /// Failed allocations remain quarantined and charged; call again to retry.
    pub fn cleanup_tenant(&mut self, tenant: TenantId) -> CleanupReport {
        self.closed.insert(tenant);
        let mut ids: Vec<_> = self
            .allocations
            .iter()
            .filter_map(|(id, (owner, _))| (*owner == tenant).then_some(*id))
            .collect();
        ids.sort_unstable();
        let mut report = CleanupReport::default();
        for allocation in ids {
            match self.free(tenant, allocation) {
                Ok(()) => report.released_allocations += 1,
                Err(error) => report.failures.push(CleanupFailure { allocation, error }),
            }
        }
        report.remaining_bytes = self.usage(tenant);
        report
    }

    /// Whether teardown has permanently closed this tenant.
    pub fn is_closed(&self, tenant: TenantId) -> bool {
        self.closed.contains(&tenant)
    }

    fn ensure_open(&self, tenant: TenantId) -> Result<(), CogError> {
        if self.is_closed(tenant) {
            Err(CogError::TenantClosed(tenant))
        } else {
            Ok(())
        }
    }

    fn ensure_access(&self, tenant: TenantId, allocation: AllocationId) -> Result<(), CogError> {
        self.ensure_open(tenant)?;
        match self.allocations.get(&allocation) {
            Some((owner, _)) if *owner == tenant => {}
            _ => return Err(CogError::AllocationAccessDenied),
        }
        if self.quarantined.contains(&allocation) {
            return Err(CogError::Quarantined(tenant));
        }
        Ok(())
    }

    /// Query the wrapped backend's capabilities and counters.
    pub fn query(&self) -> cog_backend::BackendInfo {
        self.backend.query()
    }
}

fn map_backend_error(error: BackendError) -> CogError {
    match error {
        BackendError::AllocationAccessDenied => CogError::AllocationAccessDenied,
        other => CogError::from(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cog_backend::MockBackend;
    use proptest::prelude::*;

    #[test]
    fn free_scrubs_before_region_is_reused() {
        let mut memory = MemoryManager::new(MockBackend::new(64));
        let first_tenant = TenantId(1);
        let second_tenant = TenantId(2);
        let first = memory.allocate(first_tenant, 16, 16).unwrap();
        memory.write(first_tenant, first, 0, &[0xA5; 16]).unwrap();
        memory.free(first_tenant, first).unwrap();

        let second = memory.allocate(second_tenant, 16, 16).unwrap();
        assert_eq!(
            memory.read(second_tenant, second, 0, 16).unwrap(),
            vec![0; 16]
        );
    }

    #[test]
    fn allocation_scrubs_a_region_reused_after_unmediated_free() {
        let first_tenant = TenantId(1);
        let second_tenant = TenantId(2);
        let mut backend = MockBackend::new(16);
        let stale = backend.alloc(first_tenant, 16).unwrap();
        backend.write(first_tenant, stale, 0, &[0x5A; 16]).unwrap();
        backend.free(first_tenant, stale).unwrap();

        let mut memory = MemoryManager::new(backend);
        let fresh = memory.allocate(second_tenant, 16, 16).unwrap();
        assert_eq!(
            memory.read(second_tenant, fresh, 0, 16).unwrap(),
            vec![0; 16]
        );
    }

    use cog_backend::test_support::{Call, FaultBackend};

    #[test]
    fn allocation_failure_has_no_charge_but_scrub_failure_is_quarantined() {
        let (backend, control) = FaultBackend::new(32);
        let mut memory = MemoryManager::new(backend);
        let tenant = TenantId(1);
        control.fail_next(Call::Allocate, None);
        assert!(memory.allocate(tenant, 8, 8).is_err());
        assert_eq!(memory.usage(tenant), 0);
        control.fail_next(Call::Scrub, None);
        assert!(memory.allocate(tenant, 8, 8).is_err());
        assert_eq!(memory.usage(tenant), 8);
        assert_eq!(memory.query().allocated_memory_bytes, 8);
        let id = AllocationId(1);
        let before = control.events().len();
        assert_eq!(
            memory.read(tenant, id, 0, 8),
            Err(CogError::Quarantined(tenant))
        );
        assert_eq!(
            memory.write(tenant, id, 0, &[1]),
            Err(CogError::Quarantined(tenant))
        );
        assert_eq!(memory.launch(tenant, 1), Err(CogError::Quarantined(tenant)));
        assert!(memory.allocate(tenant, 1, 8).is_err());
        assert_eq!(control.events().len(), before);
        assert_eq!(memory.cleanup_tenant(tenant).released_allocations, 1);
        assert_eq!(memory.query().allocated_memory_bytes, 0);
    }

    #[test]
    fn cleanup_continues_after_scrub_and_free_failures_then_retries() {
        let (backend, control) = FaultBackend::new(64);
        let mut memory = MemoryManager::new(backend);
        let tenant = TenantId(1);
        let ids: Vec<_> = (0..3)
            .map(|_| memory.allocate(tenant, 8, 64).unwrap())
            .collect();
        let other = memory.allocate(TenantId(2), 8, 64).unwrap();
        control.fail_next(Call::Scrub, Some(ids[0]));
        control.fail_next(Call::Free, Some(ids[1]));
        let start = control.events().len();
        let report = memory.cleanup_tenant(tenant);
        assert_eq!(report.released_allocations, 1);
        assert_eq!(report.remaining_bytes, 16);
        assert_eq!(
            report
                .failures
                .iter()
                .map(|f| f.allocation)
                .collect::<Vec<_>>(),
            ids[..2]
        );
        assert!(control.events()[start..]
            .iter()
            .all(|e| !(e.operation == Call::Free && e.allocation == Some(ids[0]))));
        assert_eq!(memory.read(TenantId(2), other, 0, 8).unwrap(), vec![0; 8]);
        assert_eq!(
            memory.allocate(tenant, 1, 64),
            Err(CogError::TenantClosed(tenant))
        );
        assert_eq!(
            memory.launch(tenant, 1),
            Err(CogError::TenantClosed(tenant))
        );
        let retry = memory.cleanup_tenant(tenant);
        assert_eq!(retry.released_allocations, 2);
        assert_eq!(retry.remaining_bytes, 0);
        assert!(retry.failures.is_empty());
        assert_eq!(memory.cleanup_tenant(tenant), CleanupReport::default());
    }

    #[test]
    fn free_scrubs_before_release_and_failed_free_blocks_access() {
        let (backend, control) = FaultBackend::new(8);
        let mut memory = MemoryManager::new(backend);
        let tenant = TenantId(1);
        let id = memory.allocate(tenant, 8, 8).unwrap();
        memory.write(tenant, id, 0, &[5; 8]).unwrap();
        control.fail_next(Call::Free, Some(id));
        assert!(memory.free(tenant, id).is_err());
        assert_eq!(memory.usage(tenant), 8);
        assert_eq!(
            memory.read(tenant, id, 0, 8),
            Err(CogError::Quarantined(tenant))
        );
        assert_eq!(memory.launch(tenant, 1), Err(CogError::Quarantined(tenant)));
        let start = control.events().len();
        memory.free(tenant, id).unwrap();
        assert_eq!(
            control.events()[start..]
                .iter()
                .map(|e| e.operation)
                .collect::<Vec<_>>(),
            vec![Call::Scrub, Call::Free]
        );
        assert_eq!(memory.usage(tenant), 0);
    }

    #[test]
    fn failed_free_scrub_never_releases_storage_and_quarantines_access() {
        let (backend, control) = FaultBackend::new(8);
        let mut memory = MemoryManager::new(backend);
        let tenant = TenantId(1);
        let id = memory.allocate(tenant, 8, 8).unwrap();
        control.fail_next(Call::Scrub, Some(id));
        assert!(memory.free(tenant, id).is_err());
        assert!(control.events().iter().all(|e| e.operation != Call::Free));
        assert_eq!(memory.usage(tenant), 8);
        assert_eq!(
            memory.read(tenant, id, 0, 1),
            Err(CogError::Quarantined(tenant))
        );
        assert_eq!(
            memory.write(tenant, id, 0, &[1]),
            Err(CogError::Quarantined(tenant))
        );
        memory.free(tenant, id).unwrap();
        assert_eq!(memory.usage(tenant), 0);
    }

    #[test]
    fn foreign_stale_and_out_of_range_access_is_denied() {
        let mut memory = MemoryManager::new(MockBackend::new(16));
        let owner = TenantId(1);
        let foreign = TenantId(2);
        let id = memory.allocate(owner, 8, 8).unwrap();
        assert_eq!(
            memory.write(foreign, id, 0, &[1]),
            Err(CogError::AllocationAccessDenied)
        );
        assert_eq!(
            memory.free(foreign, id),
            Err(CogError::AllocationAccessDenied)
        );
        for (offset, len) in [(9, 0), (7, 2), (u64::MAX, 2), (0, u64::MAX)] {
            assert!(memory.read(owner, id, offset, len).is_err());
        }
        assert!(memory.write(owner, id, u64::MAX, &[1, 2]).is_err());
        memory.free(owner, id).unwrap();
        let fresh = memory.allocate(owner, 8, 8).unwrap();
        assert_ne!(id, fresh);
        assert_eq!(
            memory.read(owner, id, 0, 1),
            Err(CogError::AllocationAccessDenied)
        );
        assert_eq!(
            memory.free(owner, id),
            Err(CogError::AllocationAccessDenied)
        );
    }

    #[test]
    fn memory_arithmetic_overflow_is_rejected_before_backend_call() {
        let (backend, control) = FaultBackend::new(8);
        let mut memory = MemoryManager::new(backend);
        let tenant = TenantId(1);
        memory.allocate(tenant, 1, u64::MAX).unwrap();
        let start = control.events().len();
        assert!(matches!(
            memory.allocate(tenant, u64::MAX, u64::MAX),
            Err(CogError::QuotaExceeded(_))
        ));
        assert_eq!(control.events().len(), start);
        assert_eq!(memory.usage(tenant), 1);
    }

    #[test]
    fn launch_failure_does_not_charge_backend_time() {
        let (backend, control) = FaultBackend::new(0);
        let mut memory = MemoryManager::new(backend);
        control.fail_next(Call::Launch, None);
        assert!(memory.launch(TenantId(1), 10).is_err());
        assert_eq!(memory.query().simulated_kernel_ns, 0);
        memory.launch(TenantId(1), 10).unwrap();
        assert_eq!(memory.query().simulated_kernel_ns, 10);
    }

    proptest! {
        #[test]
        fn tenants_cannot_read_each_others_memory(data in prop::collection::vec(any::<u8>(), 1..128)) {
            let mut memory = MemoryManager::new(MockBackend::new(512));
            let owner = TenantId(1);
            let other = TenantId(2);
            let allocation = memory.allocate(owner, data.len() as u64, 512).unwrap();
            memory.write(owner, allocation, 0, &data).unwrap();
            prop_assert_eq!(memory.read(other, allocation, 0, data.len() as u64), Err(CogError::AllocationAccessDenied));
            prop_assert_eq!(memory.read(owner, allocation, 0, data.len() as u64).unwrap(), data);
        }

        #[test]
        fn allocation_usage_never_exceeds_quota(quota in 0u64..4096, request in 0u64..8192) {
            let mut memory = MemoryManager::new(MockBackend::new(8192));
            let tenant = TenantId(7);
            let result = memory.allocate(tenant, request, quota);
            if request <= quota {
                prop_assert!(result.is_ok());
                prop_assert!(memory.usage(tenant) <= quota);
            } else {
                prop_assert!(result.is_err());
                prop_assert_eq!(memory.usage(tenant), 0);
            }
        }
    }
}

impl<B: cog_backend::ComputeBackend> MemoryManager<B> {
    /// Run fixed compute only against owned, active allocations.
    /// This host API does not add a new operation to the tenant wire protocol.
    pub fn vector_add(
        &mut self,
        tenant: TenantId,
        job: cog_backend::VectorAdd,
    ) -> Result<cog_backend::ComputeCompletion, CogError> {
        self.ensure_access(tenant, job.left)?;
        self.ensure_access(tenant, job.right)?;
        self.ensure_access(tenant, job.output)?;
        job.bytes().map_err(CogError::from)?;
        self.backend
            .vector_add(tenant, job)
            .map_err(map_backend_error)
    }
}

#[cfg(test)]
mod compute_tests {
    use super::*;
    use cog_backend::{MockBackend, VectorAdd, MAX_VECTOR_ELEMENTS};

    #[test]
    fn fixed_compute_checks_ownership_dimensions_and_completion() {
        let mut memory = MemoryManager::new(MockBackend::new(64));
        let tenant = TenantId(1);
        let a = memory.allocate(tenant, 8, 64).unwrap();
        let b = memory.allocate(tenant, 8, 64).unwrap();
        let out = memory.allocate(tenant, 8, 64).unwrap();
        memory.write(tenant, a, 0, &[255; 8]).unwrap();
        let ones: Vec<_> = [1u32, 2].into_iter().flat_map(u32::to_le_bytes).collect();
        memory.write(tenant, b, 0, &ones).unwrap();
        let job = VectorAdd {
            left: a,
            right: b,
            output: out,
            elements: 2,
        };
        assert_eq!(
            memory.vector_add(TenantId(2), job),
            Err(CogError::AllocationAccessDenied)
        );
        for invalid in [
            VectorAdd { elements: 0, ..job },
            VectorAdd {
                elements: MAX_VECTOR_ELEMENTS + 1,
                ..job
            },
            VectorAdd { elements: 3, ..job },
            VectorAdd { output: a, ..job },
        ] {
            assert!(memory.vector_add(tenant, invalid).is_err());
        }
        assert_eq!(memory.read(tenant, out, 0, 8).unwrap(), vec![0; 8]);
        assert_eq!(memory.vector_add(tenant, job).unwrap().elements, 2);
        let expected: Vec<_> = [0u32, 1].into_iter().flat_map(u32::to_le_bytes).collect();
        assert_eq!(memory.read(tenant, out, 0, 8).unwrap(), expected);
        memory.cleanup_tenant(tenant);
        assert_eq!(
            memory.vector_add(tenant, job),
            Err(CogError::TenantClosed(tenant))
        );
    }
}
