#![forbid(unsafe_code)]
//! Initial measurement layer: real Unix socket clients in threads, no sandbox.
#[path = "cog-measure/process.rs"]
mod process;

use cog_backend::{GpuBackend, MockBackend, VectorAdd};
use cog_core::{AllocationId, Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_service::{
    profile::{Capture, Record},
    Client, Limits, Service,
};
use serde::Serialize;
use std::{
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct ProfileSettings {
    processes: bool,
    audit: bool,
    profile_runs: bool,
    every: u64,
    capacity: usize,
}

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
    profiled: bool,
    profile_order: &'static str,
    pair_order: &'static str,
    profiles: Vec<Capture>,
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
    profiling: bool,
    settings: ProfileSettings,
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
    let origin = Instant::now();
    let mut profiles = if profiling {
        (0..sizes.len())
            .map(|_| Capture::new(origin, 1, samples as u64, settings.capacity, settings.every))
            .collect::<io::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let started = Instant::now();
    for sample in 0..samples {
        for (i, &(owner, job)) in jobs.iter().enumerate() {
            let selected = profiling && profiles[i].selected(sample as u64 + 1);
            let offset = if selected { ns(origin) } else { 0 };
            let start = Instant::now();
            let completion = backend.compute(owner, job).map_err(io::Error::other)?;
            let duration = ns(start);
            latencies[i].push(duration);
            if profiling {
                profiles[i].push(Record {
                    operation: Some(Operation::Compute),
                    role: "direct",
                    session: i as u64 + 1,
                    tenant: owner.0,
                    sequence: sample as u64 + 1,
                    started_ns: offset,
                    finished_ns: if selected { ns(origin) } else { 0 },
                    round_trip_ns: duration,
                    backend_host_ns: Some(completion.host_elapsed_ns),
                    device_ns: completion.device_elapsed_ns,
                    ..Record::default()
                });
            }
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
        audit_subscriber: if settings.audit {
            "json_stderr"
        } else {
            "none"
        },
        profiled: profiling,
        profile_order: "off_first",
        pair_order: "direct_first",
        profiles,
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
    profiling: bool,
    settings: ProfileSettings,
) -> io::Result<Report> {
    if settings.processes {
        return process::measure(backend, sizes, warmup, samples, repeat, settings);
    }
    let name = backend.query().name;
    let service = Service::new(
        backend,
        Limits {
            session_lifetime: Duration::from_secs(300),
            ..Limits::default()
        },
    )?;
    let origin = Instant::now();
    let (ready_tx, ready_rx) = mpsc::channel();
    let mut starts = Vec::new();
    let mut verifies = Vec::new();
    let mut servers = Vec::new();
    let mut clients = Vec::new();
    for (i, &elements) in sizes.iter().enumerate() {
        let (id, socket) = service.register(tenant(i, elements, warmup + samples))?;
        let service = service.clone();
        let first = 4 + 2 * (u64::from(elements) * 4).div_ceil(4096) + warmup as u64;
        servers.push(thread::spawn(move || {
            let mut capture = Capture::new(
                origin,
                first,
                first + samples as u64 - 1,
                if profiling { settings.capacity } else { 0 },
                settings.every,
            )?;
            let report = if profiling {
                service.serve_profiled(id, &mut capture)
            } else {
                service.serve(id)
            }?;
            Ok::<_, io::Error>((report, capture))
        }));
        let ready = ready_tx.clone();
        let (start_tx, start_rx) = mpsc::channel();
        starts.push(start_tx);
        let (verify_tx, verify_rx) = mpsc::channel::<()>();
        verifies.push(verify_tx);
        clients.push(thread::spawn(move||->io::Result<(TenantResult,u64,Capture)> {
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
            let mut capture=Capture::new(origin,first,first+samples as u64-1,if profiling {settings.capacity} else {0},settings.every)?;
            let mut latencies=Vec::with_capacity(samples);
            ready.send(()).map_err(|_|error("coordinator closed"))?;
            let start:Instant=start_rx.recv_timeout(Duration::from_secs(30)).map_err(io::Error::other)?;
            for sample in 0..samples {
                let request_start=Instant::now();
                let response=if profiling && capture.selected(first+sample as u64) {
                    let (response,record)=client.request_profiled(request.clone(),origin,id,i as u64)?;
                    capture.push(record);
                    response.map_err(|_|error("profiled compute failed"))?
                } else {
                    let response=rpc(&mut client,request.clone())?;
                    if profiling { capture.push(Record{sequence:first+sample as u64,..Record::default()}); }
                    response
                };
                if !matches!(response,Response::Computed{elements:actual,..} if actual==elements) { return Err(error("unexpected compute response")); }
                latencies.push(ns(request_start));
            }
            let elapsed=ns(start);
            ready.send(()).map_err(|_|error("coordinator closed"))?;
            verify_rx.recv_timeout(Duration::from_secs(30)).map_err(io::Error::other)?;
            for offset in (0..u64::from(elements)*4).step_by(4096) {
                let len=(u64::from(elements)*4-offset).min(4096);
                match rpc(&mut client,Request::Read{allocation:ids[2],offset,len})? { Response::Data{bytes}=>check(&bytes)?, _=>return Err(error("expected readback")) }
            }
            Ok((result(i,elements,latencies),elapsed,capture))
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
    let mut profiles = Vec::new();
    let mut elapsed = 0;
    for client in clients {
        let (row, time, capture) = client.join().map_err(|_| error("client panic"))??;
        if profiling {
            profiles.push(capture);
        }
        rows.push(row);
        elapsed = elapsed.max(time);
    }
    for server in servers {
        let (report, capture) = server.join().map_err(|_| error("server panic"))??;
        if profiling {
            profiles.push(capture);
        }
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
        audit_subscriber: if settings.audit {
            "json_stderr"
        } else {
            "none"
        },
        profiled: profiling,
        profile_order: "off_first",
        pair_order: "direct_first",
        profiles,
    })
}
fn run<B: GpuBackend + Send + 'static>(
    factory: impl Fn() -> io::Result<B>,
    samples: usize,
    warmup: usize,
    balanced: bool,
    settings: ProfileSettings,
) -> io::Result<()> {
    for repeat in 0..if balanced { 6 } else { 5 } {
        for sizes in [&[65536][..], &[32, 65536][..]] {
            let modes = if balanced && settings.profile_runs {
                if matches!(repeat % 6, 1 | 2 | 5) {
                    vec![true, false]
                } else {
                    vec![false, true]
                }
            } else {
                vec![false]
            };
            for profiling in modes {
                let socket_first = balanced && repeat % 2 == 1;
                let mut reports = if socket_first {
                    vec![
                        ipc(
                            factory()?,
                            sizes,
                            warmup,
                            samples,
                            repeat,
                            profiling,
                            settings,
                        )?,
                        direct(
                            factory()?,
                            sizes,
                            warmup,
                            samples,
                            repeat,
                            profiling,
                            settings,
                        )?,
                    ]
                } else {
                    vec![
                        direct(
                            factory()?,
                            sizes,
                            warmup,
                            samples,
                            repeat,
                            profiling,
                            settings,
                        )?,
                        ipc(
                            factory()?,
                            sizes,
                            warmup,
                            samples,
                            repeat,
                            profiling,
                            settings,
                        )?,
                    ]
                };
                for report in &mut reports {
                    report.schema = 2;
                    report.profile_order = if balanced && matches!(repeat % 6, 1 | 2 | 5) {
                        "on_first"
                    } else {
                        "off_first"
                    };
                    report.pair_order = if socket_first {
                        "socket_first"
                    } else {
                        "direct_first"
                    };
                    serde_json::to_writer(io::stdout().lock(), &report)?;
                    println!();
                }
            }
        }
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--process-child") {
        return process::child(&args[1..]);
    }
    let mut samples = 100usize;
    let mut warmup = 10usize;
    let mut cuda = false;
    let mut balanced = false;
    let mut settings = ProfileSettings {
        every: 1,
        capacity: 4096,
        processes: false,
        audit: false,
        profile_runs: true,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cuda" => cuda = true,
            "--processes" => settings.processes = true,
            "--audit" => settings.audit = true,
            "--unprofiled-only" => settings.profile_runs = false,
            "--balanced" => balanced = true,
            "--profile-every" => {
                settings.every = args
                    .next()
                    .ok_or_else(|| error("missing profile rate"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            "--profile-capacity" => {
                settings.capacity = args
                    .next()
                    .ok_or_else(|| error("missing profile capacity"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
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
    if !(1..=10000).contains(&samples)
        || warmup > 1000
        || settings.every == 0
        || settings.capacity == 0
        || settings.capacity > 4096
    {
        return Err(error("samples must be 1..10000; warmup <=1000"));
    }
    if settings.processes && samples > 4096 {
        return Err(error("process reports support at most 4096 samples"));
    }
    if settings.processes && balanced && settings.profile_runs {
        return Err(error(
            "process mode requires --unprofiled-only with --balanced",
        ));
    }
    if settings.audit {
        cog_service::audit::install().map_err(io::Error::other)?;
    }
    if cuda {
        #[cfg(feature = "cuda")]
        return run(
            || cog_nvidia::NvidiaBackend::new(0, 2 * 1024 * 1024).map_err(io::Error::other),
            samples,
            warmup,
            balanced,
            settings,
        );
        #[cfg(not(feature = "cuda"))]
        return Err(error("CUDA requested but feature not enabled"));
    }
    run(
        || Ok(MockBackend::new(2 * 1024 * 1024)),
        samples,
        warmup,
        balanced,
        settings,
    )
}
