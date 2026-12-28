#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Deterministic equal-share, bounded-slice scheduler for simulated GPU work.

use cog_backend::{BackendError, GpuBackend};
use cog_core::TenantId;
use std::collections::{BTreeMap, HashSet, VecDeque};
use thiserror::Error;

/// One tenant's requested simulated GPU work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Job {
    /// Unique caller-provided job identifier.
    pub id: u64,
    /// Tenant submitting the job.
    pub tenant: TenantId,
    /// Total simulated work duration in nanoseconds.
    pub work_ns: u64,
}

/// Completion information for one scheduled job.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Completion {
    /// Job identifier.
    pub job_id: u64,
    /// Tenant that submitted the job.
    pub tenant: TenantId,
    /// Simulated time from scheduler start to completion.
    pub latency_ns: u64,
}

/// A single bounded execution slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Slice {
    /// Tenant that received the slice.
    pub tenant: TenantId,
    /// Job receiving the slice.
    pub job_id: u64,
    /// Simulated duration of this slice.
    pub duration_ns: u64,
}

/// Result of running a batch through the scheduler.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScheduleReport {
    /// Ordered list of backend slices.
    pub slices: Vec<Slice>,
    /// Jobs in completion order with their simulated response latency.
    pub completions: Vec<Completion>,
    /// Total simulated execution duration.
    pub total_time_ns: u64,
    /// Jobs still pending when a bounded run reached its dispatch limit.
    pub unfinished_job_ids: Vec<u64>,
}

impl ScheduleReport {
    /// Calculate the nearest-rank p99 completion latency for one tenant.
    pub fn p99_latency_ns(&self, tenant: TenantId) -> Option<u64> {
        let mut latencies: Vec<u64> = self
            .completions
            .iter()
            .filter(|completion| completion.tenant == tenant)
            .map(|completion| completion.latency_ns)
            .collect();
        if latencies.is_empty() {
            return None;
        }
        latencies.sort_unstable();
        let rank = latencies.len().saturating_mul(99).saturating_add(99) / 100;
        latencies.get(rank.saturating_sub(1)).copied()
    }
}

/// Scheduler configuration and execution errors.
#[derive(Debug, Error)]
pub enum SchedulerError {
    /// A zero-length time slice cannot make progress.
    #[error("maximum slice length must be non-zero")]
    ZeroSlice,
    /// Job identifiers must be unique within a batch.
    #[error("duplicate job identifier {0}")]
    DuplicateJob(u64),
    /// Simulated time accounting overflowed.
    #[error("simulated scheduler time overflow")]
    TimeOverflow,
    /// The backend rejected a scheduled slice.
    #[error(transparent)]
    Backend(#[from] BackendError),
}

struct PendingJob {
    job: Job,
    remaining_ns: u64,
}

/// Equal-share scheduler that gives each active tenant at most one slice per round.
///
/// This is a simulation scheduler: its boundedness does not imply that a real GPU
/// can preempt arbitrary kernels at the same granularity.
pub struct Scheduler {
    max_slice_ns: u64,
}

impl Scheduler {
    /// Create a scheduler with a fixed maximum simulated slice length.
    pub fn new(max_slice_ns: u64) -> Self {
        Self { max_slice_ns }
    }

    /// Run jobs round-robin through a backend and collect simulated latencies.
    pub fn run<B: GpuBackend>(
        &self,
        backend: &mut B,
        jobs: impl IntoIterator<Item = Job>,
    ) -> Result<ScheduleReport, SchedulerError> {
        self.run_with(jobs, |tenant, duration_ns| {
            backend.launch(tenant, duration_ns)
        })
    }

    /// Run jobs using a callback for each bounded dispatch slice.
    pub fn run_with<F>(
        &self,
        jobs: impl IntoIterator<Item = Job>,
        dispatch: F,
    ) -> Result<ScheduleReport, SchedulerError>
    where
        F: FnMut(TenantId, u64) -> Result<(), BackendError>,
    {
        self.run_with_limit(jobs, None, dispatch)
    }

