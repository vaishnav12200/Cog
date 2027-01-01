#![forbid(unsafe_code)]
//! Bounded, single-service/context reliability qualification with sandboxed clients.
use cog_backend::{GpuBackend, MockBackend};
use cog_core::{AllocationId, Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_service::{read_frame, rotating_log::RotatingLog, write_frame, Client, Limits, Service};
use serde::{Deserialize, Serialize};
use std::{
    io,
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
fn err(s: &str) -> io::Error {
    io::Error::other(s)
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct Stats {
    tenant: u64,
    completed: u64,
    churn_cycles: u64,
    last_latency_ns: u64,
    max_latency_ns: u64,
}
#[derive(Debug, Serialize, Deserialize)]
enum Control {
    Ready,
    Go,
    Progress(Stats),
    Finished(Stats),
}
fn rpc<R: io::Read, W: io::Write>(
    client: &mut Client<R, W>,
    request: Request,
) -> io::Result<Response> {
    client
        .request(request)?
        .map_err(|e| err(&format!("request failed: {e:?}")))
}
fn verify(bytes: &[u8]) -> io::Result<()> {
    if bytes.chunks_exact(4).any(|word| word != 3u32.to_le_bytes()) {
        return Err(err("incorrect compute output"));
    }
    Ok(())
}
fn initialize<R: io::Read, W: io::Write>(
    client: &mut Client<R, W>,
    elements: u32,
) -> io::Result<Vec<AllocationId>> {
    let mut ids = Vec::new();
    for _ in 0..3 {
        match rpc(
            client,
            Request::Allocate {
                bytes: u64::from(elements) * 4,
            },
        )? {
            Response::Allocated { allocation } => ids.push(allocation),
            _ => return Err(err("expected allocation")),
        }
    }
    for (id, value) in [(ids[0], 1u32), (ids[1], 2u32)] {
        let bytes: Vec<_> = (0..elements).flat_map(|_| value.to_le_bytes()).collect();
        for (i, chunk) in bytes.chunks(4096).enumerate() {
            rpc(
                client,
                Request::Write {
                    allocation: id,
                    offset: (i * 4096) as u64,
                    data: chunk.to_vec(),
                },
            )?;
        }
    }
    for offset in [0, u64::from(elements) * 4 - 4] {
        match rpc(
            client,
            Request::Read {
                allocation: ids[2],
                offset,
                len: 4,
            },
        )? {
            Response::Data { bytes } if bytes == [0; 4] => {}
            _ => return Err(err("new allocation was not cleared")),
        }
    }
    Ok(ids)
}
fn child(args: &[String]) -> io::Result<()> {
    if args.len() != 5 {
        return Err(err("invalid child arguments"));
    }
    let fault = &args[4];
    let id: u64 = args[0].parse().map_err(io::Error::other)?;
    let elements: u32 = args[1].parse().map_err(io::Error::other)?;
    let seconds: u64 = args[2].parse().map_err(io::Error::other)?;
    let rate: u64 = args[3].parse().map_err(io::Error::other)?;
    if ![32, 65536].contains(&elements)
        || !(1..=86400).contains(&seconds)
        || !(1..=1000).contains(&rate)
    {
        return Err(err("invalid child limits"));
    }
    for path in [
        "/dev/nvidia0",
        "/dev/nvidiactl",
        "/dev/dri/renderD128",
        "/dev/kfd",
    ] {
        if std::fs::File::open(path).is_ok() {
            return Err(err("GPU device visible"));
        }
    }
    for fd in std::fs::read_dir("/proc/self/fd")? {
        let fd = fd?;
        if fd.file_name().to_string_lossy().parse::<u32>().unwrap_or(0) > 2
            && std::fs::read_link(fd.path())
                .is_ok_and(|p| p.to_string_lossy().starts_with("socket:"))
        {
            return Err(err("unintended endpoint inherited"));
        }
    }
    let mut control = UnixStream::connect("/control/socket")?;
    control.set_read_timeout(Some(Duration::from_secs(30)))?;
    control.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut client = Client::new(io::stdin().lock(), io::stdout().lock());
    let mut ids = initialize(&mut client, elements)?;
    write_frame(&mut control, &Control::Ready)?;
    if !matches!(read_frame::<Control>(&mut control)?, Control::Go) {
        return Err(err("expected start"));
    }
    let start = Instant::now();
    let mut heartbeat = Instant::now();
    let mut stats = Stats {
        tenant: id,
        ..Stats::default()
    };
    while start.elapsed() < Duration::from_secs(seconds) {
        let round = Instant::now();
        if !matches!(rpc(&mut client,Request::VectorAdd{left:ids[0],right:ids[1],output:ids[2],elements})?,Response::Computed{elements:n,..} if n==elements)
        {
            return Err(err("compute failed"));
        }
        stats.last_latency_ns = round.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        stats.max_latency_ns = stats.max_latency_ns.max(stats.last_latency_ns);
        for offset in [0, u64::from(elements) * 4 - 4] {
            match rpc(
                &mut client,
                Request::Read {
                    allocation: ids[2],
                    offset,
                    len: 4,
                },
            )? {
                Response::Data { bytes } => verify(&bytes)?,
                _ => return Err(err("expected output")),
            }
        }
        stats.completed += 1;
        if fault == "disconnect" && id == 0 && stats.completed == 3 {
            return Err(err("injected client disconnect"));
        }
        if stats.completed % 64 == 0 {
            for offset in (0..u64::from(elements) * 4).step_by(4096) {
                match rpc(
                    &mut client,
                    Request::Read {
                        allocation: ids[2],
                        offset,
                        len: (u64::from(elements) * 4 - offset).min(4096),
                    },
                )? {
                    Response::Data { bytes } => verify(&bytes)?,
                    _ => return Err(err("expected readback")),
                }
            }
            let stale = ids[0];
            for allocation in ids {
                rpc(&mut client, Request::Free { allocation })?;
            }
            if client.request(Request::Read {
                allocation: stale,
                offset: 0,
                len: 4,
            })? != Err(cog_service::ErrorCode::Access)
            {
                return Err(err("stale handle accepted"));
            }
            ids = initialize(&mut client, elements)?;
            stats.churn_cycles += 1;
        }
        if heartbeat.elapsed() >= Duration::from_secs(1) {
            write_frame(&mut control, &Control::Progress(stats.clone()))?;
            heartbeat = Instant::now();
        }
        if let Some(wait) = Duration::from_nanos(1_000_000_000 / rate).checked_sub(round.elapsed())
        {
            thread::sleep(wait);
        }
    }
    // Intentionally disconnect with live buffers to exercise supervisor cleanup.
    write_frame(&mut control, &Control::Finished(stats))?;
    Ok(())
}
#[derive(Clone)]
struct Options {
    seconds: u64,
    rate: u64,
    output: PathBuf,
    log_bytes: u64,
    log_files: usize,
    cuda: bool,
    fault: String,
    rss_growth_kib: u64,
}
fn rss() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find(|l| l.starts_with("VmRSS:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}
fn run<B: GpuBackend + Send + 'static>(backend: B, options: Options) -> io::Result<()> {
    let backend_name = backend.query().name;
    let audit = cog_service::audit::install_rotating(
        &options.output.join("audit.jsonl"),
        options.log_bytes,
        options.log_files,
    )?;
    let mut heartbeats = RotatingLog::new(
        &options.output.join("heartbeat.jsonl"),
        options.log_bytes,
        options.log_files,
    )?;
    let service = Service::new(
        backend,
        Limits {
            max_sessions: 2,
            frame_timeout: Duration::from_secs(10),
            session_lifetime: Duration::from_secs(options.seconds + 60),
        },
    )?;
    let mut children = Vec::new();
    let mut servers = Vec::new();
    let mut controls = Vec::new();
    let mut directories = Vec::new();
    let mut readers = Vec::new();
    let (tx, rx) = mpsc::sync_channel(16);
    let mut final_stats = vec![None, None];
    let mut latest = vec![Stats::default(), Stats::default()];
    let started = Instant::now();
    let mut initial_rss = rss();
    let mut peak_rss = initial_rss;
    let mut peak_bytes = 0u64;
    let mut peak_allocations = 0u64;
    let outcome = (|| -> io::Result<u64> {
        for (i, elements) in [32u32, 65536].into_iter().enumerate() {
            let tenant = Tenant {
                id: TenantId(i as u64),
                policy: Policy::allow([
                    Operation::Allocate,
                    Operation::Free,
                    Operation::Read,
                    Operation::Write,
                    Operation::Compute,
                    Operation::Query,
                ]),
                quota: Quota {
                    max_memory_bytes: u64::from(elements) * 12,
                    max_requests: options.seconds * options.rate * 16 + 10000,
                    max_kernel_ns_per_request: 1_000_000,
                    max_compute_elements_per_request: elements,
                },
            };
            let (id, socket) = service.register(tenant)?;
            let input: OwnedFd = socket.try_clone()?.into();
            let output: OwnedFd = socket.into();
            let dir = tempfile::tempdir()?;
            let listener = UnixListener::bind(dir.path().join("socket"))?;
            listener.set_nonblocking(true)?;
            let mut command = Command::new("/usr/bin/bwrap");
            command
                .args([
                    "--unshare-all",
                    "--die-with-parent",
                    "--new-session",
                    "--ro-bind",
                    "/usr",
                    "/usr",
                    "--symlink",
                    "usr/lib",
                    "/lib",
                    "--symlink",
                    "usr/lib64",
                    "/lib64",
                    "--proc",
                    "/proc",
                    "--dev",
                    "/dev",
                    "--tmpfs",
                    "/tmp",
                    "--clearenv",
                    "--cap-drop",
                    "ALL",
                    "--ro-bind",
                ])
                .arg(std::env::current_exe()?)
                .arg("/cog-soak")
                .arg("--bind")
                .arg(dir.path())
                .arg("/control")
                .args(["--chdir", "/tmp", "/cog-soak", "--child"])
                .arg(i.to_string())
                .arg(elements.to_string())
                .arg(options.seconds.to_string())
                .arg(options.rate.to_string())
                .arg(&options.fault)
                .stdin(Stdio::from(input))
                .stdout(Stdio::from(output))
                .stderr(Stdio::null());
            children.push(command.spawn()?);
            let service = service.clone();
            servers.push(thread::spawn(move || service.serve(id)));
            let deadline = Instant::now() + Duration::from_secs(30);
            let (mut control, _) = loop {
                match listener.accept() {
                    Ok(value) => break value,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if children.last_mut().unwrap().try_wait()?.is_some()
                            || Instant::now() >= deadline
                        {
                            return Err(err("client startup failed"));
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => return Err(e),
                }
            };
            control.set_read_timeout(Some(Duration::from_secs(30)))?;
            control.set_write_timeout(Some(Duration::from_secs(10)))?;
            if !matches!(read_frame::<Control>(&mut control)?, Control::Ready) {
                return Err(err("client not ready"));
            }
            controls.push(control);
            directories.push(dir);
        }
        initial_rss = Some(rss().ok_or_else(|| err("RSS observation unavailable"))?);
        let active_start = Instant::now();
        let mut revoked = false;
        for (i, control) in controls.iter_mut().enumerate() {
            write_frame(control, &Control::Go)?;
            let mut control = control.try_clone()?;
            let tx = tx.clone();
            readers.push(thread::spawn(move || loop {
                let event = read_frame::<Control>(&mut control);
                let done = matches!(event, Ok(Control::Finished(_)) | Err(_));
                if tx.send((i, event)).is_err() || done {
                    break;
                }
            }));
        }
        let mut heartbeat = Instant::now();
        let mut last_progress = [Instant::now(); 2];
        while final_stats.iter().any(Option::is_none) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok((i, Ok(Control::Progress(stats)))) => {
                    if stats.tenant != i as u64 || stats.completed < latest[i].completed {
                        return Err(err("invalid progress"));
                    }
                    latest[i] = stats;
                    last_progress[i] = Instant::now();
                }
                Ok((i, Ok(Control::Finished(stats)))) => {
                    if stats.tenant != i as u64
                        || stats.completed == 0
                        || stats.completed < latest[i].completed
                    {
                        return Err(err("invalid completion"));
                    }
                    latest[i] = stats.clone();
                    final_stats[i] = Some(stats);
                }
                Ok((_, Ok(_))) => return Err(err("invalid control phase")),
                Ok((_, Err(e))) => return Err(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(e) => return Err(io::Error::other(e)),
            }
            if options.fault == "revoke"
                && !revoked
                && active_start.elapsed() >= Duration::from_secs(1)
            {
                service.revoke(1)?;
                revoked = true;
            }
            if audit.failures() != 0 {
                return Err(err("audit sink failure"));
            }
            if active_start.elapsed() > Duration::from_secs(options.seconds + 30) {
                return Err(err("run deadline exceeded"));
            }
            for i in 0..2 {
                if final_stats[i].is_none() && last_progress[i].elapsed() > Duration::from_secs(10)
                {
                    return Err(err("client heartbeat stalled"));
                }
            }
            if heartbeat.elapsed() >= Duration::from_secs(1) {
                let snapshot = service.snapshot()?;
                let bytes = snapshot["managed_bytes"]
                    .as_u64()
                    .ok_or_else(|| err("invalid accounting"))?;
                let allocations = snapshot["allocations"]
                    .as_u64()
                    .ok_or_else(|| err("invalid accounting"))?;
                if bytes > 786816 || allocations > 6 || snapshot["healthy"] != true {
                    return Err(err("accounting/health invariant failed"));
                }
                peak_bytes = peak_bytes.max(bytes);
                peak_allocations = peak_allocations.max(allocations);
                let current_rss = Some(rss().ok_or_else(|| err("RSS observation unavailable"))?);
                if let (Some(initial), Some(current)) = (initial_rss, current_rss) {
                    if current > initial.saturating_add(options.rss_growth_kib) {
                        return Err(err("host memory growth budget exceeded"));
                    }
                }
                peak_rss = peak_rss.max(current_rss);
                heartbeats.json(&serde_json::json!({"active_seconds":active_start.elapsed().as_secs_f64(),"snapshot":snapshot,"clients":latest,"rss_kib":current_rss,"audit_records":audit.records(),"audit_rotations":audit.rotations(),"audit_errors":audit.failures()}))?;
                heartbeat = Instant::now();
            }
        }
        let active_seconds = active_start.elapsed().as_secs();
        if active_seconds < options.seconds {
            return Err(err("clients completed before requested interval"));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        for child in &mut children {
            loop {
                match child.try_wait()? {
                    Some(status) if status.success() => break,
                    Some(_) => return Err(err("client failed")),
                    None => {
                        if Instant::now() >= deadline {
                            return Err(err("client exit timeout"));
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }
        for server in servers.drain(..) {
            let report = server.join().map_err(|_| err("server panicked"))??;
            if report.remaining_bytes != 0 || !report.failures.is_empty() {
                return Err(err("allocation cleanup failed"));
            }
        }
        Ok(active_seconds)
    })();
    let shutdown = service.shutdown();
    for control in &controls {
        let _ = control.shutdown(Shutdown::Both);
    }
    drop(rx);
    for child in &mut children {
        if child.try_wait()?.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    for reader in readers {
        let _ = reader.join();
    }
    for server in servers {
        let _ = server.join();
    }
    let clean = shutdown.as_ref().is_ok_and(|reports| {
        reports
            .iter()
            .all(|(_, r)| r.remaining_bytes == 0 && r.failures.is_empty())
    });
    let final_snapshot = service.snapshot()?;
    let finalize = service.finalize();
    let final_accounting =
        final_snapshot["allocations"] == 0 && final_snapshot["managed_bytes"] == 0;
    let success =
        outcome.is_ok() && clean && final_accounting && finalize.is_ok() && audit.failures() == 0;
    let summary = serde_json::json!({"schema":1,"status":if success{"passed"}else{"failed"},"requested_seconds":options.seconds,"active_seconds":outcome.as_ref().ok(),"elapsed_seconds":started.elapsed().as_secs_f64(),"backend":backend_name,"cuda_requested":options.cuda,"fault_injection":options.fault,"rss_growth_budget_kib":options.rss_growth_kib,"rate_per_tenant":options.rate,"clients":final_stats,"initial_rss_kib":initial_rss,"peak_rss_kib":peak_rss,"peak_managed_bytes":peak_bytes,"peak_allocations":peak_allocations,"final_snapshot":final_snapshot,"audit_records":audit.records(),"audit_rotations":audit.rotations(),"audit_errors":audit.failures(),"heartbeat_records":heartbeats.records,"heartbeat_rotations":heartbeats.rotations,"log_limit_bytes":options.log_bytes,"log_files_per_stream":options.log_files,"error":outcome.as_ref().err().map(ToString::to_string),"full_24_hour_interval":success&&options.seconds==86400});
    std::fs::write(
        options.output.join("summary.json"),
        serde_json::to_vec_pretty(&summary).map_err(io::Error::other)?,
    )?;
    println!("{summary}");
    if !success {
        return Err(err("reliability qualification failed; inspect summary"));
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--child") {
        return child(&args[1..]);
    }
    let mut options = Options {
        seconds: 60,
        rate: 20,
        output: PathBuf::new(),
        log_bytes: 1024 * 1024,
        log_files: 3,
        cuda: false,
        fault: "none".into(),
        rss_growth_kib: 64 * 1024,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--seconds" => {
                options.seconds = args
                    .next()
                    .ok_or_else(|| err("missing duration"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            "--rate" => {
                options.rate = args
                    .next()
                    .ok_or_else(|| err("missing rate"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            "--output" => {
                options.output = Path::new(args.next().ok_or_else(|| err("missing output"))?).into()
            }
            "--log-bytes" => {
                options.log_bytes = args
                    .next()
                    .ok_or_else(|| err("missing log size"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            "--log-files" => {
                options.log_files = args
                    .next()
                    .ok_or_else(|| err("missing retention"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            "--cuda" => options.cuda = true,
            "--fault" => options.fault = args.next().ok_or_else(|| err("missing fault"))?.clone(),
            "--rss-growth-kib" => {
                options.rss_growth_kib = args
                    .next()
                    .ok_or_else(|| err("missing RSS budget"))?
                    .parse()
                    .map_err(io::Error::other)?
            }
            _ => return Err(err("unknown option")),
        }
    }
    if !(1..=86400).contains(&options.seconds)
        || !(1..=1000).contains(&options.rate)
        || options.output.as_os_str().is_empty()
    {
        return Err(err(
            "duration 1..86400, rate 1..1000 and fresh --output required",
        ));
    }
    if !["none", "disconnect", "revoke"].contains(&options.fault.as_str())
        || (options.fault == "revoke" && options.seconds < 2)
    {
        return Err(err("invalid fault scenario"));
    }
    #[cfg(not(feature = "cuda"))]
    if options.cuda {
        return Err(err("CUDA feature is not enabled"));
    }
    std::fs::create_dir(&options.output)?;
    #[cfg(feature = "cuda")]
    if options.cuda {
        return run(
            cog_nvidia::NvidiaBackend::new(0, 2 * 1024 * 1024).map_err(io::Error::other)?,
            options,
        );
    }
    run(MockBackend::new(2 * 1024 * 1024), options)
}
