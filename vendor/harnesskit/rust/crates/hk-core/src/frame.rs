//! Checksummed snapshot framing and atomic file replacement.
//!
//! A framed file is: 8-byte magic, u32 format version (little endian), 32-byte SHA-256 of the
//! payload, then the payload. [`decode`] rejects another magic, another format or a bad checksum,
//! so a reader never acts on a torn or foreign file.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Bytes before the payload.
pub const HEADER: usize = 44;

/// Frame `payload`.
pub fn encode(magic: &[u8; 8], format: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + HEADER);
    out.extend_from_slice(magic);
    out.extend_from_slice(&format.to_le_bytes());
    out.extend_from_slice(&Sha256::digest(payload));
    out.extend_from_slice(payload);
    out
}

/// The payload of a framed file, or why it is not acceptable.
pub fn decode<'a>(bytes: &'a [u8], magic: &[u8; 8], format: u32) -> Result<&'a [u8], String> {
    if bytes.len() < HEADER || &bytes[..8] != magic {
        return Err("not a file of this kind".into());
    }
    let f = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
    if f != format {
        return Err(format!("format {f}, expected {format}"));
    }
    let (sum, payload) = (&bytes[12..44], &bytes[44..]);
    if Sha256::digest(payload).as_slice() != sum {
        return Err("checksum mismatch".into());
    }
    Ok(payload)
}

/// Replace `path` with `bytes` atomically: write a temporary file in the same directory, flush
/// it to disk, rename it over `path`, then flush the directory (on Unix) so the rename survives a
/// crash. A crash at any point leaves either the old file or the new one, never a mix.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        sync_dir(dir);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Flush a directory's entries to disk where the platform supports it (best effort).
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &[u8; 8] = b"HKTEST\0\x01";

    #[test]
    fn round_trip_and_rejections() {
        let framed = encode(M, 3, b"payload");
        assert_eq!(decode(&framed, M, 3).unwrap(), b"payload");
        assert!(decode(&framed, M, 4).unwrap_err().contains("format"));
        assert!(decode(&framed, b"OTHER\0\0\x01", 3).is_err());
        let mut bad = framed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(decode(&bad, M, 3).unwrap_err().contains("checksum"));
        assert!(decode(b"short", M, 3).is_err());
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub").join("f.bin");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        let names: Vec<String> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["f.bin".to_string()]);
    }
}
