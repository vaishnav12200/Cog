//! Trusted host configuration. Never read from a tenant connection.
use crate::{Limits, MAX_FRAME_BYTES};
use cog_core::Tenant;
use serde::Deserialize;
use std::{
    collections::HashSet,
    io::{self, Read},
    path::Path,
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub capacity_bytes: u64,
    pub frame_timeout_ms: u64,
    pub session_lifetime_ms: u64,
    pub tenants: Vec<Tenant>,
}
impl Config {
    pub fn load(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(io::Error::other("configuration too large"));
        }
        let config: Self = serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::other("invalid host configuration"))?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> io::Result<()> {
        let mut ids = HashSet::new();
        if self.tenants.is_empty()
            || self.tenants.len() > 16
            || self.capacity_bytes > 64 * 1024 * 1024
            || !(1..=30_000).contains(&self.frame_timeout_ms)
            || !(1..=300_000).contains(&self.session_lifetime_ms)
            || self.tenants.iter().any(|t| {
                !ids.insert(t.id)
                    || t.quota.max_memory_bytes > self.capacity_bytes
                    || t.quota.max_requests > 100_000
            })
        {
            return Err(io::Error::other("host configuration outside alpha limits"));
        }
        Ok(())
    }
    pub fn limits(&self) -> Limits {
        Limits {
            max_sessions: self.tenants.len(),
            frame_timeout: Duration::from_millis(self.frame_timeout_ms),
            session_lifetime: Duration::from_millis(self.session_lifetime_ms),
        }
    }
}
