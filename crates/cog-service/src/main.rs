#![forbid(unsafe_code)]

use cog_backend::MockBackend;
use cog_core::{AllocationId, Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_service::{config::Config, Client, ErrorCode, Service};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn tenant(id: u64) -> Tenant {
    Tenant {
        id: TenantId(id),
        policy: Policy::allow([Operation::Allocate, Operation::Read, Operation::Query]),
        quota: Quota {
            max_memory_bytes: 1024,
            max_requests: 16,
            max_kernel_ns_per_request: 1000,
            max_compute_elements_per_request: 1024,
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
    if client.request(Request::Write {
        allocation,
        offset: 0,
        data: vec![5],
    })? != Err(ErrorCode::Policy)
    {
        return Err(io::Error::other("host write policy was bypassed"));
    }
    if client.request(Request::Allocate { bytes: 2049 })? != Err(ErrorCode::Quota) {
        return Err(io::Error::other("host memory quota was bypassed"));
    }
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

fn probe(path: Option<&str>) -> io::Result<()> {
    for path in [
        "/dev/dri/renderD128",
        "/dev/nvidiactl",
        "/dev/nvidia0",
        "/dev/kfd",
    ] {
        if std::fs::File::open(path).is_ok() {
            return Err(io::Error::other("GPU device visible"));
        }
    }
    if let Some(path) = path {
        if std::fs::File::open(path).is_ok() {
            return Err(io::Error::other("host private file visible"));
        }
    }
    let processes = std::fs::read_dir("/proc")?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().parse::<u32>().is_ok())
        .count();
    if processes > 3 {
        return Err(io::Error::other("host or sibling process visible"));
    }
    // Only this session's socket may survive exec (stdin and stdout).
    for entry in std::fs::read_dir("/proc/self/fd")? {
        let entry = entry?;
        let number = entry
            .file_name()
            .to_string_lossy()
            .parse::<u32>()
            .unwrap_or(0);
        if number > 2
            && std::fs::read_link(entry.path())
                .is_ok_and(|p| p.to_string_lossy().starts_with("socket:"))
        {
            return Err(io::Error::other("unintended socket descriptor inherited"));
        }
    }
    Ok(())
}

fn child(mode: &str, path: Option<&str>) -> io::Result<()> {
    probe(path)?;
    match mode {
        "tamper" => {
            let body =
                br#"{"version":2,"sequence":1,"tenant_id":999,"request":{"Allocate":{"bytes":8}}}"#;
            let mut output = io::stdout().lock();
            output.write_all(&(body.len() as u32).to_be_bytes())?;
            output.write_all(body)?;
            output.flush()?;
            if io::stdin().read(&mut [0])? != 0 {
                return Err(io::Error::other("tampering accepted"));
            }
            Ok(())
        }
        "partial" => {
            io::stdout().write_all(&100u32.to_be_bytes())?;
            io::stdout().write_all(b"{")?;
            Ok(())
        }
        "flood" => {
            let mut client = Client::new(io::stdin().lock(), io::stdout().lock());
            let mut denied = false;
            for _ in 0..32 {
                denied |= client.request(Request::Query)? == Err(ErrorCode::Quota);
            }
            if !denied {
                return Err(io::Error::other("request flood did not reach quota"));
            }
            Ok(())
        }
        "demo" => client_demo(),
        "compute" => compute_demo(),
        _ => Err(io::Error::other("unknown client scenario")),
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--client") {
        return child(
            args.get(1).map(String::as_str).unwrap_or("demo"),
            args.get(2).map(String::as_str),
        );
    }
    cog_service::audit::install().map_err(io::Error::other)?;
    let mut config = Config {
        capacity_bytes: 2048,
        frame_timeout_ms: 1000,
        session_lifetime_ms: 10_000,
        tenants: vec![tenant(1), tenant(2)],
    };
    let mut scenario = "demo";
    let mut private_path = None;
    let mut options = args.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--config" => {
                config = Config::load(std::path::Path::new(
                    options
                        .next()
                        .ok_or_else(|| io::Error::other("missing config path"))?,
                ))?
            }
            "--scenario" => {
                scenario = options
                    .next()
                    .ok_or_else(|| io::Error::other("missing scenario"))?
            }
            "--probe-path" => {
                private_path = Some(
                    options
                        .next()
                        .ok_or_else(|| io::Error::other("missing probe path"))?
                        .as_str(),
                )
            }
            _ => return Err(io::Error::other("unknown supervisor option")),
        }
    }
    config.validate()?;
    #[cfg(feature = "cuda")]
    if scenario == "compute" {
        let backend =
            cog_nvidia::NvidiaBackend::new(0, config.capacity_bytes).map_err(io::Error::other)?;
        return supervise(backend, config, scenario, private_path);
    }
    supervise(
        MockBackend::new(config.capacity_bytes),
        config,
        scenario,
        private_path,
    )
}

