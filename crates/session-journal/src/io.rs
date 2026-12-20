//! File helpers (`jsonl/io.ts`): complete lines, first line, atomic publication through `<path>.tmp`.

use std::fs;
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};

use ultron_json::JsonValue as Value;

/// `splitCompleteLines`: lines that end in `\n`, and whether an unterminated tail followed them.
pub fn split_complete_lines(content: &str) -> (Vec<&str>, bool) {
    if let Some(body) = content.strip_suffix('\n') {
        return (body.split('\n').collect(), false);
    }
    match content.rfind('\n') {
        None => (Vec::new(), true),
        Some(last) => (content[..last].split('\n').collect(), true),
    }
}

/// Complete lines only (the reader's `terminated` lines).
pub(crate) fn complete_lines(content: &str) -> Vec<&str> {
    split_complete_lines(content).0
}

/// A file's first line without its newline (the whole file when it has none) and whether a newline
/// ended it, read no further than that.
pub fn first_line(path: &Path) -> std::io::Result<(String, bool)> {
    let mut line = Vec::new();
    BufReader::new(fs::File::open(path)?).read_until(b'\n', &mut line)?;
    let terminated = line.last() == Some(&b'\n');
    if terminated {
        line.pop();
    }
    Ok((String::from_utf8_lossy(&line).into_owned(), terminated))
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// `publishFileAtomically`: write `content` to `<path>.tmp`, then rename it over `path`.
pub fn publish(path: &Path, content: &str) -> Result<(), String> {
    let temp = temp_path(path);
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    result.map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("Failed to publish JSONL storage {}: {e}", path.display())
    })
}

/// Cut `path` to its first `len` bytes, in place: a torn final line dropped without rewriting the
/// lines before it.
pub fn truncate(path: &Path, len: usize) -> Result<(), String> {
    let result = (|| -> std::io::Result<()> {
        let file = fs::OpenOptions::new().write(true).open(path)?;
        file.set_len(len as u64)?;
        file.sync_all()
    })();
    result.map_err(|e| format!("Failed to repair JSONL storage {}: {e}", path.display()))
}

pub fn append(path: &Path, line: &str) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|e| format!("Failed to append JSONL storage {}: {e}", path.display()))?;
    let before = file
        .metadata()
        .map_err(|e| format!("Failed to append JSONL storage {}: {e}", path.display()))?
        .len();
    append_with_rollback(&mut file, line.as_bytes(), |file| {
        let _ = file.set_len(before);
    })
    .map_err(|e| format!("Failed to append JSONL storage {}: {e}", path.display()))
}

fn append_with_rollback<W: std::io::Write>(
    writer: &mut W,
    bytes: &[u8],
    rollback: impl FnOnce(&mut W),
) -> std::io::Result<()> {
    match writer.write_all(bytes) {
        Ok(()) => Ok(()),
        Err(err) => {
            rollback(writer);
            Err(err)
        }
    }
}

pub fn mtime_ms(path: &Path) -> Option<f64> {
    fs::metadata(path).ok()?.modified().ok().map(jsrt::date::mtime_ms)
}

/// The writes of the transactions appended to a session file after its first `offset` bytes, in
/// order (a line that is not JSON is skipped; none when the file cannot be read).
pub fn writes_after(path: &Path, offset: u64) -> Vec<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let mut text = String::new();
    let read = std::fs::File::open(path).and_then(|mut file| {
        file.seek(SeekFrom::Start(offset))?;
        file.read_to_string(&mut text)
    });
    if read.is_err() {
        return Vec::new();
    }
    text.lines()
        .filter_map(|line| ultron_json::parse(line).ok())
        .flat_map(|value| match value {
            Value::Array(writes) => writes,
            write => vec![write],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_ID: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::SeqCst);
            let path = jsrt::fs::temp_dir().join(format!(
                "session-journal-io-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct ShortWriteFile {
        file: fs::File,
        limit: usize,
    }

    impl io::Write for ShortWriteFile {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.limit == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "simulated short write"));
            }
            let take = buf.len().min(self.limit);
            self.limit -= take;
            self.file.write(&buf[..take])
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    #[test]
    fn partial_append_rolls_back_on_error() {
        let dir = TestDir::new();
        let path = dir.0.join("session.jsonl");
        let header = "{\"type\":\"session\",\"storageVersion\":4}\n";
        fs::write(&path, header).unwrap();
        let before = fs::metadata(&path).unwrap().len();

        let file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        let mut short = ShortWriteFile { file, limit: 12 };
        let err = append_with_rollback(&mut short, b"[{\"seq\":1,\"kind\":\"entry\"}]\n", |w| {
            let _ = w.file.set_len(before);
        });
        assert!(err.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), header);

        let next_line = "[{\"seq\":1}]\n";
        append(&path, next_line).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{header}{next_line}"));
    }
}
