//! Sandboxed client benchmark. Control socket is isolated per child and never
//! changes the tenant protocol. Setup, start, finish, and verify are explicit.
use super::*;
use cog_service::{read_frame, write_frame};
use serde::{Deserialize, Serialize};
use std::{
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    process::{Command, Stdio},
};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
enum Control {
    Ready,
    Go,
    Done,
    Verify,
}
fn expect(socket: &mut UnixStream, wanted: Control) -> io::Result<()> {
    let actual: Control = read_frame(socket)?;
    if actual != wanted {
        return Err(error("unexpected control phase"));
    }
    Ok(())
}
fn bounded(socket: &UnixStream) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    socket.set_write_timeout(Some(Duration::from_secs(30)))
}
pub(super) fn child(args: &[String]) -> io::Result<()> {
    if args.len() != 3 {
        return Err(error("invalid process arguments"));
    }
    let elements: u32 = args[0].parse().map_err(io::Error::other)?;
    let samples: usize = args[1].parse().map_err(io::Error::other)?;
    let warmup: usize = args[2].parse().map_err(io::Error::other)?;
    if ![32, 65536].contains(&elements) || !(1..=4096).contains(&samples) || warmup > 1000 {
        return Err(error("invalid process workload"));
    }
    for path in [
        "/dev/nvidia0",
        "/dev/nvidiactl",
        "/dev/dri/renderD128",
        "/dev/kfd",
    ] {
        if std::fs::File::open(path).is_ok() {
            return Err(error("GPU visible in client sandbox"));
        }
    }
    for fd in std::fs::read_dir("/proc/self/fd")? {
        let fd = fd?;
        if fd.file_name().to_string_lossy().parse::<u32>().unwrap_or(0) > 2
            && std::fs::read_link(fd.path())
                .is_ok_and(|p| p.to_string_lossy().starts_with("socket:"))
        {
            return Err(error("unintended socket inherited"));
        }
    }
    let mut control = UnixStream::connect("/control/socket")?;
    bounded(&control)?;
    let mut client = Client::new(io::stdin().lock(), io::stdout().lock());
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(allocated(rpc(
            &mut client,
            Request::Allocate {
                bytes: u64::from(elements) * 4,
            },
        )?)?);
    }
    for (id, value) in [(ids[0], 1), (ids[1], 2)] {
        for (index, chunk) in words(elements, value).chunks(4096).enumerate() {
            rpc(
                &mut client,
                Request::Write {
                    allocation: id,
                    offset: (index * 4096) as u64,
                    data: chunk.to_vec(),
                },
            )?;
        }
    }
    let job = Request::VectorAdd {
        left: ids[0],
        right: ids[1],
        output: ids[2],
        elements,
    };
    for _ in 0..warmup {
        rpc(&mut client, job.clone())?;
    }
    let mut samples_ns = Vec::with_capacity(samples);
    write_frame(&mut control, &Control::Ready)?;
    expect(&mut control, Control::Go)?;
    for _ in 0..samples {
        let start = Instant::now();
        if !matches!(rpc(&mut client,job.clone())?,Response::Computed{elements:n,..} if n==elements)
        {
            return Err(error("compute response mismatch"));
        }
        samples_ns.push(ns(start));
    }
    write_frame(&mut control, &Control::Done)?;
    expect(&mut control, Control::Verify)?;
    for offset in (0..u64::from(elements) * 4).step_by(4096) {
        match rpc(
            &mut client,
            Request::Read {
                allocation: ids[2],
                offset,
                len: (u64::from(elements) * 4 - offset).min(4096),
            },
        )? {
            Response::Data { bytes } => check(&bytes)?,
            _ => return Err(error("readback failed")),
        }
    }
    write_frame(&mut control, &samples_ns)?;
    Ok(())
}

