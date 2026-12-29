//! Size-capped rotating log writer for background daemon runs.
//!
//! Rotates `<path>` to `<path>.1` .. `<path>.<max_backups>` once appending the
//! next chunk would exceed `max_bytes`, giving a hard disk cap of roughly
//! `max_bytes * (max_backups + 1)` without requiring root `newsyslog` config
//! or external crates.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing_subscriber::fmt::MakeWriter;

/// Default per-file size limit before rotation (1 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024;
/// Default number of rotated backups to keep (`.1`, `.2`, `.3`).
pub const DEFAULT_BACKUPS: usize = 3;

/// Thread-safe handle to a size-rotating log file, usable directly as a
/// `tracing_subscriber` [`MakeWriter`].
#[derive(Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<RotatingInner>>,
}

struct RotatingInner {
    path: PathBuf,
    max_bytes: u64,
    max_backups: usize,
    file: Option<File>,
    written: u64,
}

impl RotatingFileWriter {
    /// Open or create `path` for appending, creating parent directories if needed.
    pub fn open(path: PathBuf, max_bytes: u64, max_backups: usize) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let (file, written) = open_append(&path)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingInner {
                path,
                max_bytes: max_bytes.max(1),
                max_backups,
                file: Some(file),
                written,
            })),
        })
    }

    fn lock(&self) -> MutexGuard<'_, RotatingInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Guard implementing [`Write`] for one `tracing` event.
pub struct RotatingGuard<'a> {
    guard: MutexGuard<'a, RotatingInner>,
}

impl<'a> MakeWriter<'a> for RotatingFileWriter {
    type Writer = RotatingGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingGuard { guard: self.lock() }
    }
}

impl Write for RotatingGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.guard.write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.guard.flush()
    }
}

impl RotatingInner {
    fn write_bytes(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        // Rotate before writing if the current file already has data and this
        // write would push it over `max_bytes`. Never rotate an empty file so
        // a single write larger than `max_bytes` still lands cleanly.
        if self.written > 0 && self.written.saturating_add(len) > self.max_bytes {
            self.rotate()?;
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                let (opened, size) = open_append(&self.path)?;
                self.written = size;
                self.file.insert(opened)
            }
        };
        let n = file.write(buf)?;
        self.written = self
            .written
            .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }

        if self.max_backups == 0 {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)?;
            self.file = Some(file);
            self.written = 0;
            return Ok(());
        }

        let oldest = backup_path(&self.path, self.max_backups);
        if oldest.exists() {
            let _ = fs::remove_file(&oldest);
        }

        for idx in (2..=self.max_backups).rev() {
            let src = backup_path(&self.path, idx - 1);
            let dst = backup_path(&self.path, idx);
            if src.exists() {
                fs::rename(&src, &dst)?;
            }
        }

        if self.path.exists() {
            fs::rename(&self.path, backup_path(&self.path, 1))?;
        }

        let (file, written) = open_append(&self.path)?;
        self.file = Some(file);
        self.written = written;
        Ok(())
    }
}

fn open_append(path: &Path) -> io::Result<(File, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata().map_or(0, |m| m.len());
    Ok((file, size))
}

fn backup_path(base: &Path, index: usize) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use tracing_subscriber::fmt::MakeWriter as _;

    use super::{RotatingFileWriter, backup_path};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "logi-battery-rgb-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn rotates_and_prunes_oldest_backups() {
        let dir = temp_dir("rotate");
        let log = dir.join("app.log");
        let writer = RotatingFileWriter::open(log.clone(), 10, 2).expect("open");

        for line in ["aaaaaaa\n", "bbbbbbb\n", "ccccccc\n", "ddddddd\n"] {
            writer
                .make_writer()
                .write_all(line.as_bytes())
                .expect("write");
        }

        assert_eq!(fs::read_to_string(&log).expect("current"), "ddddddd\n");
        assert_eq!(
            fs::read_to_string(backup_path(&log, 1)).expect("backup 1"),
            "ccccccc\n"
        );
        assert_eq!(
            fs::read_to_string(backup_path(&log, 2)).expect("backup 2"),
            "bbbbbbb\n"
        );
        assert!(!backup_path(&log, 3).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_backups_truncates_in_place() {
        let dir = temp_dir("zero");
        let log = dir.join("app.log");
        let writer = RotatingFileWriter::open(log.clone(), 10, 0).expect("open");

        writer.make_writer().write_all(b"12345678\n").expect("w1");
        writer.make_writer().write_all(b"abcdefgh\n").expect("w2");

        assert_eq!(fs::read_to_string(&log).expect("current"), "abcdefgh\n");
        assert!(!backup_path(&log, 1).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_single_write_still_lands() {
        let dir = temp_dir("oversized");
        let log = dir.join("app.log");
        let writer = RotatingFileWriter::open(log.clone(), 5, 1).expect("open");

        writer
            .make_writer()
            .write_all(b"this-line-exceeds-limit\n")
            .expect("write");

        assert_eq!(
            fs::read_to_string(&log).expect("current"),
            "this-line-exceeds-limit\n"
        );
        assert!(!backup_path(&log, 1).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appends_across_reopen_before_rotating() {
        let dir = temp_dir("reopen");
        let log = dir.join("app.log");
        {
            let writer = RotatingFileWriter::open(log.clone(), 20, 2).expect("open 1");
            writer.make_writer().write_all(b"first\n").expect("w1");
        }
        {
            let writer = RotatingFileWriter::open(log.clone(), 20, 2).expect("open 2");
            writer.make_writer().write_all(b"second\n").expect("w2");
            assert_eq!(
                fs::read_to_string(&log).expect("combined"),
                "first\nsecond\n"
            );
            assert!(!backup_path(&log, 1).exists());

            writer
                .make_writer()
                .write_all(b"triggers-rot\n")
                .expect("w3");
            assert_eq!(fs::read_to_string(&log).expect("after"), "triggers-rot\n");
            assert_eq!(
                fs::read_to_string(backup_path(&log, 1)).expect("b1"),
                "first\nsecond\n"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