fn supervise<B: cog_backend::GpuBackend + Send + 'static>(
    backend: B,
    config: Config,
    scenario: &str,
    private_path: Option<&str>,
) -> io::Result<()> {
    let service = Service::new(backend, config.limits())?;
    let mut children = Vec::new();
    let mut workers = Vec::new();
    let result = (|| -> io::Result<usize> {
        for tenant in config.tenants {
            let (id, client) = service.register(tenant)?;
            let input: OwnedFd = client.try_clone()?.into();
            let output: OwnedFd = client.into();
            let executable = std::env::current_exe()?;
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
                .arg(executable)
                .arg("/cog-client")
                .args(["--chdir", "/tmp", "/cog-client", "--client", scenario]);
            if let Some(path) = private_path {
                command.arg(path);
            }
            children.push(
                command
                    .stdin(Stdio::from(input))
                    .stdout(Stdio::from(output))
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let service = service.clone();
            workers.push(thread::spawn(move || service.serve(id)));
        }
        let deadline = Instant::now() + Duration::from_millis(config.session_lifetime_ms + 2000);
        loop {
            let mut finished = true;
            for child in &mut children {
                match child.try_wait()? {
                    Some(status) if !status.success() => {
                        return Err(io::Error::other("sandboxed client failed"))
                    }
                    None => finished = false,
                    _ => {}
                }
            }
            if finished {
                break;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("client lifetime exceeded"));
            }
            thread::sleep(Duration::from_millis(5));
        }
        let mut released = 0;
        for worker in workers.drain(..) {
            let report = worker
                .join()
                .map_err(|_| io::Error::other("session worker panicked"))??;
            if !report.failures.is_empty() || report.remaining_bytes != 0 {
                return Err(io::Error::other("cleanup incomplete"));
            }
            released += report.released_allocations;
        }
        Ok(released)
    })();
    // Every error path revokes sessions, wakes readers and reaps all children.
    let reports = service.shutdown()?;
    for child in &mut children {
        if child.try_wait()?.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    for worker in workers {
        let _ = worker.join();
    }
    service.finalize()?;
    if reports
        .iter()
        .any(|(_, report)| !report.failures.is_empty())
    {
        return Err(io::Error::other("shutdown cleanup incomplete"));
    }
    let released = result?;
    println!("two-process service demo passed; cleaned {released} allocations; sandbox={scenario}");
    Ok(())
}

fn compute_demo() -> io::Result<()> {
    let mut client = Client::new(io::stdin().lock(), io::stdout().lock());
    let mut handles = Vec::new();
    for _ in 0..3 {
        match client.request(Request::Allocate { bytes: 16 })? {
            Ok(Response::Allocated { allocation }) => handles.push(allocation),
            _ => return Err(io::Error::other("allocation failed")),
        }
    }
    let data: Vec<_> = [1u32, u32::MAX, 4, 7]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    for allocation in &handles[..2] {
        if client
            .request(Request::Write {
                allocation: *allocation,
                offset: 0,
                data: data.clone(),
            })?
            .is_err()
        {
            return Err(io::Error::other("write failed"));
        }
    }
    if !matches!(
        client.request(Request::VectorAdd {
            left: handles[0],
            right: handles[1],
            output: handles[2],
            elements: 4
        })?,
        Ok(Response::Computed { elements: 4, .. })
    ) {
        return Err(io::Error::other("compute failed"));
    }
    let expected: Vec<_> = [2u32, u32::MAX - 1, 8, 14]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    if client.request(Request::Read {
        allocation: handles[2],
        offset: 0,
        len: 16,
    })? != Ok(Response::Data { bytes: expected })
    {
        return Err(io::Error::other("GPU result mismatch"));
    }
    if client.request(Request::Allocate { bytes: u64::MAX })? != Err(ErrorCode::Quota) {
        return Err(io::Error::other("quota bypass"));
    }
    if client.request(Request::Read {
        allocation: AllocationId(u64::MAX),
        offset: 0,
        len: 4,
    })? != Err(ErrorCode::Access)
    {
        return Err(io::Error::other("foreign handle accepted"));
    }
    Ok(())
}
