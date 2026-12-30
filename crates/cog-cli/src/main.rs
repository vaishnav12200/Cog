#![forbid(unsafe_code)]

use cog_backend::MockBackend;
use cog_core::{Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_gateway::Gateway;
use cog_sched::Job;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let policy = Policy::allow([
        Operation::Allocate,
        Operation::Free,
        Operation::Read,
        Operation::Write,
        Operation::Launch,
        Operation::Query,
    ]);
    let tenant_a = Tenant {
        id: TenantId(1),
        policy: policy.clone(),
        quota: Quota {
            max_memory_bytes: 1024,
            max_requests: 100,
            max_kernel_ns_per_request: 1_000_000,
            max_compute_elements_per_request: 1024,
        },
    };
    let tenant_b = Tenant {
        id: TenantId(2),
        policy,
        quota: Quota {
            max_memory_bytes: 1024,
            max_requests: 100,
            max_kernel_ns_per_request: 1_000_000,
            max_compute_elements_per_request: 1024,
        },
    };

    let mut gateway = Gateway::new(MockBackend::new(2048));
    let allocation = match gateway.handle(&tenant_a, Request::Allocate { bytes: 64 })? {
        Response::Allocated { allocation } => allocation,
        response => return Err(format!("unexpected allocation response: {response:?}").into()),
    };
    gateway.handle(
        &tenant_a,
        Request::Write {
            allocation,
            offset: 0,
            data: vec![0xC0; 64],
        },
    )?;
    let cross_tenant_read = gateway.handle(
        &tenant_b,
        Request::Read {
            allocation,
            offset: 0,
            len: 64,
        },
    );
    let oversized_allocation = gateway.handle(&tenant_a, Request::Allocate { bytes: 2048 });

    let report = gateway.schedule(
        &[tenant_a.clone(), tenant_b.clone()],
        [
            Job {
                id: 1,
                tenant: tenant_a.id,
                work_ns: u64::MAX,
            },
            Job {
                id: 2,
                tenant: tenant_b.id,
                work_ns: 1_000,
            },
        ],
        1_000,
        4,
    )?;

    println!("COG mock multi-tenant scenario");
    println!("cross-tenant read denied: {}", cross_tenant_read.is_err());
    println!(
        "over-quota allocation denied: {}",
        oversized_allocation.is_err()
    );
    println!(
        "tenant B simulated p99 latency: {:?} ns",
        report.p99_latency_ns(tenant_b.id)
    );
    println!(
        "maximum observed slice: {:?} ns",
        report.slices.iter().map(|slice| slice.duration_ns).max()
    );
    println!(
        "unfinished jobs after bounded run: {:?}",
        report.unfinished_job_ids
    );
    println!("NOTE: results model software policy only; they do not establish real GPU isolation or preemption.");
    Ok(())
}
