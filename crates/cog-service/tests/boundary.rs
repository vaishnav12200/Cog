use cog_backend::MockBackend;
use cog_core::{Operation, Policy, Quota, Request, Response, Tenant, TenantId};
use cog_service::{
    read_frame, write_frame, Client, Command, ErrorCode, Limits, Reply, Service, SessionState,
    MAX_FRAME_BYTES, VERSION,
};
use std::io::{Read, Write};
use std::thread;
use std::time::Duration;

fn tenant() -> Tenant {
    Tenant {
        id: TenantId(1),
        policy: Policy::allow([Operation::Allocate, Operation::Query, Operation::Read]),
        quota: Quota {
            max_memory_bytes: 8,
            max_requests: 3,
            max_kernel_ns_per_request: 1,
            max_compute_elements_per_request: 1024,
        },
    }
}

#[test]
fn two_real_child_processes_use_bound_sessions() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_cog-service"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("cleaned 2 allocations"));
}

#[test]
fn host_quotas_and_disconnect_cleanup() {
    let service = Service::new(MockBackend::new(16), Limits::default()).unwrap();
    let (id, socket) = service.register(tenant()).unwrap();
    let worker = {
        let service = service.clone();
        thread::spawn(move || service.serve(id).unwrap())
    };
    let mut client = Client::new(socket.try_clone().unwrap(), socket);
    assert!(matches!(
        client.request(Request::Allocate { bytes: 8 }).unwrap(),
        Ok(Response::Allocated { .. })
    ));
    assert_eq!(
        client.request(Request::Allocate { bytes: 1 }).unwrap(),
        Err(ErrorCode::Quota)
    );
    assert!(client.request(Request::Query).unwrap().is_ok());
    assert_eq!(
        client.request(Request::Query).unwrap(),
        Err(ErrorCode::Quota)
    );
    drop(client);
    let report = worker.join().unwrap();
    assert_eq!(report.released_allocations, 1);
    assert_eq!(report.remaining_bytes, 0);
    assert_eq!(service.state(id).unwrap(), SessionState::Closed);
    assert!(service.register(tenant()).is_err());
}

#[test]
fn unknown_revoked_and_duplicate_workers_are_rejected() {
    let service = Service::new(MockBackend::new(16), Limits::default()).unwrap();
    assert!(service.serve(999).is_err());
    assert!(service.revoke(999).is_err());
    let (id, mut socket) = service.register(tenant()).unwrap();
    let worker = {
        let service = service.clone();
        thread::spawn(move || service.serve(id).unwrap())
    };
    write_frame(
        &mut socket,
        &Command {
            version: VERSION,
            sequence: 1,
            request: Request::Query,
        },
    )
    .unwrap();
    let reply: Reply = read_frame(&mut socket).unwrap();
    assert!(reply.result.is_ok());
    assert!(service.serve(id).is_err());
    service.revoke(id).unwrap();
    assert!(worker.join().unwrap().failures.is_empty());
    assert_eq!(service.state(id).unwrap(), SessionState::Revoked);
    assert!(service.serve(id).is_err());
    assert_eq!(socket.read(&mut [0]).unwrap(), 0);
}

#[test]
fn malformed_identity_fields_oversized_and_replayed_frames_close_session() {
    let frames = [
        br#"{"version":2,"sequence":1,"tenant_id":2,"request":"Query"}"#.to_vec(),
        br#"{"version":2,"sequence":1,"request":{"Allocate":{"bytes":8,"policy":{}}}}"#.to_vec(),
        br#"{"version":3,"sequence":1,"request":"Query"}"#.to_vec(),
        br#"{"version":2,"sequence":2,"request":"Query"}"#.to_vec(),
    ];
    for body in frames {
        let service = Service::new(MockBackend::new(16), Limits::default()).unwrap();
        let (id, mut socket) = service.register(tenant()).unwrap();
        socket
            .write_all(&(body.len() as u32).to_be_bytes())
            .unwrap();
        socket.write_all(&body).unwrap();
        let report = service.serve(id).unwrap();
        assert_eq!(report.released_allocations, 0);
        assert_eq!(service.state(id).unwrap(), SessionState::Closed);
    }
    let mut header = ((MAX_FRAME_BYTES + 1) as u32)
        .to_be_bytes()
        .as_slice()
        .to_vec();
    assert!(read_frame::<Command>(&mut header.as_slice()).is_err());
    header.clear();
}

