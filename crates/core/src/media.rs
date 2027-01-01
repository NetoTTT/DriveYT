use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Reads a local media file's duration in seconds; `None` when unknown or unsupported.
pub trait MediaProbe: Send + Sync {
    fn duration_secs(&self, path: &str) -> Option<f64>;
}

/// Pure-Rust probe for ISO-BMFF containers (MP4, MOV, M4V, 3GP).
#[derive(Debug, Default, Clone, Copy)]
pub struct Mp4Probe;

impl MediaProbe for Mp4Probe {
    fn duration_secs(&self, path: &str) -> Option<f64> {
        let mut f = File::open(Path::new(path)).ok()?;
        let len = f.metadata().ok()?.len();
        probe_mp4(&mut f, len)
    }
}

/// Probe that never knows the duration.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProbe;

impl MediaProbe for NoProbe {
    fn duration_secs(&self, _path: &str) -> Option<f64> {
        None
    }
}

struct BoxHeader {
    kind: [u8; 4],
    body_start: u64,
    end: u64,
}

fn read_header<R: Read + Seek>(r: &mut R, at: u64, limit: u64) -> Option<BoxHeader> {
    if at + 8 > limit {
        return None;
    }
    r.seek(SeekFrom::Start(at)).ok()?;
    let mut h = [0u8; 8];
    r.read_exact(&mut h).ok()?;
    let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
    let kind = [h[4], h[5], h[6], h[7]];
    let (size, header_len) = match size32 {
        0 => (limit - at, 8),
        1 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b).ok()?;
            (u64::from_be_bytes(b), 16)
        }
        s => (s, 8),
    };
    if size < header_len || at.checked_add(size)? > limit {
        return None;
    }
    Some(BoxHeader {
        kind,
        body_start: at + header_len,
        end: at + size,
    })
}

fn find_box<R: Read + Seek>(r: &mut R, start: u64, end: u64, kind: &[u8; 4]) -> Option<BoxHeader> {
    let mut at = start;
    while let Some(h) = read_header(r, at, end) {
        if &h.kind == kind {
            return Some(h);
        }
        at = h.end;
    }
    None
}

pub fn probe_mp4<R: Read + Seek>(r: &mut R, len: u64) -> Option<f64> {
    let ftyp = read_header(r, 0, len)?;
    if &ftyp.kind != b"ftyp"
        && &ftyp.kind != b"moov"
        && &ftyp.kind != b"mdat"
        && &ftyp.kind != b"wide"
    {
        return None;
    }
    let moov = find_box(r, 0, len, b"moov")?;
    let mvhd = find_box(r, moov.body_start, moov.end, b"mvhd")?;
    r.seek(SeekFrom::Start(mvhd.body_start)).ok()?;
    let mut vf = [0u8; 4];
    r.read_exact(&mut vf).ok()?;
    let (timescale, duration) = if vf[0] == 1 {
        let mut b = [0u8; 28];
        r.read_exact(&mut b).ok()?;
        (
            u32::from_be_bytes(b[16..20].try_into().ok()?) as u64,
            u64::from_be_bytes(b[20..28].try_into().ok()?),
        )
    } else {
        let mut b = [0u8; 16];
        r.read_exact(&mut b).ok()?;
        (
            u32::from_be_bytes(b[8..12].try_into().ok()?) as u64,
            u32::from_be_bytes(b[12..16].try_into().ok()?) as u64,
        )
    };
    if timescale == 0 || duration == 0 || duration == u32::MAX as u64 || duration == u64::MAX {
        return None;
    }
    Some(duration as f64 / timescale as f64)
}

#[cfg(test)]
pub(crate) mod fixtures {
    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn mvhd(version: u8, timescale: u32, duration: u64) -> Vec<u8> {
        let mut b = vec![version, 0, 0, 0];
        if version == 1 {
            b.extend_from_slice(&[0u8; 16]);
            b.extend_from_slice(&timescale.to_be_bytes());
            b.extend_from_slice(&duration.to_be_bytes());
        } else {
            b.extend_from_slice(&[0u8; 8]);
            b.extend_from_slice(&timescale.to_be_bytes());
            b.extend_from_slice(&(duration as u32).to_be_bytes());
        }
        b.extend_from_slice(&[0u8; 80]);
        bx(b"mvhd", &b)
    }

    /// Minimal MP4 with the moov box after mdat (as most cameras write it).
    pub fn mp4(version: u8, timescale: u32, duration: u64) -> Vec<u8> {
        let mut v = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
        v.extend(bx(b"free", &[]));
        v.extend(bx(b"mdat", &[0xAB; 64]));
        let mut moov = mvhd(version, timescale, duration);
        moov.extend(bx(b"trak", &[0u8; 16]));
        v.extend(bx(b"moov", &moov));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn probe(bytes: &[u8]) -> Option<f64> {
        probe_mp4(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn reads_v0_and_v1_mvhd() {
        assert_eq!(probe(&fixtures::mp4(0, 1000, 12_500)), Some(12.5));
        assert_eq!(
            probe(&fixtures::mp4(1, 90_000, 90_000 * 3600)),
            Some(3600.0)
        );
    }

    #[test]
    fn rejects_unknown_and_broken() {
        assert_eq!(probe(b""), None);
        assert_eq!(
            probe(&[0x1A, 0x45, 0xDF, 0xA3, 0, 0, 0, 0, 1, 2, 3, 4]),
            None
        );
        let mut cut = fixtures::mp4(0, 1000, 5000);
        cut.truncate(cut.len() - 40);
        assert_eq!(probe(&cut), None);
        assert_eq!(probe(&fixtures::mp4(0, 0, 5000)), None);
    }

    #[test]
    fn probes_real_files() {
        let dir = std::env::temp_dir().join(format!("driveyt-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("a.mp4");
        std::fs::write(&mp4, fixtures::mp4(0, 600, 1800)).unwrap();
        let txt = dir.join("b.mkv");
        std::fs::write(&txt, b"not a video").unwrap();
        assert_eq!(Mp4Probe.duration_secs(mp4.to_str().unwrap()), Some(3.0));
        assert_eq!(Mp4Probe.duration_secs(txt.to_str().unwrap()), None);
        assert_eq!(
            Mp4Probe.duration_secs(dir.join("missing.mp4").to_str().unwrap()),
            None
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
