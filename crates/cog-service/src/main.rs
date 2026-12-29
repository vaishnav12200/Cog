#![forbid(unsafe_code)]

use cog_backend::MockBackend;
use cog_core::{AllocationId, Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_service::{Client, ErrorCode, Limits, Service};
use std::io;
use std::os::fd::OwnedFd;
use std::process::{Command, Stdio};
use std::thread;

fn tenant(id: u64) -> Tenant {
    Tenant {
        id: TenantId(id),
        policy: Policy::allow([Operation::Allocate, Operation::Read, Operation::Query]),
        quota: Quota {
            max_memory_bytes: 1024,
            max_requests: 16,
            max_kernel_ns_per_request: 1000,
        },
    }
}

fn client_demo() -> io::Result<()> {
    let mut client = Client::new(io::stdin().lock(), io::stdout().lock());
    if !matches!(
        client.request(Request::Query)?,
        Ok(Response::DeviceInfo { .. })
    ) {
        return Err(io::Error::other("query failed"));
    }
    let allocation = match client.request(Request::Allocate { bytes: 8 })? {
        Ok(Response::Allocated { allocation }) => allocation,
        _ => return Err(io::Error::other("allocation failed")),
    };
    // Regardless of which child runs first, the other child's handle is foreign
    // or not yet allocated. The host's backend produces handles 1 and 2.
    let foreign = AllocationId(if allocation.0 == 1 { 2 } else { 1 });
    if client.request(Request::Read {
        allocation: foreign,
        offset: 0,
        len: 1,
    })? != Err(ErrorCode::Access)
    {
        return Err(io::Error::other("foreign allocation was accessible"));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--client-demo") {
        return client_demo();
    }
    let service = Service::new(MockBackend::new(2048), Limits::default())?;
    let mut children = Vec::new();
    let mut workers = Vec::new();
    for tenant_id in 1..=2 {
        let (id, client) = service.register(tenant(tenant_id))?;
        // Safe descriptor ownership transfer. Only this session's endpoint is
        // installed as child stdin/stdout; all other UnixStream FDs are CLOEXEC.
        let input: OwnedFd = client.try_clone()?.into();
        let output: OwnedFd = client.into();
        let child = Command::new(std::env::current_exe()?)
            .arg("--client-demo")
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::inherit())
            .spawn();
        match child {
            Ok(child) => children.push(child),
            Err(error) => {
                service.revoke(id)?;
                return Err(error);
            }
        }
        let service = service.clone();
        workers.push(thread::spawn(move || service.serve(id)));
    }
    for mut child in children {
        if !child.wait()?.success() {
            return Err(io::Error::other("client demo failed"));
        }
    }
    let mut released = 0;
    for worker in workers {
        let report = worker
            .join()
            .map_err(|_| io::Error::other("session worker panicked"))??;
        if !report.failures.is_empty() || report.remaining_bytes != 0 {
            return Err(io::Error::other("cleanup incomplete"));
        }
        released += report.released_allocations;
    }
    println!("two-process mock service demo passed; cleaned {released} allocations");
    println!("Process isolation and GPU device denial are not implemented by this demo.");
    Ok(())
}