#[test]
fn session_capacity_idle_timeout_and_expiry_are_bounded() {
    let limits = Limits {
        max_sessions: 1,
        frame_timeout: Duration::from_millis(20),
        session_lifetime: Duration::from_millis(20),
    };
    let service = Service::new(MockBackend::new(16), limits).unwrap();
    let (id, _socket) = service.register(tenant()).unwrap();
    let mut second = tenant();
    second.id = TenantId(2);
    assert!(service.register(second).is_err());
    assert!(service.serve(id).unwrap().failures.is_empty());
    assert_eq!(service.state(id).unwrap(), SessionState::Closed);
}

#[test]
fn sandboxed_hostile_clients_and_host_file_denial() {
    let private = tempfile::NamedTempFile::new().unwrap();
    for scenario in ["demo", "tamper", "partial", "flood"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_cog-service"))
            .args([
                "--scenario",
                scenario,
                "--probe-path",
                private.path().to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "scenario {scenario}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let events: Vec<serde_json::Value> = output
            .stderr
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert!(!events.is_empty());
        if scenario == "demo" || scenario == "flood" {
            assert!(events.iter().any(|event| event.get("session").is_some()
                && event.get("tenant").is_some()
                && event.get("sequence").is_some()
                && event.get("decision").is_some()
                && event.get("duration_ns").is_some()
                && event.get("error_category").is_some()));
        }
    }
}

#[test]
fn service_cleanup_failures_are_retained_and_shutdown_retries() {
    use cog_backend::test_support::{Call, FaultBackend};
    let (backend, control) = FaultBackend::new(16);
    let service = Service::new(backend, Limits::default()).unwrap();
    let (id, mut socket) = service.register(tenant()).unwrap();
    write_frame(
        &mut socket,
        &Command {
            version: VERSION,
            sequence: 1,
            request: Request::Allocate { bytes: 8 },
        },
    )
    .unwrap();
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    // First scrub is allocation initialization; fail the cleanup free instead.
    control.fail_next(Call::Free, None);
    let report = service.serve(id).unwrap();
    assert_eq!(report.remaining_bytes, 8);
    assert_eq!(report.failures.len(), 1);
    control.fail_next(Call::Scrub, None);
    let reports = service.shutdown().unwrap();
    assert_eq!(reports[0].1.remaining_bytes, 8);
    assert!(service.register(tenant()).is_err());
    assert_eq!(service.shutdown().unwrap()[0].1.remaining_bytes, 0);
    assert!(service.serve(id).is_err());
}

#[test]
fn unknown_revoked_and_expired_sessions_never_dispatch() {
    use cog_backend::test_support::FaultBackend;
    let (backend, control) = FaultBackend::new(16);
    let service = Service::new(
        backend,
        Limits {
            session_lifetime: Duration::from_millis(1),
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(service.serve(999).is_err());
    let (id, mut socket) = service.register(tenant()).unwrap();
    write_frame(
        &mut socket,
        &Command {
            version: VERSION,
            sequence: 1,
            request: Request::Allocate { bytes: 8 },
        },
    )
    .unwrap();
    thread::sleep(Duration::from_millis(10));
    service.serve(id).unwrap();
    service.revoke(id).unwrap();
    assert!(service.serve(id).is_err());
    assert!(control.events().is_empty());
}

#[test]
fn host_config_is_bounded_and_shutdown_prevents_registration() {
    use cog_service::config::Config;
    let config = Config::load(std::path::Path::new("../../config/mock-service.json")).unwrap();
    assert_eq!(config.tenants.len(), 2);
    let mut duplicate = config;
    duplicate.tenants.push(duplicate.tenants[0].clone());
    assert!(duplicate.validate().is_err());
    let service = Service::new(MockBackend::new(16), Limits::default()).unwrap();
    service.shutdown().unwrap();
    assert!(service.register(tenant()).is_err());
}

#[test]
fn replayed_allocation_does_not_dispatch_twice() {
    use cog_backend::test_support::{Call, FaultBackend};
    let (backend, control) = FaultBackend::new(16);
    let service = Service::new(backend, Limits::default()).unwrap();
    let (id, mut socket) = service.register(tenant()).unwrap();
    for _ in 0..2 {
        write_frame(
            &mut socket,
            &Command {
                version: VERSION,
                sequence: 1,
                request: Request::Allocate { bytes: 8 },
            },
        )
        .unwrap();
    }
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(service.serve(id).unwrap().released_allocations, 1);
    assert_eq!(
        control
            .events()
            .iter()
            .filter(|e| e.operation == Call::Allocate)
            .count(),
        1
    );
}

#[test]
fn incomplete_frame_times_out_without_waiting_for_disconnect() {
    let service = Service::new(
        MockBackend::new(16),
        Limits {
            frame_timeout: Duration::from_millis(10),
            ..Limits::default()
        },
    )
    .unwrap();
    let (id, mut socket) = service.register(tenant()).unwrap();
    socket.write_all(&20u32.to_be_bytes()).unwrap();
    socket.write_all(b"{").unwrap();
    // Peer remains alive; only the absolute frame deadline can end this read.
    service.serve(id).unwrap();
    assert_eq!(service.state(id).unwrap(), SessionState::Closed);
    assert_eq!(socket.read(&mut [0]).unwrap(), 0);
}

#[test]
fn profiled_dispatch_captures_backend_hold_and_keeps_sessions_serial() {
    use cog_backend::{BackendError, BackendInfo, GpuBackend};
    use cog_service::profile::Capture;
    use std::sync::mpsc;
    struct Blocking {
        inner: MockBackend,
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        first: bool,
    }
    impl GpuBackend for Blocking {
        fn alloc(&mut self, t: TenantId, n: u64) -> Result<cog_core::AllocationId, BackendError> {
            self.inner.alloc(t, n)
        }
        fn scrub(&mut self, t: TenantId, a: cog_core::AllocationId) -> Result<(), BackendError> {
            self.inner.scrub(t, a)
        }
        fn free(&mut self, t: TenantId, a: cog_core::AllocationId) -> Result<(), BackendError> {
            self.inner.free(t, a)
        }
        fn read(
            &self,
            t: TenantId,
            a: cog_core::AllocationId,
            o: u64,
            n: u64,
        ) -> Result<Vec<u8>, BackendError> {
            self.inner.read(t, a, o, n)
        }
        fn write(
            &mut self,
            t: TenantId,
            a: cog_core::AllocationId,
            o: u64,
            d: &[u8],
        ) -> Result<(), BackendError> {
            self.inner.write(t, a, o, d)
        }
        fn query(&self) -> BackendInfo {
            self.inner.query()
        }
        fn launch(&mut self, t: TenantId, n: u64) -> Result<(), BackendError> {
            if self.first {
                self.first = false;
                self.entered.send(()).unwrap();
                self.release.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            self.inner.launch(t, n)
        }
    }
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let service = Service::new(
        Blocking {
            inner: MockBackend::new(16),
            entered: entered_tx,
            release: release_rx,
            first: true,
        },
        Limits::default(),
    )
    .unwrap();
    let mut workers = Vec::new();
    let mut peers = Vec::new();
    let origin = std::time::Instant::now();
    for i in 1..=2 {
        let mut t = tenant();
        t.id = TenantId(i);
        t.policy.allowed_operations.insert(Operation::Launch);
        let (id, socket) = service.register(t).unwrap();
        peers.push(socket);
        let service = service.clone();
        workers.push(thread::spawn(move || {
            let mut capture = Capture::new(origin, 1, 1, 1, 1).unwrap();
            let report = service.serve_profiled(id, &mut capture).unwrap();
            assert_eq!(report.remaining_bytes, 0);
            capture
        }));
    }
    write_frame(
        &mut peers[0],
        &Command {
            version: VERSION,
            sequence: 1,
            request: Request::Launch { work_ns: 1 },
        },
    )
    .unwrap();
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    write_frame(
        &mut peers[1],
        &Command {
            version: VERSION,
            sequence: 1,
            request: Request::Launch { work_ns: 1 },
        },
    )
    .unwrap();
    release_tx.send(()).unwrap();
    for peer in &mut peers {
        let reply: Reply = read_frame(peer).unwrap();
        assert_eq!(reply.result, Ok(Response::Launched { elapsed_ns: 1 }));
    }
    drop(peers);
    let captures: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    let first = &captures[0].records()[0];
    let second = &captures[1].records()[0];
    assert!(first.lock_hold_ns >= first.gateway_ns);
    assert!(second.lock_acquired_ns >= first.lock_acquired_ns + first.gateway_ns);
    assert!(first.finished_ns >= first.decoded_ns);
    assert!(second.finished_ns >= second.decoded_ns);
    service.shutdown().unwrap();
    service.finalize().unwrap();
}