pub(super) fn measure<B: GpuBackend + Send + 'static>(
    backend: B,
    sizes: &[u32],
    warmup: usize,
    samples: usize,
    repeat: usize,
    settings: ProfileSettings,
) -> io::Result<Report> {
    let name = backend.query().name;
    let service = Service::new(
        backend,
        Limits {
            session_lifetime: Duration::from_secs(300),
            ..Limits::default()
        },
    )?;
    let mut children = Vec::new();
    let mut servers = Vec::new();
    let mut controls = Vec::new();
    let mut directories = Vec::new();
    let outcome = (|| -> io::Result<(Vec<TenantResult>, u64)> {
        for (i, &elements) in sizes.iter().enumerate() {
            let directory = tempfile::tempdir()?;
            let listener = UnixListener::bind(directory.path().join("socket"))?;
            listener.set_nonblocking(true)?;
            let (id, socket) = service.register(tenant(i, elements, warmup + samples))?;
            let input: OwnedFd = socket.try_clone()?.into();
            let output: OwnedFd = socket.into();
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
                .arg("/cog-measure")
                .arg("--bind")
                .arg(directory.path())
                .arg("/control")
                .args(["--chdir", "/tmp", "/cog-measure", "--process-child"])
                .arg(elements.to_string())
                .arg(samples.to_string())
                .arg(warmup.to_string())
                .stdin(Stdio::from(input))
                .stdout(Stdio::from(output))
                .stderr(Stdio::null());
            children.push(command.spawn()?);
            let service = service.clone();
            servers.push(thread::spawn(move || service.serve(id)));
            let deadline = Instant::now() + Duration::from_secs(30);
            let (control, _) = loop {
                match listener.accept() {
                    Ok(value) => break value,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if children.last_mut().unwrap().try_wait()?.is_some()
                            || Instant::now() >= deadline
                        {
                            return Err(error("sandbox child startup failed"));
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => return Err(e),
                }
            };
            bounded(&control)?;
            controls.push(control);
            directories.push(directory);
        }
        for control in &mut controls {
            expect(control, Control::Ready)?;
        }
        let start = Instant::now();
        for control in &mut controls {
            write_frame(control, &Control::Go)?;
        }
        // Read finish markers concurrently; completion does not include readback
        // or large sample reports. Host wall time includes bounded control IO.
        let mut finishes = Vec::new();
        for control in &controls {
            let mut control = control.try_clone()?;
            finishes.push(thread::spawn(move || {
                expect(&mut control, Control::Done)?;
                Ok::<_, io::Error>(ns(start))
            }));
        }
        let mut elapsed = 0;
        for finish in finishes {
            elapsed = elapsed.max(finish.join().map_err(|_| error("control reader panic"))??);
        }
        for control in &mut controls {
            write_frame(control, &Control::Verify)?;
        }
        let mut results = Vec::new();
        for (i, control) in controls.iter_mut().enumerate() {
            let values: Vec<u64> = read_frame(control)?;
            if values.len() != samples {
                return Err(error("incomplete process measurements"));
            }
            results.push(result(i, sizes[i], values));
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        for child in &mut children {
            loop {
                match child.try_wait()? {
                    Some(status) if status.success() => break,
                    Some(_) => return Err(error("sandboxed measurement failed")),
                    None => {
                        if Instant::now() >= deadline {
                            return Err(error("child exit timeout"));
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }
        for server in servers.drain(..) {
            let report = server.join().map_err(|_| error("server panic"))??;
            if report.remaining_bytes != 0 || !report.failures.is_empty() {
                return Err(error("process cleanup failed"));
            }
        }
        Ok((results, elapsed))
    })();
    let shutdown = service.shutdown();
    for control in &controls {
        let _ = control.shutdown(Shutdown::Both);
    }
    for child in &mut children {
        if child.try_wait()?.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    for server in servers {
        let _ = server.join();
    }
    let reports = shutdown?;
    service.finalize()?;
    if reports.iter().any(|(_, r)| !r.failures.is_empty()) {
        return Err(error("shutdown cleanup failed"));
    }
    let (tenants, elapsed) = outcome?;
    Ok(Report {
        schema: 2,
        backend: name,
        mode: "unix_socket_processes",
        repeat,
        warmup,
        samples_per_tenant: samples,
        wall_ns: elapsed,
        jobs_per_second: (samples * sizes.len()) as f64 * 1e9 / elapsed.max(1) as f64,
        tenants,
        cleanup_ok: true,
        audit_subscriber: if settings.audit {
            "json_stderr"
        } else {
            "none"
        },
        profiled: false,
        profile_order: "off_first",
        pair_order: "direct_first",
        profiles: Vec::new(),
    })
}
