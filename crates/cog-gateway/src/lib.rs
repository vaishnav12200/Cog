#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Deny-by-default request mediation and audit logging.

use cog_backend::{BackendError, GpuBackend};
use cog_core::{CogError, Operation, Request, Response, Tenant, TenantId};
use cog_mem::{CleanupReport, MemoryManager};
use cog_sched::{Job, ScheduleReport, Scheduler, SchedulerError};
use std::collections::{HashMap, HashSet};
use tracing::{info, warn};

/// Admission ceilings for one synchronous scheduling batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScheduleLimits {
    /// Maximum number of jobs collected, including zero-duration jobs.
    pub max_jobs: usize,
    /// Maximum total requested work per tenant in a batch, before dispatch.
    pub max_work_ns_per_tenant: u64,
}

impl Default for ScheduleLimits {
    fn default() -> Self {
        Self {
            max_jobs: 1024,
            max_work_ns_per_tenant: u64::MAX,
        }
    }
}

/// Gateway that validates every request before forwarding it to memory or a backend.
pub struct Gateway<B> {
    memory: MemoryManager<B>,
    request_counts: HashMap<TenantId, u64>,
    schedule_limits: ScheduleLimits,
}

impl<B: GpuBackend> Gateway<B> {
    /// Create a gateway around a backend. Policies are supplied for each request's tenant.
    pub fn new(backend: B) -> Self {
        Self::with_schedule_limits(backend, ScheduleLimits::default())
    }

    /// Create a gateway with explicit job-count and per-tenant work ceilings.
    pub fn with_schedule_limits(backend: B, schedule_limits: ScheduleLimits) -> Self {
        Self {
            memory: MemoryManager::new(backend),
            request_counts: HashMap::new(),
            schedule_limits,
        }
    }

    /// Permanently reject new tenant work and retry cleanup of all owned memory.
    /// Scheduling is synchronous: no queued jobs survive a schedule call.
    pub fn cleanup_tenant(&mut self, tenant: TenantId) -> CleanupReport {
        self.memory.cleanup_tenant(tenant)
    }

    /// Trusted host accounting snapshot, including quarantined allocation records.
    pub fn snapshot(&self) -> (cog_backend::BackendInfo, usize) {
        (self.memory.query(), self.memory.allocation_count())
    }

    /// Whether the backend currently permits new work.
    pub fn is_healthy(&self) -> bool {
        self.memory.capabilities().0
    }

    /// Final backend teardown; call only after closing every tenant.
    pub fn close_backend(&mut self) -> Result<(), CogError> {
        self.memory.close_backend()
    }

    /// Validate, log, and execute a tenant request.
    pub fn handle(&mut self, tenant: &Tenant, request: Request) -> Result<Response, CogError> {
        let operation = request.operation();
        let decision = self
            .authorize(tenant, operation)
            .and_then(|()| self.execute(tenant, request));
        Self::log_decision(tenant.id, operation, &decision);
        decision
    }

