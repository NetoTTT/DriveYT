use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const ID_LEN: usize = 32;
pub const TAG_PREFIX: &str = "dyt";
pub const LINE_PREFIX: &str = "dyt:";
const SAMPLE: u64 = 4 << 20;
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// First 160 bits of the hash as lowercase base32 without padding (32 chars).
pub fn encode_id(hash: &blake3::Hash) -> String {
    let bytes = &hash.as_bytes()[..20];
    let mut out = String::with_capacity(ID_LEN);
    let mut buf: u64 = 0;
    let mut bits = 0;
    for b in bytes {
        buf = (buf << 8) | u64::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buf >> bits) & 31) as usize] as char);
        }
    }
    out
}

pub fn is_valid_id(s: &str) -> bool {
    s.len() == ID_LEN && s.bytes().all(|b| ALPHABET.contains(&b))
}

pub fn content_id_of_file(path: &Path) -> std::io::Result<String> {
    let mut h = blake3::Hasher::new();
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(encode_id(&h.finalize()))
}

/// BLAKE3 over size (u64 LE) plus the first, middle and last 4 MiB; the whole file below 12 MiB.
pub fn fingerprint(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    let mut h = blake3::Hasher::new();
    h.update(&size.to_le_bytes());
    if size < 3 * SAMPLE {
        let mut all = Vec::with_capacity(size as usize);
        f.read_to_end(&mut all)?;
        h.update(&all);
    } else {
        let mut buf = vec![0u8; SAMPLE as usize];
        for start in [0, size / 2 - SAMPLE / 2, size - SAMPLE] {
            f.seek(SeekFrom::Start(start))?;
            f.read_exact(&mut buf)?;
            h.update(&buf);
        }
    }
    Ok(h.finalize().to_hex().to_string())
}

/// Hashes a file incrementally as upload progress advances.
pub struct StreamHasher {
    hasher: blake3::Hasher,
    offset: u64,
}

impl Default for StreamHasher {
    fn default() -> Self {
        Self {
            hasher: blake3::Hasher::new(),
            offset: 0,
        }
    }
}

impl StreamHasher {
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn feed_to(&mut self, path: &Path, to: u64) -> std::io::Result<()> {
        if to <= self.offset {
            return Ok(());
        }
        let mut f = File::open(path)?;
        f.seek(SeekFrom::Start(self.offset))?;
        let mut left = to - self.offset;
        let mut buf = vec![0u8; left.min(1 << 20) as usize];
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..n])?;
            self.hasher.update(&buf[..n]);
            left -= n as u64;
            self.offset += n as u64;
        }
        Ok(())
    }

    pub fn finish(&self) -> String {
        encode_id(&self.hasher.finalize())
    }
}

pub fn marker_tag(id: &str) -> String {
    format!("{TAG_PREFIX}{id}")
}

pub fn marker_line(id: &str) -> String {
    format!("{LINE_PREFIX}{id}")
}

pub fn id_from_tags<S: AsRef<str>>(tags: &[S]) -> Option<String> {
    tags.iter().find_map(|t| {
        let t = t.as_ref().trim();
        t.strip_prefix(TAG_PREFIX)
            .filter(|id| is_valid_id(id))
            .map(str::to_string)
    })
}

fn line_id(line: &str) -> Option<&str> {
    line.trim()
        .strip_prefix(LINE_PREFIX)
        .map(str::trim)
        .filter(|id| is_valid_id(id))
}

pub fn id_from_description(desc: &str) -> Option<String> {
    desc.lines().rev().find_map(line_id).map(str::to_string)
}

pub fn parse_marker<S: AsRef<str>>(tags: &[S], desc: &str) -> Option<String> {
    id_from_tags(tags).or_else(|| id_from_description(desc))
}

/// The description without any marker line, as the user edits it.
pub fn strip_marker(desc: &str) -> String {
    if !desc.lines().any(|l| line_id(l).is_some()) {
        return desc.to_string();
    }
    let kept: Vec<&str> = desc.lines().filter(|l| line_id(l).is_none()).collect();
    kept.join("\n").trim_end().to_string()
}

