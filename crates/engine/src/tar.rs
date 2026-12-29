//! Just enough of the tar format for container image archives
//! (ARCHITECTURE.md §6.6): `docker save` writes directories and regular
//! files, and `docker load` reads them back. Anything else in an archive
//! is refused. Headers are ustar; long names, which image archives do not
//! use, are read from PAX or GNU headers but never written.

/// The size of a header and of the blocks a file's data is padded to.
pub(crate) const BLOCK: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Header {
    Dir(String),
    File {
        path: String,
        size: u64,
    },
    /// A PAX header (`x`) or GNU long name (`L`) of `size` bytes, giving
    /// the next entry's path.
    LongName {
        pax: bool,
        size: u64,
    },
    /// A global PAX header (`g`): read and ignored.
    Global {
        size: u64,
    },
}

/// Reads one header block. `Ok(None)` for an all-zero block, the end.
pub(crate) fn read_header(block: &[u8; BLOCK]) -> Result<Option<Header>, String> {
    if block.iter().all(|&b| b == 0) {
        return Ok(None);
    }
    let stored = octal(&block[148..156])?;
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(b)
            }
        })
        .sum();
    if stored != sum {
        return Err("a header's checksum does not match".into());
    }
    let name = cstr(&block[0..100]);
    let prefix = if &block[257..262] == b"ustar" {
        cstr(&block[345..500])
    } else {
        String::new()
    };
    let path = if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    };
    let size = size(&block[124..136])?;
    Ok(Some(match block[156] {
        b'0' | 0 => Header::File { path, size },
        b'5' => Header::Dir(path),
        b'x' => Header::LongName { pax: true, size },
        b'L' => Header::LongName { pax: false, size },
        b'g' => Header::Global { size },
        t => {
            return Err(format!(
                "{path} is a kind of entry image archives do not hold ({:?})",
                char::from(t)
            ));
        }
    }))
}

/// The path a long-name header's data gives.
pub(crate) fn long_name(pax: bool, data: &[u8]) -> Result<String, String> {
    if !pax {
        return Ok(cstr(data));
    }
    // Records are "<length> <key>=<value>\n".
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or("a PAX record has no length")?;
        let len: usize = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&l| l > space && l <= rest.len())
            .ok_or("a PAX record's length is wrong")?;
        let record = &rest[space + 1..len];
        if let Some(value) = record.strip_prefix(b"path=") {
            let value = value.strip_suffix(b"\n").unwrap_or(value);
            return String::from_utf8(value.to_vec()).map_err(|_| "a path is not UTF-8".into());
        }
        rest = &rest[len..];
    }
    Err("a PAX header gives no path".into())
}

/// A ustar header for a directory (`size: None`) or a file. Times, owners
/// and modes are fixed: the runtime reads only names and contents.
pub(crate) fn header(path: &str, size: Option<u64>) -> Result<[u8; BLOCK], String> {
    let mut b = [0u8; BLOCK];
    let bytes = path.as_bytes();
    if bytes.len() > 100 {
        return Err(format!("{path} is too long a name to write"));
    }
    b[..bytes.len()].copy_from_slice(bytes);
    let mode: &[u8] = if size.is_some() {
        b"0000644\0"
    } else {
        b"0000755\0"
    };
    b[100..108].copy_from_slice(mode);
    b[108..116].copy_from_slice(b"0000000\0");
    b[116..124].copy_from_slice(b"0000000\0");
    let size_field = format!("{:011o}\0", size.unwrap_or(0));
    if size_field.len() != 12 {
        return Err(format!("{path} is too large to write"));
    }
    b[124..136].copy_from_slice(size_field.as_bytes());
    b[136..148].copy_from_slice(b"00000000000\0");
    b[156] = if size.is_some() { b'0' } else { b'5' };
    b[257..263].copy_from_slice(b"ustar\0");
    b[263..265].copy_from_slice(b"00");
    // The checksum is computed with its own field as spaces.
    b[148..156].copy_from_slice(b"        ");
    let sum: u64 = b.iter().map(|&x| u64::from(x)).sum();
    b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Ok(b)
}

/// The zero bytes after `size` bytes of data, up to a whole block.
pub(crate) fn padding(size: u64) -> usize {
    let rem = (size % BLOCK as u64) as usize;
    if rem == 0 { 0 } else { BLOCK - rem }
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn octal(field: &[u8]) -> Result<u64, String> {
    let text = cstr(field);
    let text = text.trim_matches(|c| c == ' ' || c == '\0');
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| format!("{text:?} is not an octal number"))
}

/// A size field: octal, or base-256 when its first byte's high bit is set.
fn size(field: &[u8]) -> Result<u64, String> {
    if field[0] & 0x80 == 0 {
        return octal(field);
    }
    let mut n: u64 = u64::from(field[0] & 0x7f);
    for &b in &field[1..] {
        n = n
            .checked_mul(256)
            .and_then(|n| n.checked_add(u64::from(b)))
            .ok_or("a size is too large")?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_written_are_read_back() {
        let f = header("blobs/sha256/abc", Some(1234)).unwrap();
        assert_eq!(
            read_header(&f).unwrap(),
            Some(Header::File {
                path: "blobs/sha256/abc".into(),
                size: 1234
            })
        );
        let d = header("blobs/", None).unwrap();
        assert_eq!(read_header(&d).unwrap(), Some(Header::Dir("blobs/".into())));
        assert_eq!(read_header(&[0; BLOCK]).unwrap(), None);
    }

    #[test]
    fn a_corrupt_header_is_refused() {
        let mut f = header("index.json", Some(1)).unwrap();
        f[0] = b'X';
        assert!(read_header(&f).unwrap_err().contains("checksum"));
    }

    #[test]
    fn a_symlink_is_refused() {
        let mut f = header("layer.tar", Some(0)).unwrap();
        f[156] = b'2';
        f[148..156].copy_from_slice(b"        ");
        let sum: u64 = f.iter().map(|&x| u64::from(x)).sum();
        f[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(read_header(&f).unwrap_err().contains("layer.tar"));
    }

    #[test]
    fn a_pax_path_is_read() {
        let rec = "30 path=a/very/long/name.json\n";
        assert_eq!(rec.len(), 30);
        assert_eq!(
            long_name(true, rec.as_bytes()).unwrap(),
            "a/very/long/name.json"
        );
    }

    #[test]
    fn padding_fills_the_last_block() {
        assert_eq!(padding(0), 0);
        assert_eq!(padding(1), 511);
        assert_eq!(padding(512), 0);
    }
}
