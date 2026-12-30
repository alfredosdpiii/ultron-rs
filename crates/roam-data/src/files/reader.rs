//! Bounded offset+length file reader backed by a verified regular-file descriptor.

use super::{FileError, FileErrorKind};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

/// Default upper bound on a single [`SyncFileReader::read_at`] request (16 MiB).
pub const DEFAULT_MAX_READ_BYTES: usize = 16 * 1024 * 1024;

/// A file opened for bounded reads at explicit byte offsets.
pub trait SyncFileReader: Send {
    fn size(&self) -> u64;
    fn read_at(&mut self, offset: u64, length: usize) -> Result<Vec<u8>, FileError>;
    fn close(self: Box<Self>) -> Result<(), FileError>;
}

/// POSIX offset-reader using `pread` (`FileExt::read_at`) on an `O_NOFOLLOW`-verified file handle.
pub struct LocalFileReader {
    file: File,
    path: PathBuf,
    size: u64,
    max_read_bytes: usize,
}

impl LocalFileReader {
    pub fn new(file: File, path: PathBuf, size: u64, max_read_bytes: usize) -> Self {
        Self {
            file,
            path,
            size,
            max_read_bytes: max_read_bytes.max(1),
        }
    }

    pub fn with_max_read_bytes(mut self, max_read_bytes: usize) -> Self {
        self.max_read_bytes = max_read_bytes.max(1);
        self
    }
}

impl SyncFileReader for LocalFileReader {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, offset: u64, length: usize) -> Result<Vec<u8>, FileError> {
        if length > self.max_read_bytes {
            return Err(FileError::new(
                FileErrorKind::InvalidRange,
                Some(self.path.clone()),
                format!("read length {length} exceeds max_read_bytes {}", self.max_read_bytes),
            ));
        }
        if length == 0 || offset >= self.size {
            return Ok(Vec::new());
        }
        let available = self.size - offset;
        let to_read = usize::try_from(available.min(length as u64)).unwrap_or(length);
        let mut buf = vec![0u8; to_read];
        let mut filled = 0usize;
        while filled < to_read {
            let cur_off = offset.checked_add(filled as u64).ok_or_else(|| {
                FileError::new(
                    FileErrorKind::InvalidRange,
                    Some(self.path.clone()),
                    "offset arithmetic overflow",
                )
            })?;
            match self.file.read_at(&mut buf[filled..], cur_off) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(FileError::new(
                        FileErrorKind::Io,
                        Some(self.path.clone()),
                        format!("read_at failed: {err}"),
                    ));
                }
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }

    fn close(self: Box<Self>) -> Result<(), FileError> {
        drop(self.file);
        Ok(())
    }
}