/// User description plus exactly one trailing marker line.
pub fn with_marker(desc: &str, id: &str) -> String {
    let body = strip_marker(desc);
    if body.trim().is_empty() {
        marker_line(id)
    } else {
        format!("{}\n\n{}", body.trim_end(), marker_line(id))
    }
}

pub fn with_marker_tag(tags: &[String], id: &str) -> Vec<String> {
    let tag = marker_tag(id);
    let mut out: Vec<String> = tags
        .iter()
        .filter(|t| id_from_tags(&[t.as_str()]).is_none())
        .cloned()
        .collect();
    out.push(tag);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("driveyt-id-{name}-{}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn id_is_32_lowercase_base32_chars() {
        let id = encode_id(&blake3::hash(b"hello"));
        assert_eq!(id.len(), ID_LEN);
        assert!(is_valid_id(&id));
        assert_eq!(encode_id(&blake3::hash(b"hello")), id);
        assert_ne!(encode_id(&blake3::hash(b"hellp")), id);
        let zero = blake3::Hash::from_bytes([0u8; 32]);
        assert_eq!(encode_id(&zero), "a".repeat(32));
        let ff = blake3::Hash::from_bytes([0xff; 32]);
        assert_eq!(encode_id(&ff), "7".repeat(32));
        assert!(!is_valid_id("ABC"));
        assert!(!is_valid_id(&"1".repeat(32)));
    }

    #[test]
    fn file_id_matches_stream_hasher() {
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let p = temp("stream", &data);
        let mut s = StreamHasher::default();
        for to in [7, 1 << 20, 2_500_000, 3_000_000] {
            s.feed_to(&p, to).unwrap();
        }
        assert_eq!(s.finish(), content_id_of_file(&p).unwrap());
        assert_eq!(s.finish(), encode_id(&blake3::hash(&data)));
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn fingerprint_small_file_hashes_size_and_whole_file() {
        let p = temp("fp-small", b"abc");
        let mut h = blake3::Hasher::new();
        h.update(&3u64.to_le_bytes());
        h.update(b"abc");
        assert_eq!(fingerprint(&p).unwrap(), h.finalize().to_hex().to_string());
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn fingerprint_large_file_samples_three_windows() {
        let size = 13 * (1u64 << 20) + 5;
        let data: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
        let p = temp("fp-large", &data);
        let s = SAMPLE as usize;
        let mid = (size / 2 - SAMPLE / 2) as usize;
        let mut h = blake3::Hasher::new();
        h.update(&size.to_le_bytes());
        h.update(&data[..s]);
        h.update(&data[mid..mid + s]);
        h.update(&data[data.len() - s..]);
        let fp = fingerprint(&p).unwrap();
        assert_eq!(fp, h.finalize().to_hex().to_string());

        let mut changed = data.clone();
        changed[(4 << 20) + 100_000] ^= 1;
        std::fs::write(&p, &changed).unwrap();
        assert_eq!(
            fingerprint(&p).unwrap(),
            fp,
            "unsampled byte is not in fingerprint"
        );
        assert_ne!(
            content_id_of_file(&p).unwrap(),
            encode_id(&blake3::hash(&data))
        );
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn marker_round_trip_and_no_duplicates() {
        let id = encode_id(&blake3::hash(b"x"));
        let d = with_marker("My video\n", &id);
        assert_eq!(d, format!("My video\n\ndyt:{id}"));
        assert_eq!(with_marker(&d, &id), d);
        assert_eq!(strip_marker(&d), "My video");
        assert_eq!(id_from_description(&d).as_deref(), Some(id.as_str()));
        assert_eq!(with_marker("", &id), format!("dyt:{id}"));
        assert_eq!(strip_marker("dyt:short"), "dyt:short");
        let tags = with_marker_tag(&["a".into(), marker_tag(&id)], &id);
        assert_eq!(tags, vec!["a".to_string(), format!("dyt{id}")]);
        assert_eq!(id_from_tags(&tags).as_deref(), Some(id.as_str()));
        assert_eq!(parse_marker::<&str>(&[], "nothing"), None);
    }
}
