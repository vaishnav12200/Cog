#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Per-tenant memory accounting and mandatory scrubbing before release.

use cog_backend::{BackendError, GpuBackend};
use cog_core::{AllocationId, CogError, TenantId};
use std::collections::HashMap;

/// Memory manager owning all allocation calls to one backend.
pub struct MemoryManager<B> {
    backend: B,
    allocations: HashMap<AllocationId, (TenantId, u64)>,
    usage: HashMap<TenantId, u64>,
}

impl<B: GpuBackend> MemoryManager<B> {
    /// Create a memory manager around a backend.
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            allocations: HashMap::new(),
            usage: HashMap::new(),
        }
    }

    /// Allocate and scrub memory if doing so would stay within `quota_bytes`.
    pub fn allocate(
        &mut self,
        tenant: TenantId,
        bytes: u64,
        quota_bytes: u64,
    ) -> Result<AllocationId, CogError> {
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
        self.backend
            .scrub(tenant, allocation)
            .map_err(CogError::from)?;
        self.allocations.insert(allocation, (tenant, bytes));
        self.usage.insert(tenant, requested_total);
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
        self.backend
            .scrub(tenant, allocation)
            .map_err(CogError::from)?;
        self.backend
            .free(tenant, allocation)
            .map_err(CogError::from)?;
        self.allocations.remove(&allocation);
        if updated == 0 {
            self.usage.remove(&tenant);
        } else {
            self.usage.insert(tenant, updated);
        }
        Ok(())
    }

    /// Read from an allocation; the backend enforces allocation ownership.
    pub fn read(
        &self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, CogError> {
        self.backend
            .read(tenant, allocation, offset, len)
            .map_err(map_backend_error)
    }

    /// Write to an allocation; the backend enforces allocation ownership.
    pub fn write(
        &mut self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), CogError> {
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
        self.backend
            .launch(tenant, duration_ns)
            .map_err(CogError::from)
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