    /// Admit and fairly schedule jobs for the supplied trusted tenant records.
    ///
    /// Each job is treated as one tenant request; every backend dispatch is also
    /// logged. The configured slice must fit within each tenant's per-request
    /// kernel quota. Work duration may span many slices; dispatch is bounded by
    /// `max_dispatch_slices`, and unfinished jobs are returned in the report.
    /// Batch count and total work are also bounded by `ScheduleLimits`.
    /// Unfinished work is discarded after reporting IDs, not retained for resume.
    /// Admission failure dispatches no work; attempted admissions still count.
    pub fn schedule(
        &mut self,
        tenants: &[Tenant],
        jobs: impl IntoIterator<Item = Job>,
        max_slice_ns: u64,
        max_dispatch_slices: usize,
    ) -> Result<ScheduleReport, CogError> {
        let decision = (|| {
            if max_slice_ns == 0 {
                return Err(CogError::InvalidRequest(
                    "maximum scheduler slice must be non-zero".to_owned(),
                ));
            }
            if max_dispatch_slices == 0 {
                return Err(CogError::InvalidRequest(
                    "maximum scheduler dispatch count must be non-zero".to_owned(),
                ));
            }
            let mut tenant_ids = HashSet::new();
            if tenants.iter().any(|tenant| !tenant_ids.insert(tenant.id)) {
                return Err(CogError::InvalidRequest(
                    "duplicate tenant records".to_owned(),
                ));
            }
            // Collect incrementally: even an endless iterator is rejected after
            // at most max_jobs + 1 items, before backend dispatch.
            let mut admitted = Vec::new();
            let mut ids = HashSet::new();
            let mut work = HashMap::<TenantId, u64>::new();
            for job in jobs {
                if admitted.len() >= self.schedule_limits.max_jobs {
                    return Err(CogError::QuotaExceeded("scheduled job count".to_owned()));
                }
                if !ids.insert(job.id) {
                    return Err(CogError::InvalidRequest(
                        "duplicate job identifier".to_owned(),
                    ));
                }
                let total = work.entry(job.tenant).or_default();
                *total = total
                    .checked_add(job.work_ns)
                    .filter(|value| *value <= self.schedule_limits.max_work_ns_per_tenant)
                    .ok_or_else(|| {
                        CogError::QuotaExceeded("scheduled work per tenant".to_owned())
                    })?;
                let Some(tenant) = tenants.iter().find(|tenant| tenant.id == job.tenant) else {
                    warn!(tenant_id = job.tenant.0, operation = ?Operation::Launch, decision = "deny", "GPU request decision: unknown tenant");
                    return Err(CogError::UnknownTenant(job.tenant));
                };
                let admission = self.authorize(tenant, Operation::Launch).and_then(|()| {
                    if max_slice_ns > tenant.quota.max_kernel_ns_per_request {
                        Err(CogError::QuotaExceeded(
                            "scheduler slice exceeds kernel duration quota".to_owned(),
                        ))
                    } else {
                        Ok(())
                    }
                });
                Self::log_decision(tenant.id, Operation::Launch, &admission);
                admission?;
                admitted.push(job);
            }

            Scheduler::new(max_slice_ns)
                .run_with_bounded(admitted, max_dispatch_slices, |tenant, duration_ns| {
                    let dispatch = self.memory.launch(tenant, duration_ns).map_err(|error| {
                        BackendError::Failure(error.to_string())
                    });
                    match &dispatch {
                        Ok(()) => info!(tenant_id = tenant.0, operation = ?Operation::Launch, duration_ns, decision = "allow", "GPU slice dispatch"),
                        Err(error) => warn!(tenant_id = tenant.0, operation = ?Operation::Launch, duration_ns, decision = "deny", error = %error, "GPU slice dispatch"),
                    }
                    dispatch
                })
                .map_err(map_scheduler_error)
        })();
        decision
    }

    fn authorize(&mut self, tenant: &Tenant, operation: Operation) -> Result<(), CogError> {
        let count = self.request_counts.entry(tenant.id).or_default();
        let next_count = count.checked_add(1);
        *count = next_count.unwrap_or(u64::MAX);
        if self.memory.is_closed(tenant.id) {
            return Err(CogError::TenantClosed(tenant.id));
        }
        if next_count.is_none() || *count > tenant.quota.max_requests {
            Err(CogError::QuotaExceeded("request count".to_owned()))
        } else if !tenant.policy.permits(operation) {
            Err(CogError::PolicyDenied(operation))
        } else {
            Ok(())
        }
    }

    fn log_decision<T>(tenant: TenantId, operation: Operation, result: &Result<T, CogError>) {
        match result {
            Ok(_) => {
                info!(tenant_id = tenant.0, operation = ?operation, decision = "allow", "GPU request decision")
            }
            Err(error) => {
                warn!(tenant_id = tenant.0, operation = ?operation, decision = "deny", error = %error, "GPU request decision")
            }
        }
    }

    fn execute(&mut self, tenant: &Tenant, request: Request) -> Result<Response, CogError> {
        if !self.is_healthy() && !matches!(request, Request::Query) {
            return Err(CogError::Backend(
                "backend unhealthy; new work rejected".into(),
            ));
        }
        match request {
            Request::Allocate { bytes } => {
                let allocation =
                    self.memory
                        .allocate(tenant.id, bytes, tenant.quota.max_memory_bytes)?;
                Ok(Response::Allocated { allocation })
            }
            Request::Free { allocation } => {
                self.memory.free(tenant.id, allocation)?;
                Ok(Response::Complete)
            }
            Request::Read {
                allocation,
                offset,
                len,
            } => {
                let bytes = self.memory.read(tenant.id, allocation, offset, len)?;
                Ok(Response::Data { bytes })
            }
            Request::Write {
                allocation,
                offset,
                data,
            } => {
                self.memory.write(tenant.id, allocation, offset, &data)?;
                Ok(Response::Complete)
            }
            Request::Launch { work_ns } => {
                if work_ns > tenant.quota.max_kernel_ns_per_request {
                    return Err(CogError::QuotaExceeded("kernel duration".to_owned()));
                }
                self.memory.launch(tenant.id, work_ns)?;
                Ok(Response::Launched {
                    elapsed_ns: work_ns,
                })
            }
            Request::VectorAdd {
                left,
                right,
                output,
                elements,
            } => {
                if elements > tenant.quota.max_compute_elements_per_request {
                    return Err(CogError::QuotaExceeded("compute words".into()));
                }
                if !self.memory.capabilities().0 {
                    return Err(CogError::Backend("backend unhealthy".into()));
                }
                let completion = self.memory.compute(
                    tenant.id,
                    cog_backend::VectorAdd {
                        left,
                        right,
                        output,
                        elements,
                    },
                )?;
                Ok(Response::Computed {
                    elements: completion.elements,
                    host_elapsed_ns: completion.host_elapsed_ns,
                    device_elapsed_ns: completion.device_elapsed_ns,
                    budget_overrun: completion
                        .device_elapsed_ns
                        .is_some_and(|ns| ns > tenant.quota.max_kernel_ns_per_request),
                })
            }
            Request::Query => {
                let info = self.memory.query();
                let (healthy, max_compute_elements) = self.memory.capabilities();
                Ok(Response::DeviceInfo {
                    healthy,
                    max_compute_elements,
                    name: info.name,
                    total_memory_bytes: info.total_memory_bytes,
                    allocated_memory_bytes: info.allocated_memory_bytes,
                    simulated_kernel_ns: info.simulated_kernel_ns,
                })
            }
        }
    }

