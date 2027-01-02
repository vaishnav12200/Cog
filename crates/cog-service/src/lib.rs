#![forbid(unsafe_code)]
//! Initial local service boundary. Connections are capabilities assigned by a
//! trusted supervisor, never authenticated by tenant-supplied identifiers.

pub mod audit;
pub mod config;
pub mod profile;
pub mod rotating_log;

use cog_backend::GpuBackend;
use cog_core::{CogError, Request, Response, Tenant};
use cog_gateway::Gateway;
use cog_mem::CleanupReport;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Wire protocol version.
pub const VERSION: u32 = 2;
/// Hard frame ceiling, checked before allocating a body buffer.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
/// Maximum bytes returned by one read request.
pub const MAX_READ_BYTES: u64 = 4096;

/// Strict request envelope. No tenant identity or policy exists on the wire.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub version: u32,
    pub sequence: u64,
    pub request: Request,
}

/// Stable error categories; internal backend diagnostics stay on the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ErrorCode {
    Protocol,
    Session,
    Policy,
    Quota,
    Access,
    Invalid,
    Backend,
}

/// Reply corresponding to one strictly increasing request sequence.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub version: u32,
    pub sequence: u64,
    pub result: Result<Response, ErrorCode>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid COG frame")
}

/// Read a length-prefixed JSON frame, rejecting oversized input before allocation.
pub fn read_frame<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    read_frame_timed(reader, None)
}
fn read_frame_timed<T: DeserializeOwned>(
    reader: &mut impl Read,
    mut timing: Option<&mut profile::FrameTiming>,
) -> io::Result<T> {
    let start = timing.as_ref().map(|_| Instant::now());
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(invalid());
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    if let Some(t) = timing.as_deref_mut() {
        t.io_ns = profile::ns(start.unwrap());
    }
    let decode = timing.as_ref().map(|_| Instant::now());
    let result = serde_json::from_slice(&body).map_err(|_| invalid());
    if let Some(t) = timing {
        t.codec_ns = profile::ns(decode.unwrap());
    }
    result
}

/// Write a bounded length-prefixed JSON frame.
pub fn write_frame<T: Serialize>(writer: &mut impl Write, value: &T) -> io::Result<()> {
    write_frame_timed(writer, value, None)
}
fn write_frame_timed<T: Serialize>(
    writer: &mut impl Write,
    value: &T,
    mut timing: Option<&mut profile::FrameTiming>,
) -> io::Result<()> {
    let start = timing.as_ref().map(|_| Instant::now());
    let body = serde_json::to_vec(value).map_err(|_| invalid())?;
    if let Some(t) = timing.as_deref_mut() {
        t.codec_ns = profile::ns(start.unwrap());
    }
    let writing = timing.as_ref().map(|_| Instant::now());
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err(invalid());
    }
    #[cfg(feature = "coalesced-frames")]
    {
        let mut frame = Vec::with_capacity(body.len() + 4);
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(&body);
        writer.write_all(&frame)?;
    }
    #[cfg(not(feature = "coalesced-frames"))]
    {
        writer.write_all(&(body.len() as u32).to_be_bytes())?;
        writer.write_all(&body)?;
    }
    writer.flush()?;
    if let Some(t) = timing {
        t.io_ns = profile::ns(writing.unwrap());
    }
    Ok(())
}

/// Sequential client: one outstanding request per connection.
pub struct Client<R, W> {
    reader: R,
    writer: W,
    sequence: u64,
}

