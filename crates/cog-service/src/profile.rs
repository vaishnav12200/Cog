//! Opt-in bounded host-side profiling. No protocol fields or payload contents.
use serde::Serialize;
use std::time::Instant;

pub fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct FrameTiming {
    pub io_ns: u64,
    pub codec_ns: u64,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct Record {
    pub operation: Option<cog_core::Operation>,
    pub role: &'static str,
    pub session: u64,
    pub tenant: u64,
    pub sequence: u64,
    pub started_ns: u64,
    pub decoded_ns: u64,
    pub lock_acquired_ns: u64,
    pub finished_ns: u64,
    pub read: FrameTiming,
    pub write: FrameTiming,
    pub lock_wait_ns: u64,
    pub lock_hold_ns: u64,
    pub gateway_ns: u64,
    pub round_trip_ns: u64,
    pub backend_host_ns: Option<u64>,
    pub device_ns: Option<u64>,
}
#[derive(Debug, Serialize)]
pub struct Capture {
    #[serde(skip)]
    pub origin: Instant,
    first_sequence: u64,
    last_sequence: u64,
    capacity: usize,
    sample_every: u64,
    eligible: u64,
    sampled_out: u64,
    omitted: u64,
    records: Vec<Record>,
}
impl Capture {
    pub fn records(&self) -> &[Record] {
        &self.records
    }
    pub fn new(
        origin: Instant,
        first: u64,
        last: u64,
        capacity: usize,
        every: u64,
    ) -> std::io::Result<Self> {
        if first > last || capacity > 4096 || every == 0 {
            return Err(std::io::Error::other("invalid profile limits"));
        }
        Ok(Self {
            origin,
            first_sequence: first,
            last_sequence: last,
            capacity,
            sample_every: every,
            eligible: 0,
            sampled_out: 0,
            omitted: 0,
            records: Vec::with_capacity(capacity),
        })
    }
    pub fn selected(&self, sequence: u64) -> bool {
        sequence >= self.first_sequence
            && sequence <= self.last_sequence
            && (sequence - self.first_sequence) % self.sample_every == 0
    }
    pub fn push(&mut self, record: Record) {
        if record.sequence < self.first_sequence || record.sequence > self.last_sequence {
            return;
        }
        self.eligible += 1;
        if !self.selected(record.sequence) {
            self.sampled_out += 1;
            return;
        }
        if self.records.len() == self.capacity {
            self.omitted += 1;
        } else {
            self.records.push(record);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_chronological_sampling_excludes_other_phases() {
        let mut c = Capture::new(Instant::now(), 10, 15, 2, 2).unwrap();
        for sequence in 1..20 {
            c.push(Record {
                sequence,
                ..Record::default()
            });
        }
        assert_eq!(c.eligible, 6);
        assert_eq!(c.sampled_out, 3);
        assert_eq!(c.omitted, 1);
        assert_eq!(
            c.records.iter().map(|r| r.sequence).collect::<Vec<_>>(),
            vec![10, 12]
        );
    }
}
