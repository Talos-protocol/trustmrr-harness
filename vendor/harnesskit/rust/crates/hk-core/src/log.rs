//! An append-only record log.
//!
//! Layout: a 24-byte header (8-byte magic, u32 format, u64 generation, 4 reserved bytes), then
//! records, each a u32 payload length, a u32 CRC-32 of the payload (both little endian) and the
//! payload. Appends are written and flushed to disk (`sync_data`) before they are acknowledged.
//!
//! Recovery: [`read`] returns every complete record with a valid checksum, stops at the first
//! record that is incomplete or corrupt (a crash during an append leaves at most one such record,
//! at the end), and reports the length of the valid prefix. [`LogWriter::open`] truncates the
//! file to that prefix before appending, so a torn tail never hides later records.
//!
//! The generation ties a log to the snapshot it extends: a store compacts by writing a new
//! snapshot with generation `g + 1` and then starting a new log with that generation, so after a
//! crash between the two steps the old log (generation `g`) is recognised as already folded into
//! the snapshot and ignored.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Bytes before the first record.
pub const HEADER: u64 = 24;
/// Largest accepted record payload.
pub const MAX_RECORD: usize = 256 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"HKLOG\0\0\x01";

/// What [`read`] found.
#[derive(Debug, Default)]
pub struct Contents {
    /// Format of the log's records (chosen by the store that writes it).
    pub format: u32,
    /// Generation in the header.
    pub generation: u64,
    /// Complete, checksummed record payloads, in order.
    pub records: Vec<Vec<u8>>,
    /// Bytes of the valid prefix (header plus complete records).
    pub valid_len: u64,
    /// True when bytes after the valid prefix were ignored (a torn or corrupt tail).
    pub torn: bool,
}

/// Read a log. A missing file is `Ok(None)`; a file that is not a log is an error.
pub fn read(path: &Path) -> io::Result<Option<Contents>> {
    let mut bytes = Vec::new();
    match File::open(path) {
        Ok(mut f) => {
            f.read_to_end(&mut bytes)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    if bytes.len() < HEADER as usize || &bytes[..8] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a HarnessKit log",
        ));
    }
    let format = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
    let generation = u64::from_le_bytes(bytes[12..20].try_into().expect("8 bytes"));
    let mut out = Contents {
        format,
        generation,
        ..Contents::default()
    };
    let mut pos = HEADER as usize;
    while pos < bytes.len() {
        if bytes.len() - pos < 8 {
            break;
        }
        let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        let crc = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().expect("4 bytes"));
        if len > MAX_RECORD || bytes.len() - pos - 8 < len {
            break;
        }
        let payload = &bytes[pos + 8..pos + 8 + len];
        if crc32fast::hash(payload) != crc {
            break;
        }
        out.records.push(payload.to_vec());
        pos += 8 + len;
    }
    out.valid_len = pos as u64;
    out.torn = pos < bytes.len();
    Ok(Some(out))
}

/// What [`read_from`] found after an offset.
#[derive(Debug, Default)]
pub struct Tail {
    /// Generation in the header.
    pub generation: u64,
    /// Complete, checksummed records after the offset.
    pub records: Vec<Vec<u8>>,
    /// End of the last complete record (the offset to read from next time).
    pub end: u64,
    /// File length now.
    pub file_len: u64,
}

/// Read the complete records after byte `offset` (a record boundary) without modifying the file;
/// an incomplete record at the end (another process mid-append) is left for the next read. A
/// missing file is `Ok(None)`.
pub fn read_from(path: &Path, offset: u64) -> io::Result<Option<Tail>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut h = [0u8; HEADER as usize];
    if f.read_exact(&mut h).is_err() || &h[..8] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a HarnessKit log",
        ));
    }
    let generation = u64::from_le_bytes(h[12..20].try_into().expect("8 bytes"));
    let file_len = f.metadata()?.len();
    let start = offset.max(HEADER);
    let mut out = Tail {
        generation,
        records: Vec::new(),
        end: start,
        file_len,
    };
    if start >= file_len {
        return Ok(Some(out));
    }
    f.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((file_len - start) as usize);
    f.read_to_end(&mut bytes)?;
    let mut pos = 0usize;
    while bytes.len() - pos >= 8 {
        let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        let crc = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().expect("4 bytes"));
        if len > MAX_RECORD || bytes.len() - pos - 8 < len {
            break;
        }
        let payload = &bytes[pos + 8..pos + 8 + len];
        if crc32fast::hash(payload) != crc {
            break;
        }
        out.records.push(payload.to_vec());
        pos += 8 + len;
    }
    out.end = start + pos as u64;
    Ok(Some(out))
}

/// An exclusive advisory lock on `<dir>/LOCK`, held until the returned file is dropped. Serializes
/// writers across processes; blocks until the lock is free.
pub fn lock_dir(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("LOCK"))?;
    f.lock()?;
    Ok(f)
}

/// Appends records to a log.
#[derive(Debug)]
pub struct LogWriter {
    path: PathBuf,
    file: File,
    len: u64,
    generation: u64,
    format: u32,
}

fn header(format: u32, generation: u64) -> [u8; HEADER as usize] {
    let mut h = [0u8; HEADER as usize];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&format.to_le_bytes());
    h[12..20].copy_from_slice(&generation.to_le_bytes());
    h
}

impl LogWriter {
    /// Start a new, empty log at `path` (atomically replacing any existing one).
    pub fn create(path: &Path, format: u32, generation: u64) -> io::Result<LogWriter> {
        crate::frame::write_atomic(path, &header(format, generation))?;
        Self::open(path, HEADER)
    }

    /// Open an existing log for appending at `valid_len` without truncating it (when other
    /// processes may be appending; whatever follows `valid_len` is overwritten by the next append).
    pub fn open_at(path: &Path, valid_len: u64) -> io::Result<LogWriter> {
        Self::open_inner(path, valid_len, false)
    }