impl<R: Read, W: Write> Client<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            sequence: 0,
        }
    }

    pub fn request(&mut self, request: Request) -> io::Result<Result<Response, ErrorCode>> {
        self.request_inner(request, None)
    }
    /// Profile a single request locally, without altering its wire bytes.
    pub fn request_profiled(
        &mut self,
        request: Request,
        origin: Instant,
        session: u64,
        tenant: u64,
    ) -> io::Result<(Result<Response, ErrorCode>, profile::Record)> {
        let mut record = profile::Record {
            operation: Some(request.operation()),
            role: "client",
            session,
            tenant,
            started_ns: profile::ns(origin),
            ..profile::Record::default()
        };
        let start = Instant::now();
        let result = self.request_inner(request, Some(&mut record))?;
        record.round_trip_ns = profile::ns(start);
        record.finished_ns = profile::ns(origin);
        Ok((result, record))
    }
    fn request_inner(
        &mut self,
        request: Request,
        mut record: Option<&mut profile::Record>,
    ) -> io::Result<Result<Response, ErrorCode>> {
        self.sequence = self.sequence.checked_add(1).ok_or_else(invalid)?;
        if let Some(r) = record.as_deref_mut() {
            r.sequence = self.sequence;
        }
        write_frame_timed(
            &mut self.writer,
            &Command {
                version: VERSION,
                sequence: self.sequence,
                request,
            },
            record.as_deref_mut().map(|r| &mut r.write),
        )?;
        let reply: Reply = read_frame_timed(&mut self.reader, record.map(|r| &mut r.read))?;
        if reply.version != VERSION || reply.sequence != self.sequence {
            return Err(invalid());
        }
        Ok(reply.result)
    }
}

/// Service limits are supplied by the trusted host, never by clients.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Lifetime registrations, including closed sessions, bounding registry size.
    pub max_sessions: usize,
    /// Absolute time budget for each complete inbound frame or outbound reply.
    pub frame_timeout: Duration,
    /// Absolute lifetime of a session, not extended by activity.
    pub session_lifetime: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_sessions: 16,
            frame_timeout: Duration::from_secs(5),
            session_lifetime: Duration::from_secs(300),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionState {
    Active,
    Revoked,
    Closing,
    Closed,
}

struct Session {
    tenant: Tenant,
    state: SessionState,
    expires: Instant,
    shutdown: UnixStream,
    worker_started: bool,
}

struct Inner<B> {
    gateway: Gateway<B>,
    sessions: BTreeMap<u64, Session>,
    limits: Limits,
    accepting: bool,
}

/// One bounded dispatcher shared by all session workers. No userspace work queue.
/// This initial implementation supports only backends that return promptly.
pub struct Service<B>(Arc<Mutex<Inner<B>>>);

impl<B> Clone for Service<B> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<B: GpuBackend> Service<B> {
    pub fn new(backend: B, limits: Limits) -> io::Result<Self> {
        if limits.max_sessions == 0
            || limits.frame_timeout.is_zero()
            || limits.session_lifetime.is_zero()
        {
            return Err(invalid());
        }
        Ok(Self(Arc::new(Mutex::new(Inner {
            gateway: Gateway::new(backend),
            sessions: BTreeMap::new(),
            limits,
            accepting: true,
        }))))
    }

    /// Trusted host observation without accepting a tenant operation.
    pub fn snapshot(&self) -> io::Result<serde_json::Value> {
        let inner = self.0.lock().map_err(|_| invalid())?;
        let (info, allocations) = inner.gateway.snapshot();
        let requests:Vec<_>=inner.sessions.values().map(|s|serde_json::json!({"tenant":s.tenant.id.0,"attempts":inner.gateway.request_count(s.tenant.id)})).collect();
        Ok(
            serde_json::json!({"healthy":inner.gateway.is_healthy(),"managed_bytes":info.allocated_memory_bytes,"allocations":allocations,"sessions":inner.sessions.len(),"requests":requests}),
        )
    }

