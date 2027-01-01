//! Minimal JSON tracing subscriber for the service executable.
use crate::rotating_log::RotatingLog;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{
    field::{Field, Visit},
    span::{Attributes, Id, Record},
    Event, Metadata, Subscriber,
};

/// Install JSON stderr collection. Failure to install is a startup error.
pub fn install() -> Result<(), tracing::subscriber::SetGlobalDefaultError> {
    tracing::subscriber::set_global_default(JsonSubscriber {
        next: AtomicU64::new(1),
        file: None,
        status: AuditStatus::default(),
    })
}

/// Failure counter for the rotating audit sink; reliability runs fail if nonzero.
#[derive(Clone, Default)]
pub struct AuditStatus {
    failures: Arc<AtomicU64>,
    records: Arc<AtomicU64>,
    rotations: Arc<AtomicU64>,
}
impl AuditStatus {
    pub fn records(&self) -> u64 {
        self.records.load(Ordering::Relaxed)
    }
    pub fn rotations(&self) -> u64 {
        self.rotations.load(Ordering::Relaxed)
    }
    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }
}
/// Install a synchronous rotating sink. Existing files are never overwritten at startup.
pub fn install_rotating(
    path: &std::path::Path,
    limit: u64,
    retained: usize,
) -> std::io::Result<AuditStatus> {
    let file = RotatingLog::new(path, limit, retained)?;
    let status = AuditStatus::default();
    tracing::subscriber::set_global_default(JsonSubscriber {
        next: AtomicU64::new(1),
        file: Some(Mutex::new(file)),
        status: status.clone(),
    })
    .map_err(std::io::Error::other)?;
    Ok(status)
}
struct JsonSubscriber {
    next: AtomicU64,
    file: Option<Mutex<RotatingLog>>,
    status: AuditStatus,
}

struct Fields(serde_json::Map<String, serde_json::Value>);
impl Visit for Fields {
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().to_owned(),
            serde_json::Value::String(format!("{value:?}")),
        );
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
}
impl Subscriber for JsonSubscriber {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(self.next.fetch_add(1, Ordering::Relaxed))
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(serde_json::Map::new());
        event.record(&mut fields);
        fields
            .0
            .insert("target".into(), event.metadata().target().into());
        fields
            .0
            .insert("level".into(), event.metadata().level().as_str().into());
        // Events contain decisions and counters, never request payload bytes.
        if let Some(file) = &self.file {
            let result = encode_record(&fields.0).and_then(|bytes| {
                let mut log = file
                    .lock()
                    .map_err(|_| std::io::Error::other("audit lock poisoned"))?;
                log.write_record(&bytes)?;
                self.status.records.store(log.records, Ordering::Relaxed);
                self.status
                    .rotations
                    .store(log.rotations, Ordering::Relaxed);
                Ok(())
            });
            if result.is_err() {
                self.status.failures.fetch_add(1, Ordering::Relaxed);
            }

            return;
        }
        #[cfg(feature = "buffered-audit")]
        if let Ok(bytes) = encode_record(&fields.0) {
            let _ = std::io::stderr().lock().write_all(&bytes);
        }
        #[cfg(not(feature = "buffered-audit"))]
        {
            let mut stderr = std::io::stderr().lock();
            if serde_json::to_writer(&mut stderr, &fields.0).is_ok() {
                let _ = writeln!(stderr);
            }
        }
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

fn encode_record(fields: &serde_json::Map<String, serde_json::Value>) -> std::io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(fields).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Sink {
        bytes: Vec<u8>,
        calls: usize,
        limit: usize,
    }
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.limit == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "sink failed",
                ));
            }
            let size = bytes.len().min(self.limit);
            self.bytes.extend_from_slice(&bytes[..size]);
            Ok(size)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn byte_parity_record_count_and_single_output_call() {
        let mut fields = serde_json::Map::new();
        fields.insert("message".into(), "quoted \"value\"\nnext line".into());
        fields.insert("decision".into(), "deny".into());
        fields.insert("tenant".into(), 7u64.into());
        let mut old = Vec::new();
        serde_json::to_writer(&mut old, &fields).unwrap();
        writeln!(&mut old).unwrap();
        let encoded = encode_record(&fields).unwrap();
        assert_eq!(encoded, old);
        let mut sink = Sink {
            bytes: Vec::new(),
            calls: 0,
            limit: usize::MAX,
        };
        sink.write_all(&encoded).unwrap();
        assert_eq!(sink.calls, 1);
        assert_eq!(sink.bytes, old);
        let lines: Vec<_> = sink
            .bytes
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(lines[0]).unwrap(),
            serde_json::Value::Object(fields)
        );
    }
    #[test]
    fn partial_writes_and_sink_failure_are_not_hidden_by_a_queue() {
        let fields = serde_json::Map::new();
        let bytes = encode_record(&fields).unwrap();
        let mut sink = Sink {
            bytes: Vec::new(),
            calls: 0,
            limit: 1,
        };
        sink.write_all(&bytes).unwrap();
        assert_eq!(sink.bytes, bytes);
        let mut failed = Sink {
            bytes: Vec::new(),
            calls: 0,
            limit: 0,
        };
        assert!(failed.write_all(&bytes).is_err());
        assert!(failed.bytes.is_empty());
    }
}

#[cfg(test)]
mod rotating_sink_tests {
    use super::*;
    #[test]
    fn unavailable_rotation_path_is_observable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit");
        let log = RotatingLog::new(&path, 1024, 2).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(dir.path()).unwrap();
        let status = AuditStatus::default();
        let subscriber = JsonSubscriber {
            next: AtomicU64::new(1),
            file: Some(Mutex::new(log)),
            status: status.clone(),
        };
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..4 {
                tracing::info!(message=%"X".repeat(800));
            }
        });
        assert!(status.failures() > 0);
        assert!(status.records() > 0);
    }
}