    /// Open an existing log for appending, truncating it to `valid_len` (from [`read`]). Only safe
    /// while holding the directory's lock.
    pub fn open(path: &Path, valid_len: u64) -> io::Result<LogWriter> {
        Self::open_inner(path, valid_len, true)
    }

    fn open_inner(path: &Path, valid_len: u64, truncate: bool) -> io::Result<LogWriter> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut h = [0u8; HEADER as usize];
        file.read_exact(&mut h)?;
        if &h[..8] != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a HarnessKit log",
            ));
        }
        let format = u32::from_le_bytes(h[8..12].try_into().expect("4 bytes"));
        let generation = u64::from_le_bytes(h[12..20].try_into().expect("8 bytes"));
        let valid_len = valid_len.max(HEADER);
        if truncate && file.metadata()?.len() != valid_len {
            file.set_len(valid_len)?;
            file.sync_data()?;
        }
        file.seek(SeekFrom::Start(valid_len))?;
        Ok(LogWriter {
            path: path.to_path_buf(),
            file,
            len: valid_len,
            generation,
            format,
        })
    }

    /// Append `records` as one write and flush them to disk. Either all of them are durable
    /// when this returns `Ok`, or the log is truncated back to its previous length.
    pub fn append(&mut self, records: &[Vec<u8>]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::with_capacity(records.iter().map(|r| r.len() + 8).sum());
        for r in records {
            if r.len() > MAX_RECORD {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "record too large",
                ));
            }
            buf.extend_from_slice(&(r.len() as u32).to_le_bytes());
            buf.extend_from_slice(&crc32fast::hash(r).to_le_bytes());
            buf.extend_from_slice(r);
        }
        let before = self.len;
        let result = self
            .file
            .write_all(&buf)
            .and_then(|_| self.file.sync_data());
        match result {
            Ok(()) => {
                self.len += buf.len() as u64;
                Ok(())
            }
            Err(e) => {
                let _ = self.file.set_len(before);
                let _ = self.file.seek(SeekFrom::Start(before));
                Err(e)
            }
        }
    }

    /// Accept records another process appended: move the end of the log to `end` (from
    /// [`read_from`]) so the next append follows them.
    pub fn adopt(&mut self, end: u64) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(end))?;
        self.len = end;
        Ok(())
    }

    /// Bytes in the log, header included.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// True when the log holds no records.
    pub fn is_empty(&self) -> bool {
        self.len <= HEADER
    }

    /// Generation in the header.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Record format in the header.
    pub fn format(&self) -> u32 {
        self.format
    }

    /// Where the log lives.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Remove a log (used when a store drops persistence). Missing files are fine.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_read_and_recover_from_a_torn_tail() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.log");
        assert!(read(&p).unwrap().is_none());
        let mut w = LogWriter::create(&p, 7, 3).unwrap();
        assert!(w.is_empty());
        w.append(&[b"one".to_vec(), b"two".to_vec()]).unwrap();
        w.append(&[b"three".to_vec()]).unwrap();
        w.append(&[]).unwrap();
        let c = read(&p).unwrap().unwrap();
        assert_eq!((c.format, c.generation, c.torn), (7, 3, false));
        assert_eq!(
            c.records,
            vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
        );
        let good = c.valid_len;
        drop(w);

        // A crash mid-append: half a record at the end.
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(&[9, 0, 0, 0, 1, 2]).unwrap();
        drop(f);
        let c = read(&p).unwrap().unwrap();
        assert!(c.torn);
        assert_eq!(c.records.len(), 3);
        assert_eq!(c.valid_len, good);
        let mut w = LogWriter::open(&p, c.valid_len).unwrap();
        w.append(&[b"four".to_vec()]).unwrap();
        let c = read(&p).unwrap().unwrap();
        assert!(!c.torn);
        assert_eq!(c.records.last().unwrap(), b"four");

        // A flipped byte inside a record stops reading there.
        let mut bytes = fs::read(&p).unwrap();
        let at = HEADER as usize + 8;
        bytes[at] ^= 0xff;
        fs::write(&p, &bytes).unwrap();
        let c = read(&p).unwrap().unwrap();
        assert!(c.torn && c.records.is_empty());

        // Another writer's records are picked up from an offset, without touching the file.
        let p2 = d.path().join("y.log");
        let mut a = LogWriter::create(&p2, 1, 1).unwrap();
        a.append(&[b"a".to_vec()]).unwrap();
        let mut b = LogWriter::open(&p2, a.len()).unwrap();
        b.append(&[b"b".to_vec(), b"c".to_vec()]).unwrap();
        let t = read_from(&p2, a.len()).unwrap().unwrap();
        assert_eq!(t.records, vec![b"b".to_vec(), b"c".to_vec()]);
        assert_eq!(t.end, b.len());
        a.adopt(t.end).unwrap();
        a.append(&[b"d".to_vec()]).unwrap();
        assert_eq!(read(&p2).unwrap().unwrap().records.len(), 4);
        let mut half = OpenOptions::new().append(true).open(&p2).unwrap();
        half.write_all(&[9, 0, 0, 0]).unwrap();
        let t = read_from(&p2, a.len()).unwrap().unwrap();
        assert!(t.records.is_empty() && t.end == a.len() && t.file_len == a.len() + 4);
        assert!(read_from(&d.path().join("none.log"), 0).unwrap().is_none());
        let lock = lock_dir(&d.path().join("locked")).unwrap();
        drop(lock);

        fs::write(&p, b"garbage that is long enough to look like a header").unwrap();
        assert!(read(&p).is_err());
        remove(&p).unwrap();
        remove(&p).unwrap();
    }
}