    /// Stop registration, revoke every session, and return every cleanup result.
    /// Safe to repeat to retry quarantined resources. No restart replays work.
    pub fn shutdown(&self) -> io::Result<Vec<(u64, CleanupReport)>> {
        let mut inner = self.0.lock().map_err(|_| invalid())?;
        inner.accepting = false;
        let targets: Vec<_> = inner
            .sessions
            .iter_mut()
            .map(|(id, session)| {
                session.state = SessionState::Revoked;
                let _ = session.shutdown.shutdown(Shutdown::Both);
                (*id, session.tenant.id)
            })
            .collect();
        let mut reports = Vec::new();
        for (id, tenant) in targets {
            let report = inner.gateway.cleanup_tenant(tenant);
            tracing::info!(
                session = id,
                tenant = tenant.0,
                remaining_bytes = report.remaining_bytes,
                failed_allocations = report.failures.len(),
                "shutdown cleanup"
            );
            reports.push((id, report));
        }
        Ok(reports)
    }

    /// Explicitly finalize the device after shutdown has revoked every session.
    pub fn finalize(&self) -> io::Result<()> {
        let mut inner = self.0.lock().map_err(|_| invalid())?;
        if inner.accepting {
            return Err(invalid());
        }
        inner.gateway.close_backend().map_err(io::Error::other)
    }

