#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Deny-by-default request mediation and audit logging.

use cog_backend::{BackendError, GpuBackend};
use cog_core::{CogError, Operation, Request, Response, Tenant, TenantId};
use cog_mem::MemoryManager;
use cog_sched::{Job, ScheduleReport, Scheduler, SchedulerError};
use std::collections::HashMap;
use tracing::{info, warn};

/// Gateway that validates every request before forwarding it to memory or a backend.
pub struct Gateway<B> {
    memory: MemoryManager<B>,
    request_counts: HashMap<TenantId, u64>,
}

impl<B: GpuBackend> Gateway<B> {
    /// Create a gateway around a backend. Policies are supplied for each request's tenant.
    pub fn new(backend: B) -> Self {
        Self {
            memory: MemoryManager::new(backend),
            request_counts: HashMap::new(),
        }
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
    pub fn schedule(
        &mut self,
        tenants: &[Tenant],
        jobs: impl IntoIterator<Item = Job>,
        max_slice_ns: u64,
        max_dispatch_slices: usize,
    ) -> Result<ScheduleReport, CogError> {
        let jobs: Vec<Job> = jobs.into_iter().collect();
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
            for job in &jobs {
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
            }

            Scheduler::new(max_slice_ns)
                .run_with_bounded(jobs, max_dispatch_slices, |tenant, duration_ns| {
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
        *count = count.saturating_add(1);
        if *count > tenant.quota.max_requests {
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
            Request::Query => {
                let info = self.memory.query();
                Ok(Response::DeviceInfo {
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
            },
        }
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
