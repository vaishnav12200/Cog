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
        },
    }
}

#[test]
fn two_real_child_processes_use_bound_sessions() {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_cog-service"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("service demo exceeded 10-second deadline");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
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
        br#"{"version":1,"sequence":1,"tenant_id":2,"request":"Query"}"#.to_vec(),
        br#"{"version":1,"sequence":1,"request":{"Allocate":{"bytes":8,"policy":{}}}}"#.to_vec(),
        br#"{"version":2,"sequence":1,"request":"Query"}"#.to_vec(),
        br#"{"version":1,"sequence":2,"request":"Query"}"#.to_vec(),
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