    /// Bind a dedicated socket to a host-owned tenant. The returned client end
    /// must be passed only to that workload. There is no public listening socket.
    pub fn register(&self, tenant: Tenant) -> io::Result<(u64, UnixStream)> {
        let mut inner = self.0.lock().map_err(|_| invalid())?;
        if !inner.gateway.is_healthy()
            || !inner.accepting
            || inner.sessions.len() >= inner.limits.max_sessions
            || inner.sessions.values().any(|s| s.tenant.id == tenant.id)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "session registration denied",
            ));
        }
        let expires = Instant::now()
            .checked_add(inner.limits.session_lifetime)
            .ok_or_else(invalid)?;
        let (server, client) = UnixStream::pair()?;
        let id = u64::try_from(inner.sessions.len()).map_err(|_| invalid())? + 1;
        inner.sessions.insert(
            id,
            Session {
                tenant,
                state: SessionState::Active,
                expires,
                shutdown: server,
                worker_started: false,
            },
        );
        Ok((id, client))
    }

    pub fn state(&self, id: u64) -> io::Result<SessionState> {
        self.0
            .lock()
            .map_err(|_| invalid())?
            .sessions
            .get(&id)
            .map(|s| s.state)
            .ok_or_else(invalid)
    }

    /// Revoke before cleanup and wake blocked socket IO. Repeated calls retry
    /// any failed allocation cleanup without reopening the tenant.
    pub fn revoke(&self, id: u64) -> io::Result<CleanupReport> {
        let mut inner = self.0.lock().map_err(|_| invalid())?;
        let session = inner.sessions.get_mut(&id).ok_or_else(invalid)?;
        session.state = SessionState::Revoked;
        let _ = session.shutdown.shutdown(Shutdown::Both);
        let tenant = session.tenant.id;
        let report = inner.gateway.cleanup_tenant(tenant);
        tracing::info!(
            session = id,
            tenant = tenant.0,
            remaining_bytes = report.remaining_bytes,
            failed_allocations = report.failures.len(),
            "session revoked and cleaned"
        );
        Ok(report)
    }

    /// Serve a host-selected session until EOF, timeout, revocation or malformed
    /// input. Call once per session; workers never accept IDs from payloads.
    pub fn serve(&self, id: u64) -> io::Result<CleanupReport> {
        self.serve_inner(id, None)
    }
    /// Capture host timings for a bounded range of request sequences.
    pub fn serve_profiled(
        &self,
        id: u64,
        capture: &mut profile::Capture,
    ) -> io::Result<CleanupReport> {
        self.serve_inner(id, Some(capture))
    }
    fn serve_inner(
        &self,
        id: u64,
        mut capture: Option<&mut profile::Capture>,
    ) -> io::Result<CleanupReport> {
        let (mut stream, expires, timeout, tenant_id) = {
            let mut inner = self.0.lock().map_err(|_| invalid())?;
            let timeout = inner.limits.frame_timeout;
            let session = inner.sessions.get_mut(&id).ok_or_else(invalid)?;
            if session.state != SessionState::Active || session.worker_started {
                return Err(invalid());
            }
            let stream = session.shutdown.try_clone()?;
            #[cfg(feature = "poll-deadlines")]
            stream.set_nonblocking(true)?;
            session.worker_started = true;
            (stream, session.expires, timeout, session.tenant.id.0)
        };
        let mut sequence = 0u64;
        while let Some(deadline) = Instant::now().checked_add(timeout) {
            let deadline = deadline.min(expires);
            let selected = capture
                .as_ref()
                .is_some_and(|c| c.selected(sequence.saturating_add(1)));
            let mut record = profile::Record {
                role: "server",
                session: id,
                tenant: tenant_id,
                ..profile::Record::default()
            };
            if let Some(c) = capture.as_ref().filter(|_| selected) {
                record.started_ns = profile::ns(c.origin);
            }
            let command: Command = match read_frame_timed(
                &mut DeadlineRead {
                    stream: &mut stream,
                    deadline,
                },
                capture
                    .as_ref()
                    .filter(|_| selected)
                    .map(|_| &mut record.read),
            ) {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(session = id, tenant = tenant_id, sequence, error_category = "transport_or_protocol", kind = ?error.kind(), "session input closed");
                    break;
                }
            };
            if command.version != VERSION || sequence.checked_add(1) != Some(command.sequence) {
                tracing::warn!(
                    session = id,
                    tenant = tenant_id,
                    sequence = command.sequence,
                    decision = "deny",
                    error_category = "protocol",
                    "version or sequence rejected"
                );
                break;
            }
            sequence = command.sequence;
            record.sequence = sequence;
            if let Some(c) = capture.as_ref().filter(|_| selected) {
                record.decoded_ns = profile::ns(c.origin);
            }
            let started = Instant::now();
            let operation = command.request.operation();
            record.operation = Some(operation);
            if matches!(&command.request, Request::Read { len, .. } if *len > MAX_READ_BYTES) {
                tracing::warn!(
                    session = id,
                    tenant = tenant_id,
                    sequence,
                    decision = "deny",
                    error_category = "read_limit",
                    "read limit rejected"
                );
                break;
            }
            let wait = capture
                .as_ref()
                .filter(|_| selected)
                .map(|_| Instant::now());
            let result = {
                let mut inner = self.0.lock().map_err(|_| invalid())?;
                let held = capture
                    .as_ref()
                    .filter(|_| selected)
                    .map(|_| Instant::now());
                if let Some(c) = capture.as_ref().filter(|_| selected) {
                    record.lock_wait_ns = profile::ns(wait.unwrap());
                    record.lock_acquired_ns = profile::ns(c.origin);
                }
                let gateway_start = capture
                    .as_ref()
                    .filter(|_| selected)
                    .map(|_| Instant::now());
                let session = inner.sessions.get(&id).ok_or_else(invalid)?;
                let result =
                    if session.state != SessionState::Active || Instant::now() >= session.expires {
                        Err(ErrorCode::Session)
                    } else {
                        let tenant = session.tenant.clone();
                        inner
                            .gateway
                            .handle(&tenant, command.request)
                            .map_err(error_code)
                    };
                if selected {
                    record.gateway_ns = profile::ns(gateway_start.unwrap());
                    record.lock_hold_ns = profile::ns(held.unwrap());
                }
                result
            };
            tracing::info!(session = id, tenant = tenant_id, sequence, operation = ?operation,
                decision = if result.is_ok() { "allow" } else { "deny" },
                error_category = ?result.as_ref().err(), duration_ns = started.elapsed().as_nanos() as u64,
                "service request decision");
            if let Ok(Response::Computed {
                host_elapsed_ns,
                device_elapsed_ns,
                budget_overrun,
                ..
            }) = &result
            {
                tracing::info!(
                    session = id,
                    tenant = tenant_id,
                    host_elapsed_ns = *host_elapsed_ns,
                    device_elapsed_ns = device_elapsed_ns.unwrap_or(0),
                    budget_overrun = *budget_overrun,
                    "compute completed"
                );
            }
            if let Ok(Response::Computed {
                host_elapsed_ns,
                device_elapsed_ns,
                ..
            }) = &result
            {
                record.backend_host_ns = Some(*host_elapsed_ns);
                record.device_ns = *device_elapsed_ns;
            }
            let reply = Reply {
                version: VERSION,
                sequence,
                result,
            };
            let Some(deadline) = Instant::now().checked_add(timeout) else {
                break;
            };
            if write_frame_timed(
                &mut DeadlineWrite {
                    stream: &mut stream,
                    deadline: deadline.min(expires),
                },
                &reply,
                capture
                    .as_ref()
                    .filter(|_| selected)
                    .map(|_| &mut record.write),
            )
            .is_err()
            {
                break;
            }
            if let Some(c) = capture.as_deref_mut() {
                if selected {
                    record.finished_ns = profile::ns(c.origin);
                }
                c.push(record);
            }
        }
        let mut inner = self.0.lock().map_err(|_| invalid())?;
        let session = inner.sessions.get_mut(&id).ok_or_else(invalid)?;
        let revoked = session.state == SessionState::Revoked;
        if !revoked {
            session.state = SessionState::Closing;
        }
        let _ = session.shutdown.shutdown(Shutdown::Both);
        let tenant = session.tenant.id;
        let report = inner.gateway.cleanup_tenant(tenant);
        if !revoked {
            inner.sessions.get_mut(&id).ok_or_else(invalid)?.state = SessionState::Closed;
        }
        Ok(report)
    }
}