    /// Run at most `max_dispatch_slices`, returning any jobs that remain pending.
    pub fn run_bounded<B: GpuBackend>(
        &self,
        backend: &mut B,
        jobs: impl IntoIterator<Item = Job>,
        max_dispatch_slices: usize,
    ) -> Result<ScheduleReport, SchedulerError> {
        self.run_with_limit(jobs, Some(max_dispatch_slices), |tenant, duration_ns| {
            backend.launch(tenant, duration_ns)
        })
    }

    /// Run at most `max_dispatch_slices` using a callback for each slice.
    pub fn run_with_bounded<F>(
        &self,
        jobs: impl IntoIterator<Item = Job>,
        max_dispatch_slices: usize,
        dispatch: F,
    ) -> Result<ScheduleReport, SchedulerError>
    where
        F: FnMut(TenantId, u64) -> Result<(), BackendError>,
    {
        self.run_with_limit(jobs, Some(max_dispatch_slices), dispatch)
    }

    fn run_with_limit<F>(
        &self,
        jobs: impl IntoIterator<Item = Job>,
        max_dispatch_slices: Option<usize>,
        mut dispatch: F,
    ) -> Result<ScheduleReport, SchedulerError>
    where
        F: FnMut(TenantId, u64) -> Result<(), BackendError>,
    {
        if self.max_slice_ns == 0 {
            return Err(SchedulerError::ZeroSlice);
        }
        let mut queues: BTreeMap<TenantId, VecDeque<PendingJob>> = BTreeMap::new();
        let mut ids = HashSet::new();
        for job in jobs {
            if !ids.insert(job.id) {
                return Err(SchedulerError::DuplicateJob(job.id));
            }
            queues.entry(job.tenant).or_default().push_back(PendingJob {
                remaining_ns: job.work_ns,
                job,
            });
        }

        let mut report = ScheduleReport::default();
        while !queues.is_empty()
            && max_dispatch_slices.is_none_or(|limit| report.slices.len() < limit)
        {
            let active_tenants: Vec<TenantId> = queues.keys().copied().collect();
            for tenant in active_tenants {
                if max_dispatch_slices.is_some_and(|limit| report.slices.len() >= limit) {
                    break;
                }
                let should_remove = {
                    let Some(queue) = queues.get_mut(&tenant) else {
                        continue;
                    };
                    let Some(mut pending) = queue.pop_front() else {
                        continue;
                    };
                    let duration_ns = pending.remaining_ns.min(self.max_slice_ns);
                    if duration_ns > 0 {
                        let next_time = report
                            .total_time_ns
                            .checked_add(duration_ns)
                            .ok_or(SchedulerError::TimeOverflow)?;
                        dispatch(tenant, duration_ns)?;
                        report.total_time_ns = next_time;
                        pending.remaining_ns -= duration_ns;
                        report.slices.push(Slice {
                            tenant,
                            job_id: pending.job.id,
                            duration_ns,
                        });
                    }
                    if pending.remaining_ns == 0 {
                        report.completions.push(Completion {
                            job_id: pending.job.id,
                            tenant,
                            latency_ns: report.total_time_ns,
                        });
                    } else {
                        queue.push_front(pending);
                    }
                    queue.is_empty()
                };
                if should_remove {
                    queues.remove(&tenant);
                }
            }
        }
        report.unfinished_job_ids = queues
            .values()
            .flat_map(|queue| queue.iter().map(|pending| pending.job.id))
            .collect();
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cog_backend::MockBackend;
    use proptest::prelude::*;

    #[test]
    fn dispatch_budget_is_exact_even_mid_round() {
        for budget in 0..8 {
            let mut backend = MockBackend::new(0);
            let jobs = (0..3).map(|id| Job {
                id,
                tenant: TenantId(id),
                work_ns: 10,
            });
            let report = Scheduler::new(1)
                .run_bounded(&mut backend, jobs, budget)
                .unwrap();
            assert_eq!(report.slices.len(), budget);
            assert_eq!(report.total_time_ns, budget as u64);
            assert_eq!(report.unfinished_job_ids.len(), 3);
        }
    }

    #[test]
    fn duplicates_are_rejected_before_dispatch() {
        let mut backend = MockBackend::new(0);
        let jobs = [
            Job {
                id: 1,
                tenant: TenantId(1),
                work_ns: 1,
            },
            Job {
                id: 1,
                tenant: TenantId(2),
                work_ns: 1,
            },
        ];
        assert!(matches!(
            Scheduler::new(1).run(&mut backend, jobs),
            Err(SchedulerError::DuplicateJob(1))
        ));
        assert_eq!(backend.query().simulated_kernel_ns, 0);
    }

    #[test]
    fn overflow_is_rejected_before_dispatching_unaccountable_work() {
        let mut calls = 0;
        let jobs = [
            Job {
                id: 1,
                tenant: TenantId(1),
                work_ns: u64::MAX,
            },
            Job {
                id: 2,
                tenant: TenantId(2),
                work_ns: 1,
            },
        ];
        let result = Scheduler::new(u64::MAX).run_with(jobs, |_, _| {
            calls += 1;
            Ok(())
        });
        assert!(matches!(result, Err(SchedulerError::TimeOverflow)));
        assert_eq!(calls, 1);
    }

    #[test]
    fn zero_slice_and_backend_failure_stop_execution() {
        let job = Job {
            id: 1,
            tenant: TenantId(1),
            work_ns: 2,
        };
        let mut calls = 0;
        assert!(matches!(
            Scheduler::new(0).run_with([job.clone()], |_, _| {
                calls += 1;
                Ok(())
            }),
            Err(SchedulerError::ZeroSlice)
        ));
        assert_eq!(calls, 0);
        assert!(matches!(
            Scheduler::new(1).run_with([job], |_, _| {
                calls += 1;
                Err(BackendError::Failure("test".into()))
            }),
            Err(SchedulerError::Backend(_))
        ));
        assert_eq!(calls, 1);
    }

    #[test]
    fn two_tenant_long_job_does_not_block_short_tenant_beyond_two_slices() {
        let mut backend = MockBackend::new(0);
        let scheduler = Scheduler::new(100);
        let report = scheduler
            .run_bounded(
                &mut backend,
                [
                    Job {
                        id: 1,
                        tenant: TenantId(1),
                        work_ns: u64::MAX,
                    },
                    Job {
                        id: 2,
                        tenant: TenantId(2),
                        work_ns: 100,
                    },
                ],
                4,
            )
            .unwrap();
        assert_eq!(report.p99_latency_ns(TenantId(2)), Some(200));
        assert!(report.slices.iter().all(|slice| slice.duration_ns <= 100));
        assert_eq!(report.unfinished_job_ids, vec![1]);
    }

    proptest! {
        #[test]
        fn slices_are_bounded_and_tenants_get_equal_opportunity(
            slice_ns in 1u64..1000,
            long_units in 1u64..100,
            short_work in 1u64..1000,
        ) {
            let mut backend = MockBackend::new(0);
            let short_work = short_work.min(slice_ns);
            let report = Scheduler::new(slice_ns)
                .run(&mut backend, [
                    Job { id: 1, tenant: TenantId(1), work_ns: long_units.saturating_mul(slice_ns) },
                    Job { id: 2, tenant: TenantId(2), work_ns: short_work },
                ])
                .unwrap();
            prop_assert!(report.slices.iter().all(|slice| slice.duration_ns <= slice_ns));
            let short_latency = report.p99_latency_ns(TenantId(2));
            prop_assert!(short_latency.is_some_and(|latency| latency <= slice_ns.saturating_mul(2)));
            prop_assert_eq!(report.total_time_ns, long_units.saturating_mul(slice_ns).saturating_add(short_work));
        }
    }
}
