//! Synchronous bounded JSON-line retention. Rotation occurs between records.
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

pub struct RotatingLog {
    path: PathBuf,
    file: File,
    limit: u64,
    retained: usize,
    size: u64,
    pub records: u64,
    pub rotations: u64,
}
impl RotatingLog {
    pub fn new(path: &Path, limit: u64, retained: usize) -> io::Result<Self> {
        if !(1024..=64 * 1024 * 1024).contains(&limit) || !(1..=16).contains(&retained) {
            return Err(io::Error::other("invalid log limits"));
        }
        for i in 0..retained {
            if Self::slot(path, i).exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "log output already exists",
                ));
            }
        }
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self {
            path: path.into(),
            file,
            limit,
            retained,
            size: 0,
            records: 0,
            rotations: 0,
        })
    }
    fn slot(path: &Path, index: usize) -> PathBuf {
        if index == 0 {
            return path.into();
        }
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{index}"));
        PathBuf::from(name)
    }
    pub fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() as u64 > self.limit {
            return Err(io::Error::other("record exceeds log limit"));
        }
        if self.size + bytes.len() as u64 > self.limit {
            self.file.flush()?;
            let oldest = Self::slot(&self.path, self.retained - 1);
            if oldest.exists() {
                std::fs::remove_file(oldest)?;
            }
            for i in (1..self.retained).rev() {
                let from = Self::slot(&self.path, i - 1);
                if from.exists() {
                    std::fs::rename(from, Self::slot(&self.path, i))?;
                }
            }
            self.file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.path)?;
            self.size = 0;
            self.rotations += 1;
        }
        self.file.write_all(bytes)?;
        self.size += bytes.len() as u64;
        self.records += 1;
        Ok(())
    }
    pub fn json<T: Serialize>(&mut self, value: &T) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
        bytes.push(b'\n');
        self.write_record(&bytes)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotates_at_record_boundaries_and_preserves_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut log = RotatingLog::new(&path, 1024, 3).unwrap();
        for i in 0..100 {
            log.json(&serde_json::json!({"id":i,"text":"X".repeat(80)}))
                .unwrap();
        }
        assert_eq!(log.records, 100);
        assert!(log.rotations > 0);
        assert!(RotatingLog::new(&path, 1024, 3).is_err());
        assert!(log.write_record(&vec![0; 1025]).is_err());
        let files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(files.len(), 3);
        for file in files {
            assert!(file.metadata().unwrap().len() <= 1024);
            for line in std::fs::read_to_string(file.path()).unwrap().lines() {
                serde_json::from_str::<serde_json::Value>(line).unwrap();
            }
        }
    }
    #[test]
    fn one_file_retention_does_not_grow() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RotatingLog::new(&dir.path().join("x"), 1024, 1).unwrap();
        for _ in 0..50 {
            log.json(&"X".repeat(100)).unwrap();
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