fn error_code(error: CogError) -> ErrorCode {
    match error {
        CogError::UnknownTenant(_) | CogError::TenantClosed(_) => ErrorCode::Session,
        CogError::PolicyDenied(_) => ErrorCode::Policy,
        CogError::QuotaExceeded(_) => ErrorCode::Quota,
        CogError::AllocationAccessDenied => ErrorCode::Access,
        CogError::InvalidRequest(_) => ErrorCode::Invalid,
        CogError::Backend(_) | CogError::Quarantined(_) => ErrorCode::Backend,
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "frame deadline exceeded"))
}

#[cfg(feature = "poll-deadlines")]
fn wait_ready(
    stream: &UnixStream,
    deadline: Instant,
    flags: rustix::event::PollFlags,
) -> io::Result<()> {
    loop {
        let timeout =
            rustix::event::Timespec::try_from(remaining(deadline)?).map_err(io::Error::other)?;
        let mut fds = [rustix::event::PollFd::new(stream, flags)];
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "frame deadline exceeded",
                ))
            }
            Ok(_) => return Ok(()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

struct DeadlineRead<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
}
impl Read for DeadlineRead<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        #[cfg(feature = "poll-deadlines")]
        {
            loop {
                remaining(self.deadline)?;
                match self.stream.read(bytes) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        wait_ready(self.stream, self.deadline, rustix::event::PollFlags::IN)?
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    result => return result,
                }
            }
        }
        #[cfg(not(feature = "poll-deadlines"))]
        {
            self.stream
                .set_read_timeout(Some(remaining(self.deadline)?))?;
            self.stream.read(bytes)
        }
    }
}
struct DeadlineWrite<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
}
impl Write for DeadlineWrite<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        #[cfg(feature = "poll-deadlines")]
        {
            loop {
                remaining(self.deadline)?;
                match self.stream.write(bytes) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        wait_ready(self.stream, self.deadline, rustix::event::PollFlags::OUT)?
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    result => return result,
                }
            }
        }
        #[cfg(not(feature = "poll-deadlines"))]
        {
            self.stream
                .set_write_timeout(Some(remaining(self.deadline)?))?;
            self.stream.write(bytes)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod profiling_tests {
    use super::*;
    #[test]
    fn profiling_preserves_client_wire_bytes_results_and_errors() {
        for result in [Ok(Response::Complete), Err(ErrorCode::Policy)] {
            let mut response = Vec::new();
            write_frame(
                &mut response,
                &Reply {
                    version: VERSION,
                    sequence: 1,
                    result: result.clone(),
                },
            )
            .unwrap();
            let mut normal = Client::new(std::io::Cursor::new(response.clone()), Vec::new());
            let mut timed = Client::new(std::io::Cursor::new(response), Vec::new());
            assert_eq!(normal.request(Request::Query).unwrap(), result);
            let (actual, record) = timed
                .request_profiled(Request::Query, Instant::now(), 1, 1)
                .unwrap();
            assert_eq!(actual, result);
            assert_eq!(normal.writer, timed.writer);
            assert_eq!(record.sequence, 1);
            assert!(record.finished_ns >= record.started_ns);
        }
    }
}

#[cfg(test)]
mod frame_write_tests {
    use super::*;
    struct PartialWriter {
        bytes: Vec<u8>,
        fail_after: usize,
    }
    impl Write for PartialWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.bytes.len() >= self.fail_after {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "test"));
            }
            let len = data.len().min(1);
            self.bytes.extend_from_slice(&data[..len]);
            Ok(len)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn wire_format_and_partial_writes_are_identical() {
        let command = Command {
            version: VERSION,
            sequence: 1,
            request: Request::Query,
        };
        let body = br#"{"version":2,"sequence":1,"request":"Query"}"#;
        let mut expected = (body.len() as u32).to_be_bytes().to_vec();
        expected.extend_from_slice(body);
        let mut writer = PartialWriter {
            bytes: Vec::new(),
            fail_after: usize::MAX,
        };
        write_frame(&mut writer, &command).unwrap();
        assert_eq!(writer.bytes, expected);
        let mut broken = PartialWriter {
            bytes: Vec::new(),
            fail_after: 3,
        };
        assert!(write_frame(&mut broken, &command).is_err());
        assert_eq!(broken.bytes, expected[..3]);
        let mut output = Vec::new();
        assert!(write_frame(&mut output, &"X".repeat(MAX_FRAME_BYTES)).is_err());
        assert!(output.is_empty());
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    fn socket() -> (UnixStream, UnixStream) {
        let (server, peer) = UnixStream::pair().unwrap();
        #[cfg(feature = "poll-deadlines")]
        server.set_nonblocking(true).unwrap();
        (server, peer)
    }
    #[test]
    fn fragmented_input_cannot_extend_absolute_deadline() {
        let (mut server, mut peer) = socket();
        let sender = std::thread::spawn(move || {
            for _ in 0..12 {
                if peer.write_all(&[1]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let mut reader = DeadlineRead {
            stream: &mut server,
            deadline: Instant::now() + Duration::from_millis(25),
        };
        assert!(reader.read_exact(&mut [0; 12]).is_err());
        drop(server);
        sender.join().unwrap();
    }
    #[test]
    fn peer_close_returns_eof_and_backpressure_times_out() {
        let (mut server, peer) = socket();
        peer.shutdown(Shutdown::Both).unwrap();
        assert_eq!(
            DeadlineRead {
                stream: &mut server,
                deadline: Instant::now() + Duration::from_secs(1)
            }
            .read(&mut [0; 1])
            .unwrap(),
            0
        );
        let (mut server, _peer) = socket();
        let mut writer = DeadlineWrite {
            stream: &mut server,
            deadline: Instant::now() + Duration::from_millis(20),
        };
        assert!(writer.write_all(&vec![0; 16 * 1024 * 1024]).is_err());
    }
}
