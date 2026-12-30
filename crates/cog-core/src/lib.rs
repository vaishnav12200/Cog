#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Shared types and policy primitives for COG.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

/// Stable identifier assigned to a tenant.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct TenantId(
    /// Numeric identifier assigned by the trusted runtime.
    pub u64,
);

/// Identifier for an allocation managed by a GPU backend.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct AllocationId(
    /// Opaque numeric allocation handle.
    pub u64,
);

/// GPU operations that a tenant policy can explicitly allow.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Operation {
    /// Allocate device memory.
    Allocate,
    /// Release device memory.
    Free,
    /// Read bytes from an owned allocation.
    Read,
    /// Write bytes to an owned allocation.
    Write,
    /// Launch simulated or backend kernel work.
    Launch,
    /// Execute host-owned fixed compute.
    Compute,
    /// Query backend capabilities and counters.
    Query,
}

/// Resource ceilings applied by the gateway and memory manager.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    /// Maximum bytes allocated by one tenant at a time.
    pub max_memory_bytes: u64,
    /// Maximum attempted requests for a tenant over this gateway's lifetime.
    pub max_requests: u64,
    /// Maximum duration of one launch request, in simulated nanoseconds.
    pub max_kernel_ns_per_request: u64,
    /// Maximum fixed-compute words per request; missing config denies compute.
    #[serde(default)]
    pub max_compute_elements_per_request: u32,
}

/// Allowlist of operations available to a tenant.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    /// Explicitly permitted operations. An empty set denies all requests.
    pub allowed_operations: BTreeSet<Operation>,
}

impl Policy {
    /// Create a policy that permits the supplied operations.
    pub fn allow(operations: impl IntoIterator<Item = Operation>) -> Self {
        Self {
            allowed_operations: operations.into_iter().collect(),
        }
    }

    /// Return whether this policy permits an operation.
    pub fn permits(&self, operation: Operation) -> bool {
        self.allowed_operations.contains(&operation)
    }
}

/// Tenant identity and its gateway policy and resource quota.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Tenant {
    /// Tenant identifier.
    pub id: TenantId,
    /// Explicitly allowed GPU operations.
    pub policy: Policy,
    /// Resource ceilings enforced for this tenant.
    pub quota: Quota,
}

/// A request presented to the mediation gateway.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Request {
    /// Allocate device memory.
    Allocate {
        /// Number of bytes to allocate.
        bytes: u64,
    },
    /// Scrub and release an allocation owned by the caller.
    Free {
        /// Allocation to release.
        allocation: AllocationId,
    },
    /// Read a byte range from an owned allocation.
    Read {
        /// Allocation to read.
        allocation: AllocationId,
        /// Starting byte offset.
        offset: u64,
        /// Number of bytes to read.
        len: u64,
    },
    /// Write bytes into an owned allocation.
    Write {
        /// Allocation to write.
        allocation: AllocationId,
        /// Starting byte offset.
        offset: u64,
        /// Bytes to write.
        data: Vec<u8>,
    },
    /// Request simulated GPU execution time.
    Launch {
        /// Requested simulated execution duration in nanoseconds.
        work_ns: u64,
    },
    /// Add two owned u32 buffers into a distinct output buffer.
    VectorAdd {
        /// First input handle.
        left: AllocationId,
        /// Second input handle.
        right: AllocationId,
        /// Output handle.
        output: AllocationId,
        /// Nonzero word count.
        elements: u32,
    },
    /// Query backend capabilities and counters.
    Query,
}

impl Request {
    /// Return the operation represented by this request.
    pub fn operation(&self) -> Operation {
        match self {
            Self::Allocate { .. } => Operation::Allocate,
            Self::Free { .. } => Operation::Free,
            Self::Read { .. } => Operation::Read,
            Self::Write { .. } => Operation::Write,
            Self::Launch { .. } => Operation::Launch,
            Self::VectorAdd { .. } => Operation::Compute,
            Self::Query => Operation::Query,
        }
    }
}

/// Successful result of a mediated request.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Response {
    /// Allocation created by an allocate request.
    Allocated {
        /// Newly created allocation handle.
        allocation: AllocationId,
    },
    /// Request completed without a value.
    Complete,
    /// Bytes returned by a read request.
    Data {
        /// Bytes read from the allocation.
        bytes: Vec<u8>,
    },
    /// Simulated execution duration charged for a launch.
    Launched {
        /// Simulated duration in nanoseconds.
        elapsed_ns: u64,
    },
    /// Fixed compute completed and synchronized successfully.
    Computed {
        /// Completed words.
        elements: u32,
        /// Host submission plus synchronization duration, not device time.
        host_elapsed_ns: u64,
        /// Device event duration, absent for simulation.
        device_elapsed_ns: Option<u64>,
        /// Observed device duration exceeded the requested budget; no preemption implied.
        budget_overrun: bool,
    },
    /// Backend capability and accounting snapshot.
    DeviceInfo {
        /// Whether the backend permits new work.
        healthy: bool,
        /// Supported maximum words; zero means unsupported.
        max_compute_elements: u32,
        /// Backend name.
        name: String,
        /// Total device memory exposed by the backend.
        total_memory_bytes: u64,
        /// Currently allocated device memory.
        allocated_memory_bytes: u64,
        /// Simulated kernel time issued to the backend.
        simulated_kernel_ns: u64,
    },
}

/// Errors shared across COG crates.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum CogError {
    /// Tenant is not registered with the gateway.
    #[error("unknown tenant {0:?}")]
    UnknownTenant(TenantId),
    /// Tenant teardown has started; new work is permanently rejected.
    #[error("tenant {0:?} is closed")]
    TenantClosed(TenantId),
    /// Tenant has memory awaiting successful sanitization or release.
    #[error("tenant {0:?} has quarantined allocations")]
    Quarantined(TenantId),
    /// Request is not explicitly permitted by policy.
    #[error("operation {0:?} is denied by policy")]
    PolicyDenied(Operation),
    /// A resource quota would be exceeded.
    #[error("quota exceeded: {0}")]
    QuotaExceeded(String),
    /// Allocation does not exist or belongs to another tenant.
    #[error("allocation ownership or identifier check failed")]
    AllocationAccessDenied,
    /// Request arguments are invalid or cannot be represented.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// Backend operation failed.
    #[error("backend error: {0}")]
    Backend(String),
}
