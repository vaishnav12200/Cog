//! Explicitly enabled test fixture; never used by the default runtime.

use crate::{BackendError, BackendInfo, GpuBackend, MockBackend};
use cog_core::{AllocationId, TenantId};
use std::cell::RefCell;
use std::rc::Rc;

/// Fallible backend operations supported by the fixture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Call {
    /// Allocate storage.
    Allocate,
    /// Clear storage.
    Scrub,
    /// Release storage.
    Free,
    /// Read storage.
    Read,
    /// Write storage.
    Write,
    /// Dispatch work.
    Launch,
}

/// An attempted backend operation, recorded before failure injection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    /// Attempted operation.
    pub operation: Call,
    /// Target allocation, when applicable.
    pub allocation: Option<AllocationId>,
}

/// Shared controls retained after transferring the backend to a manager.
#[derive(Clone, Default)]
pub struct Control(Rc<RefCell<State>>);

#[derive(Default)]
struct State {
    events: Vec<Event>,
    failures: Vec<Event>,
}

impl Control {
    /// Fail the next matching operation once; `None` matches any allocation.
    pub fn fail_next(&self, operation: Call, allocation: Option<AllocationId>) {
        self.0.borrow_mut().failures.push(Event {
            operation,
            allocation,
        });
    }

    /// Snapshot attempted operations, including failures.
    pub fn events(&self) -> Vec<Event> {
        self.0.borrow().events.clone()
    }

    fn attempt(
        &self,
        operation: Call,
        allocation: Option<AllocationId>,
    ) -> Result<(), BackendError> {
        let mut state = self.0.borrow_mut();
        state.events.push(Event {
            operation,
            allocation,
        });
        if let Some(index) = state.failures.iter().position(|event| {
            event.operation == operation
                && (event.allocation.is_none() || event.allocation == allocation)
        }) {
            state.failures.remove(index);
            return Err(BackendError::Failure(format!(
                "injected {operation:?} failure"
            )));
        }
        Ok(())
    }
}

/// Mock backend with independently injectable failures before mutation.
pub struct FaultBackend {
    inner: MockBackend,
    control: Control,
}

impl FaultBackend {
    /// Construct a backend and its shared failure/observation controls.
    pub fn new(capacity: u64) -> (Self, Control) {
        let control = Control::default();
        (
            Self {
                inner: MockBackend::new(capacity),
                control: control.clone(),
            },
            control,
        )
    }
}

impl GpuBackend for FaultBackend {
    fn alloc(&mut self, tenant: TenantId, bytes: u64) -> Result<AllocationId, BackendError> {
        self.control.attempt(Call::Allocate, None)?;
        self.inner.alloc(tenant, bytes)
    }
    fn scrub(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), BackendError> {
        self.control.attempt(Call::Scrub, Some(allocation))?;
        self.inner.scrub(tenant, allocation)
    }
    fn free(&mut self, tenant: TenantId, allocation: AllocationId) -> Result<(), BackendError> {
        self.control.attempt(Call::Free, Some(allocation))?;
        self.inner.free(tenant, allocation)
    }
    fn read(
        &self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, BackendError> {
        self.control.attempt(Call::Read, Some(allocation))?;
        self.inner.read(tenant, allocation, offset, len)
    }
    fn write(
        &mut self,
        tenant: TenantId,
        allocation: AllocationId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), BackendError> {
        self.control.attempt(Call::Write, Some(allocation))?;
        self.inner.write(tenant, allocation, offset, data)
    }
    fn launch(&mut self, tenant: TenantId, duration_ns: u64) -> Result<(), BackendError> {
        self.control.attempt(Call::Launch, None)?;
        self.inner.launch(tenant, duration_ns)
    }
    fn query(&self) -> BackendInfo {
        self.inner.query()
    }
}
