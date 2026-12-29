//! gzip for saved logs (ARCHITECTURE.md §5.2): readable with `gunzip`.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;

use crate::{CasError, Result};

/// One gzip member at the default level.
pub fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::with_capacity(bytes.len() / 4), Compression::default());
    // Writing to a Vec cannot fail.
    let _ = enc.write_all(bytes);
    enc.finish().unwrap_or_default()
}

/// Decompresses gzip. Bytes without the gzip magic are returned as they
/// are: an HTTP client may already have decoded a `Content-Encoding: gzip`
/// object. The caller's fingerprint check covers both paths.
pub fn decompress(bytes: &[u8]) -> Result<Vec<u8>> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(bytes.to_vec());
    }
    let mut out = Vec::new();
    MultiGzDecoder::new(bytes)
        .read_to_end(&mut out)
        .map_err(|e| CasError::io("gunzip", "saved log", e))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn compress_round_trips() {
        let text = b"hello\nworld\n".repeat(100);
        let gz = compress(&text);
        assert!(gz.len() < text.len());
        assert_eq!(decompress(&gz).unwrap(), text);
        assert_eq!(decompress(b"plain").unwrap(), b"plain");
    }
}
