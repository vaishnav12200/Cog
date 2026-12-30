#![forbid(unsafe_code)]

use cog_backend::MockBackend;
use cog_core::{Operation, Policy, Quota, Request, Tenant, TenantId};
use cog_gateway::Gateway;
use cog_sched::{Job, Scheduler};
use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};

fn tenant() -> Tenant {
    Tenant {
        id: TenantId(1),
        policy: Policy::allow([Operation::Query, Operation::Launch]),
        quota: Quota {
            max_memory_bytes: 0,
            max_requests: u64::MAX,
            max_kernel_ns_per_request: u64::MAX,
            max_compute_elements_per_request: 1024,
        },
    }
}

fn gateway_overhead(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("gateway_request_overhead");
    group.throughput(Throughput::Elements(1));
    group.bench_function("query", |bencher| {
        let tenant = tenant();
        let mut gateway = Gateway::new(MockBackend::new(0));
        bencher.iter(|| black_box(gateway.handle(&tenant, Request::Query)));
    });
    group.finish();
}

fn scheduler_overhead(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("scheduler_overhead");
    for request_count in [1u64, 16, 128] {
        group.throughput(Throughput::Elements(request_count));
        group.bench_with_input(
            BenchmarkId::from_parameter(request_count),
            &request_count,
            |bencher, count| {
                bencher.iter(|| {
                    let mut backend = MockBackend::new(0);
                    let jobs = (0..*count).map(|id| Job {
                        id,
                        tenant: TenantId(id % 4),
                        work_ns: 10,
                    });
                    black_box(Scheduler::new(5).run(&mut backend, jobs))
                });
            },
        );
    }
    group.finish();
}

criterion_group!(benches, gateway_overhead, scheduler_overhead);
criterion_main!(benches);
