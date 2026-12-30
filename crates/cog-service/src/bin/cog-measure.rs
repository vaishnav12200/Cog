#![forbid(unsafe_code)]
//! Initial measurement layer: real Unix socket clients in threads, no sandbox.
use cog_backend::{GpuBackend, MockBackend, VectorAdd};
use cog_core::{AllocationId, Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_service::{Client, Limits, Service};
use serde::Serialize;
use std::{
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize)]
struct TenantResult {
    tenant: usize,
    elements: u32,
    completed: usize,
    p50_ns: u64,
    p95_ns: u64,
    p99_ns: u64,
    max_ns: u64,
    samples_ns: Vec<u64>,
}
#[derive(Serialize)]
struct Report {
    schema: u32,
    backend: String,
    mode: &'static str,
    repeat: usize,
    warmup: usize,
    samples_per_tenant: usize,
    wall_ns: u64,
    jobs_per_second: f64,
    tenants: Vec<TenantResult>,
    cleanup_ok: bool,
    audit_subscriber: &'static str,
}
fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}
fn error(message: &str) -> io::Error {
    io::Error::other(message)
}
fn result(tenant: usize, elements: u32, mut values: Vec<u64>) -> TenantResult {
    values.sort_unstable();
    let percentile = |p: usize| values[(values.len() * p).div_ceil(100).saturating_sub(1)];
    TenantResult {
        tenant,
        elements,
        completed: values.len(),
        p50_ns: percentile(50),
        p95_ns: percentile(95),
        p99_ns: percentile(99),
        max_ns: *values.last().unwrap(),
        samples_ns: values,
    }
}
fn tenant(id: usize, elements: u32, attempts: usize) -> Tenant {
    Tenant {
        id: TenantId(id as u64),
        policy: Policy::allow([
            Operation::Allocate,
            Operation::Write,
            Operation::Read,
            Operation::Compute,
        ]),
        quota: Quota {
            max_memory_bytes: u64::from(elements) * 12,
            max_requests: attempts as u64 + 1000,
            max_kernel_ns_per_request: 1_000_000,
            max_compute_elements_per_request: elements,
        },
    }
}
fn words(elements: u32, value: u32) -> Vec<u8> {
    (0..elements).flat_map(|_| value.to_le_bytes()).collect()
}
fn check(data: &[u8]) -> io::Result<()> {
    if data.chunks_exact(4).any(|b| b != 3u32.to_le_bytes()) {
        return Err(error("incorrect compute output"));
    }
    Ok(())
}
fn direct<B: GpuBackend>(
    mut backend: B,
    sizes: &[u32],
    warmup: usize,
    samples: usize,
    repeat: usize,
) -> io::Result<Report> {
    let name = backend.query().name;
    let mut jobs = Vec::new();
    for (i, &elements) in sizes.iter().enumerate() {
        let owner = TenantId(i as u64);
        let mut ids = Vec::new();
        for _ in 0..3 {
            let id = backend
                .alloc(owner, u64::from(elements) * 4)
                .map_err(io::Error::other)?;
            backend.scrub(owner, id).map_err(io::Error::other)?;
            ids.push(id);
        }
        backend
            .write(owner, ids[0], 0, &words(elements, 1))
            .map_err(io::Error::other)?;
        backend
            .write(owner, ids[1], 0, &words(elements, 2))
            .map_err(io::Error::other)?;
        jobs.push((
            owner,
            VectorAdd {
                left: ids[0],
                right: ids[1],
                output: ids[2],
                elements,
            },
        ));
    }
    for _ in 0..warmup {
        for &(owner, job) in &jobs {
            backend.compute(owner, job).map_err(io::Error::other)?;
        }
    }
    let mut latencies = vec![Vec::with_capacity(samples); sizes.len()];
    let started = Instant::now();
    for _ in 0..samples {
        for (i, &(owner, job)) in jobs.iter().enumerate() {
            let start = Instant::now();
            backend.compute(owner, job).map_err(io::Error::other)?;
            latencies[i].push(ns(start));
        }
    }
    let elapsed = ns(started);
    for &(owner, job) in &jobs {
        check(
            &backend
                .read(owner, job.output, 0, u64::from(job.elements) * 4)
                .map_err(io::Error::other)?,
        )?;
        for id in [job.left, job.right, job.output] {
            backend.scrub(owner, id).map_err(io::Error::other)?;
            backend.free(owner, id).map_err(io::Error::other)?;
        }
    }
    let cleanup_ok = backend.query().allocated_memory_bytes == 0;
    backend.close().map_err(io::Error::other)?;
    if !cleanup_ok {
        return Err(error("direct cleanup failed"));
    }
    Ok(Report {
        schema: 1,
        backend: name,
        mode: "direct",
        repeat,
        warmup,
        samples_per_tenant: samples,
        wall_ns: elapsed,
        jobs_per_second: (samples * sizes.len()) as f64 * 1e9 / elapsed.max(1) as f64,
        tenants: latencies
            .into_iter()
            .enumerate()
            .map(|(i, v)| result(i, sizes[i], v))
            .collect(),
        cleanup_ok,
        audit_subscriber: "none",
    })
}
fn rpc<R: io::Read, W: io::Write>(
    client: &mut Client<R, W>,
    request: Request,
) -> io::Result<Response> {
    client
        .request(request)?
        .map_err(|e| error(&format!("request denied: {e:?}")))
}
fn allocated(response: Response) -> io::Result<AllocationId> {
    if let Response::Allocated { allocation } = response {
        Ok(allocation)
    } else {
        Err(error("expected allocation"))
    }
}
fn ipc<B: GpuBackend + Send + 'static>(
    backend: B,
    sizes: &[u32],
    warmup: usize,
    samples: usize,
    repeat: usize,
) -> io::Result<Report> {
    let name = backend.query().name;
    let service = Service::new(
        backend,
        Limits {
            session_lifetime: Duration::from_secs(300),
            ..Limits::default()
        },
    )?;
    let (ready_tx, ready_rx) = mpsc::channel();
    let mut starts = Vec::new();
    let mut verifies = Vec::new();
    let mut servers = Vec::new();
    let mut clients = Vec::new();
    for (i, &elements) in sizes.iter().enumerate() {
        let (id, socket) = service.register(tenant(i, elements, warmup + samples))?;
        let service = service.clone();
        servers.push(thread::spawn(move || service.serve(id)));
        let ready = ready_tx.clone();
        let (start_tx, start_rx) = mpsc::channel();
        starts.push(start_tx);
        let (verify_tx, verify_rx) = mpsc::channel::<()>();
        verifies.push(verify_tx);
        clients.push(thread::spawn(move||->io::Result<(TenantResult,u64)> {
            let mut client=Client::new(socket.try_clone()?,socket);
            let mut ids=Vec::new();
            for _ in 0..3 { ids.push(allocated(rpc(&mut client,Request::Allocate{bytes:u64::from(elements)*4})?)?); }
            for (id,value) in [(ids[0],1),(ids[1],2)] {
                let data=words(elements,value);
                for (index,chunk) in data.chunks(4096).enumerate() {
                    rpc(&mut client,Request::Write{allocation:id,offset:(index*4096) as u64,data:chunk.to_vec()})?;
                }
            }
            let request=Request::VectorAdd{left:ids[0],right:ids[1],output:ids[2],elements};
            for _ in 0..warmup { rpc(&mut client,request.clone())?; }
            ready.send(()).map_err(|_|error("coordinator closed"))?;
            let start:Instant=start_rx.recv_timeout(Duration::from_secs(30)).map_err(io::Error::other)?; let mut latencies=Vec::with_capacity(samples);
            for _ in 0..samples {
                let request_start=Instant::now();
                if !matches!(rpc(&mut client,request.clone())?,Response::Computed{elements:actual,..} if actual==elements) { return Err(error("unexpected compute response")); }
                latencies.push(ns(request_start));
            }
            let elapsed=ns(start);
            ready.send(()).map_err(|_|error("coordinator closed"))?;
            verify_rx.recv_timeout(Duration::from_secs(30)).map_err(io::Error::other)?;
            for offset in (0..u64::from(elements)*4).step_by(4096) {
                let len=(u64::from(elements)*4-offset).min(4096);
                match rpc(&mut client,Request::Read{allocation:ids[2],offset,len})? { Response::Data{bytes}=>check(&bytes)?, _=>return Err(error("expected readback")) }
            }
            Ok((result(i,elements,latencies),elapsed))
        }));
    }
    drop(ready_tx);
    for _ in sizes {
        if ready_rx.recv_timeout(Duration::from_secs(30)).is_err() {
            service.shutdown()?;
            drop(starts);
            drop(verifies);
            for client in clients {
                let _ = client.join();
            }
            for server in servers {
                let _ = server.join();
            }
            service.finalize()?;
            return Err(error("client setup failed or timed out"));
        }
    }
    let measurement_start = Instant::now();
    for start in starts {
        start
            .send(measurement_start)
            .map_err(|_| error("client stopped"))?;
    }
    for _ in sizes {
        if ready_rx.recv_timeout(Duration::from_secs(30)).is_err() {
            service.shutdown()?;
            drop(verifies);
            for client in clients {
                let _ = client.join();
            }
            for server in servers {
                let _ = server.join();
            }
            service.finalize()?;
            return Err(error("measurement failed or timed out"));
        }
    }
    for verify in verifies {
        verify
            .send(())
            .map_err(|_| error("client stopped before verification"))?;
    }
    let mut rows = Vec::new();
    let mut elapsed = 0;
    for client in clients {
        let (row, time) = client.join().map_err(|_| error("client panic"))??;
        rows.push(row);
        elapsed = elapsed.max(time);
    }
    for server in servers {
        let report = server.join().map_err(|_| error("server panic"))??;
        if report.remaining_bytes != 0 || !report.failures.is_empty() {
            return Err(error("IPC cleanup failed"));
        }
    }
    service.shutdown()?;
    service.finalize()?;
    Ok(Report {
        schema: 1,
        backend: name,
        mode: "unix_socket_threads",
        repeat,
        warmup,
        samples_per_tenant: samples,
        wall_ns: elapsed,
        jobs_per_second: (samples * sizes.len()) as f64 * 1e9 / elapsed.max(1) as f64,
        tenants: rows,
        cleanup_ok: true,
        audit_subscriber: "none",
    })
}
fn run<B: GpuBackend + Send + 'static>(
    factory: impl Fn() -> io::Result<B>,
    samples: usize,
    warmup: usize,
) -> io::Result<()> {
    for repeat in 0..5 {
        for sizes in [&[65536][..], &[32, 65536][..]] {
            for report in [
                direct(factory()?, sizes, warmup, samples, repeat)?,
                ipc(factory()?, sizes, warmup, samples, repeat)?,
            ] {
                serde_json::to_writer(io::stdout().lock(), &report)?;
                println!();
            }
        }
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut samples = 100usize;
    let mut warmup = 10usize;
    let mut cuda = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cuda" => cuda = true,
            "--samples" => {
                samples = args
                    .next()
                    .ok_or_else(|| error("missing samples"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            "--warmup" => {
                warmup = args
                    .next()
                    .ok_or_else(|| error("missing warmup"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            _ => return Err(error("unknown option")),
        }
    }
    if !(1..=10000).contains(&samples) || warmup > 1000 {
        return Err(error("samples must be 1..10000; warmup <=1000"));
    }
    if cuda {
        #[cfg(feature = "cuda")]
        return run(
            || cog_nvidia::NvidiaBackend::new(0, 2 * 1024 * 1024).map_err(io::Error::other),
            samples,
            warmup,
        );
        #[cfg(not(feature = "cuda"))]
        return Err(error("CUDA requested but feature not enabled"));
    }
    run(|| Ok(MockBackend::new(2 * 1024 * 1024)), samples, warmup)
}