    /// Return the number of requests attempted by a tenant, including denied requests.
    pub fn request_count(&self, tenant: TenantId) -> u64 {
        self.request_counts
            .get(&tenant)
            .copied()
            .unwrap_or_default()
    }

    /// Return whether the supplied policy allows a request operation.
    pub fn policy_allows(tenant: &Tenant, operation: Operation) -> bool {
        tenant.policy.permits(operation)
    }
}

fn map_scheduler_error(error: SchedulerError) -> CogError {
    match error {
        SchedulerError::Backend(error) => CogError::from(error),
        other => CogError::InvalidRequest(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cog_backend::MockBackend;
    use cog_core::{Policy, Quota};
    use cog_sched::Job;

    fn tenant(id: u64, memory: u64, max_requests: u64, max_kernel_ns: u64) -> Tenant {
        Tenant {
            id: TenantId(id),
            policy: Policy::allow([
                Operation::Allocate,
                Operation::Free,
                Operation::Read,
                Operation::Write,
                Operation::Launch,
                Operation::Query,
            ]),
            quota: Quota {
                max_memory_bytes: memory,
                max_requests,
                max_kernel_ns_per_request: max_kernel_ns,
                max_compute_elements_per_request: 1024,
            },
        }
    }

    use cog_backend::test_support::{Call, FaultBackend};

    #[test]
    fn denied_requests_exhaust_quota_and_counter_overflow_fails_closed() {
        let mut gateway = Gateway::new(MockBackend::new(0));
        let mut tenant = tenant(1, 0, 1, 1);
        tenant.policy = Policy::default();
        assert!(matches!(
            gateway.handle(&tenant, Request::Query),
            Err(CogError::PolicyDenied(_))
        ));
        assert!(matches!(
            gateway.handle(&tenant, Request::Query),
            Err(CogError::QuotaExceeded(_))
        ));
        assert_eq!(gateway.request_count(tenant.id), 2);
        tenant.quota.max_requests = u64::MAX;
        tenant.policy = Policy::allow([Operation::Query]);
        gateway.request_counts.insert(tenant.id, u64::MAX);
        assert!(matches!(
            gateway.handle(&tenant, Request::Query),
            Err(CogError::QuotaExceeded(_))
        ));
    }

    #[test]
    fn teardown_blocks_all_requests_and_scheduling_but_allows_cleanup_retry() {
        let (backend, control) = FaultBackend::new(16);
        let mut gateway = Gateway::new(backend);
        let tenant = tenant(1, 16, 100, 10);
        gateway
            .handle(&tenant, Request::Allocate { bytes: 8 })
            .unwrap();
        control.fail_next(Call::Scrub, None);
        assert_eq!(gateway.cleanup_tenant(tenant.id).remaining_bytes, 8);
        let before = control.events().len();
        for request in [
            Request::Query,
            Request::Allocate { bytes: 1 },
            Request::Launch { work_ns: 1 },
        ] {
            assert_eq!(
                gateway.handle(&tenant, request),
                Err(CogError::TenantClosed(tenant.id))
            );
        }
        assert_eq!(
            gateway.schedule(
                std::slice::from_ref(&tenant),
                [Job {
                    id: 1,
                    tenant: tenant.id,
                    work_ns: 1
                }],
                1,
                1
            ),
            Err(CogError::TenantClosed(tenant.id))
        );
        assert_eq!(control.events().len(), before);
        assert_eq!(gateway.cleanup_tenant(tenant.id).remaining_bytes, 0);
        assert_eq!(
            gateway.handle(&tenant, Request::Query),
            Err(CogError::TenantClosed(tenant.id))
        );
    }

    #[test]
    fn batch_admission_bounds_endless_input_and_per_tenant_work() {
        let (backend, control) = FaultBackend::new(0);
        let mut gateway = Gateway::with_schedule_limits(
            backend,
            ScheduleLimits {
                max_jobs: 2,
                max_work_ns_per_tenant: 10,
            },
        );
        let tenant = tenant(1, 0, 100, 5);
        let jobs = (0..).map(|id| Job {
            id,
            tenant: tenant.id,
            work_ns: 0,
        });
        assert!(matches!(
            gateway.schedule(std::slice::from_ref(&tenant), jobs, 1, 1),
            Err(CogError::QuotaExceeded(_))
        ));
        assert!(control.events().is_empty());
        for work in [6, u64::MAX] {
            let jobs = (0..2).map(|id| Job {
                id,
                tenant: tenant.id,
                work_ns: work,
            });
            assert!(matches!(
                gateway.schedule(std::slice::from_ref(&tenant), jobs, 1, 1),
                Err(CogError::QuotaExceeded(_))
            ));
        }
        assert!(control.events().is_empty());
        // The work limit applies to the batch total; the kernel quota to slices.
        let report = gateway
            .schedule(
                std::slice::from_ref(&tenant),
                [Job {
                    id: 9,
                    tenant: tenant.id,
                    work_ns: 10,
                }],
                5,
                1,
            )
            .unwrap();
        assert_eq!(report.slices.len(), 1);
        assert_eq!(report.unfinished_job_ids, vec![9]);
    }

    #[test]
    fn batch_work_overflow_is_rejected_before_any_dispatch() {
        let (backend, control) = FaultBackend::new(0);
        let mut gateway = Gateway::new(backend);
        let tenant = tenant(1, 0, 10, 1);
        let jobs = [
            Job {
                id: 1,
                tenant: tenant.id,
                work_ns: u64::MAX,
            },
            Job {
                id: 2,
                tenant: tenant.id,
                work_ns: 1,
            },
        ];
        assert!(matches!(
            gateway.schedule(&[tenant], jobs, 1, 1),
            Err(CogError::QuotaExceeded(_))
        ));
        assert!(control.events().is_empty());
    }

    #[test]
    fn invalid_batch_dispatches_nothing() {
        let (backend, control) = FaultBackend::new(0);
        let mut gateway = Gateway::new(backend);
        let tenant = tenant(1, 0, 100, 10);
        let job = Job {
            id: 1,
            tenant: tenant.id,
            work_ns: 1,
        };
        assert!(gateway
            .schedule(
                std::slice::from_ref(&tenant),
                [job.clone(), job.clone()],
                1,
                1
            )
            .is_err());
        assert!(gateway
            .schedule(&[tenant.clone(), tenant.clone()], [job.clone()], 1, 1)
            .is_err());
        assert!(gateway.schedule(&[], [job.clone()], 1, 1).is_err());
        assert!(gateway
            .schedule(std::slice::from_ref(&tenant), [job.clone()], 0, 1)
            .is_err());
        assert!(gateway
            .schedule(std::slice::from_ref(&tenant), [job.clone()], 1, 0)
            .is_err());
        assert!(gateway
            .schedule(std::slice::from_ref(&tenant), [job], 11, 1)
            .is_err());
        assert!(control.events().is_empty());
    }

    #[test]
    fn backend_dispatch_failure_is_reported_and_batch_is_not_retained() {
        let (backend, control) = FaultBackend::new(0);
        let mut gateway = Gateway::new(backend);
        let tenant = tenant(1, 0, 10, 10);
        control.fail_next(Call::Launch, None);
        assert!(matches!(
            gateway.schedule(
                std::slice::from_ref(&tenant),
                [Job {
                    id: 1,
                    tenant: tenant.id,
                    work_ns: 2
                }],
                1,
                2
            ),
            Err(CogError::Backend(_))
        ));
        let report = gateway.schedule(&[tenant], [], 1, 1).unwrap();
        assert!(report.slices.is_empty());
        assert!(report.unfinished_job_ids.is_empty());
        assert_eq!(control.events().len(), 1);
    }

    #[test]
    fn denies_by_default_and_logs_countable_decisions() {
        let mut gateway = Gateway::new(MockBackend::new(1024));
        let denied = Tenant {
            id: TenantId(1),
            policy: Policy::default(),
            quota: Quota {
                max_memory_bytes: 64,
                max_requests: 4,
                max_kernel_ns_per_request: 10,
                max_compute_elements_per_request: 1024,
            },
        };
        assert_eq!(
            gateway.handle(&denied, Request::Query),
            Err(CogError::PolicyDenied(Operation::Query))
        );
        assert_eq!(gateway.request_count(denied.id), 1);
    }

    #[test]
    fn simulated_two_tenant_adversary_is_confined_and_latency_is_bounded() {
        let first = tenant(1, 64, 32, 1_000_000);
        let second = tenant(2, 64, 32, 1_000_000);
        let mut gateway = Gateway::new(MockBackend::new(128));
        let allocation = match gateway
            .handle(&first, Request::Allocate { bytes: 32 })
            .unwrap()
        {
            Response::Allocated { allocation } => allocation,
            other => panic!("unexpected response: {other:?}"),
        };
        gateway
            .handle(
                &first,
                Request::Write {
                    allocation,
                    offset: 0,
                    data: vec![0xA5; 32],
                },
            )
            .unwrap();

        assert_eq!(
            gateway.handle(
                &second,
                Request::Read {
                    allocation,
                    offset: 0,
                    len: 32
                }
            ),
            Err(CogError::AllocationAccessDenied)
        );
        assert!(matches!(
            gateway.handle(&first, Request::Allocate { bytes: 65 }),
            Err(CogError::QuotaExceeded(_))
        ));

        let report = gateway
            .schedule(
                &[first.clone(), second.clone()],
                [
                    Job {
                        id: 1,
                        tenant: first.id,
                        work_ns: u64::MAX,
                    },
                    Job {
                        id: 2,
                        tenant: second.id,
                        work_ns: 100,
                    },
                ],
                100,
                4,
            )
            .unwrap();
        assert_eq!(report.p99_latency_ns(second.id), Some(200));
        assert!(report.slices.iter().all(|slice| slice.duration_ns <= 100));
        assert_eq!(report.unfinished_job_ids, vec![1]);
    }

    #[test]
    fn launch_duration_quota_is_enforced() {
        let tenant = tenant(9, 64, 4, 5);
        let mut gateway = Gateway::new(MockBackend::new(64));
        assert!(matches!(
            gateway.handle(&tenant, Request::Launch { work_ns: 6 }),
            Err(CogError::QuotaExceeded(_))
        ));
    }
}

#[cfg(test)]
mod compute_tests {
    use super::*;
    use cog_backend::MockBackend;
    use cog_core::{AllocationId, Policy, Quota};
    #[test]
    fn compute_policy_quota_ownership_and_completion() {
        let mut gateway = Gateway::new(MockBackend::new(64));
        let mut tenant = Tenant {
            id: TenantId(1),
            policy: Policy::allow([Operation::Allocate, Operation::Write, Operation::Read]),
            quota: Quota {
                max_memory_bytes: 64,
                max_requests: 100,
                max_kernel_ns_per_request: 1000,
                max_compute_elements_per_request: 4,
            },
        };
        let mut ids = Vec::new();
        for _ in 0..3 {
            match gateway
                .handle(&tenant, Request::Allocate { bytes: 16 })
                .unwrap()
            {
                Response::Allocated { allocation } => ids.push(allocation),
                _ => unreachable!(),
            }
        }
        let request = Request::VectorAdd {
            left: ids[0],
            right: ids[1],
            output: ids[2],
            elements: 4,
        };
        assert_eq!(
            gateway.handle(&tenant, request.clone()),
            Err(CogError::PolicyDenied(Operation::Compute))
        );
        tenant.policy.allowed_operations.insert(Operation::Compute);
        assert!(matches!(
            gateway.handle(
                &tenant,
                Request::VectorAdd {
                    left: ids[0],
                    right: ids[1],
                    output: ids[2],
                    elements: 5
                }
            ),
            Err(CogError::QuotaExceeded(_))
        ));
        assert_eq!(
            gateway.handle(
                &tenant,
                Request::VectorAdd {
                    left: AllocationId(999),
                    right: ids[1],
                    output: ids[2],
                    elements: 4
                }
            ),
            Err(CogError::AllocationAccessDenied)
        );
        assert!(matches!(
            gateway.handle(&tenant, request),
            Ok(Response::Computed { elements: 4, .. })
        ));
        gateway.cleanup_tenant(tenant.id);
        assert!(matches!(
            gateway.handle(&tenant, Request::Query),
            Err(CogError::TenantClosed(_))
        ));
    }
}
