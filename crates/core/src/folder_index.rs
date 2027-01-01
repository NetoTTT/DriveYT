//! Folder tree stored as text in the description of private "DriveYT index" playlists.

pub const PART_LIMIT: usize = 4900;
pub const TITLE: &str = "DriveYT index";
const VERSION: &str = "dyt1";
const KEY_ALPHABET: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_key(mut n: u64) -> String {
    let mut out = Vec::new();
    loop {
        out.push(KEY_ALPHABET[(n % 62) as usize]);
        n /= 62;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

pub fn decode_key(s: &str) -> Option<u64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.bytes().try_fold(0u64, |acc, b| {
        let d = KEY_ALPHABET.iter().position(|c| *c == b)? as u64;
        acc.checked_mul(62)?.checked_add(d)
    })
}

pub fn is_valid_key(s: &str) -> bool {
    decode_key(s).is_some()
}

pub fn part_title(part: usize) -> String {
    if part <= 1 {
        TITLE.to_string()
    } else {
        format!("{TITLE} {part}")
    }
}

pub fn is_index_title(title: &str) -> bool {
    match title.strip_prefix(TITLE) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix(' ')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub depth: usize,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub compressed: bool,
    pub part: usize,
    pub total: usize,
}

pub fn parse_header(desc: &str) -> Option<Header> {
    let first = desc.lines().next()?.trim();
    let (tag, nums) = first.split_once(' ')?;
    let compressed = match tag.strip_prefix(VERSION)? {
        "" => false,
        "z" => true,
        _ => return None,
    };
    let (n, m) = nums.trim().split_once('/')?;
    let (part, total) = (n.parse().ok()?, m.parse().ok()?);
    (part >= 1 && part <= total).then_some(Header {
        compressed,
        part,
        total,
    })
}

fn header(compressed: bool, part: usize, total: usize) -> String {
    let z = if compressed { "z" } else { "" };
    format!("{VERSION}{z} {part}/{total}")
}

pub fn escape_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '<' => out.push_str("\\l"),
            '>' => out.push_str("\\g"),
            c => out.push(c),
        }
    }
    out
}

pub fn unescape_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('l') => out.push('<'),
            Some('g') => out.push('>'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

fn entry_line(e: &IndexEntry) -> String {
    format!("{}{} {}", ".".repeat(e.depth), e.key, escape_name(&e.name))
}

fn parse_line(line: &str) -> Option<IndexEntry> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let rest = line.trim_start_matches('.');
    let depth = line.len() - rest.len();
    let (key, name) = rest.split_once(' ')?;
    is_valid_key(key).then(|| IndexEntry {
        depth,
        key: key.to_string(),
        name: unescape_name(name),
    })
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn pack_plain(lines: &[String], limit: usize) -> Vec<Vec<&str>> {
    let mut digits = 1;
    loop {
        let head = char_len(&header(false, 1, 1)) + 2 * (digits - 1);
        let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
        let mut used = head;
        for l in lines {
            let n = char_len(l) + 1;
            let cur = parts.last_mut().unwrap();
            if !cur.is_empty() && used + n > limit {
                parts.push(vec![l]);
                used = head + n;
            } else {
                cur.push(l);
                used += n;
            }
        }
        if parts.len().to_string().len() <= digits {
            return parts;
        }
        digits = parts.len().to_string().len();
    }
}

/// Parts of the index, each at most `limit` characters (a single over-long folder line excepted).
pub fn encode_with_limit(entries: &[IndexEntry], limit: usize) -> Vec<String> {
    let lines: Vec<String> = entries.iter().map(entry_line).collect();
    let groups = pack_plain(&lines, limit);
    let m = groups.len();
    let plain: Vec<String> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let mut s = header(false, i + 1, m);
            for l in g {
                s.push('\n');
                s.push_str(l);
            }
            s
        })
        .collect();
    if entries.is_empty() {
        return plain;
    }
    let packed = b64_encode(&miniz_oxide::deflate::compress_to_vec_zlib(
        lines.join("\n").as_bytes(),
        9,
    ));
    let mut digits = 1;
    let compressed = loop {
        let chunk = limit.saturating_sub(char_len(&header(true, 1, 1)) + 2 * (digits - 1) + 1);
        let chunks: Vec<&str> = packed
            .as_bytes()
            .chunks(chunk.max(1))
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect();
        let n = chunks.len();
        if n.to_string().len() > digits {
            digits = n.to_string().len();
            continue;
        }
        break chunks
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{}\n{c}", header(true, i + 1, n)))
            .collect::<Vec<_>>();
    };
    let total = |v: &[String]| v.iter().map(|s| char_len(s)).sum::<usize>();
    if total(&compressed) < total(&plain) {
        compressed
    } else {
        plain
    }
}

pub fn encode(entries: &[IndexEntry]) -> Vec<String> {
    encode_with_limit(entries, PART_LIMIT)
}

/// Rebuilds the entries from every part (any order). `None` unless parts 1..=m of one write exist.
pub fn decode<S: AsRef<str>>(parts: &[S]) -> Option<Vec<IndexEntry>> {
    let mut found: Vec<(Header, &str)> = parts
        .iter()
        .filter_map(|p| parse_header(p.as_ref()).map(|h| (h, p.as_ref())))
        .collect();
    let first = found.iter().find(|(h, _)| h.part == 1)?.0;
    found.retain(|(h, _)| h.total == first.total && h.compressed == first.compressed);
    found.sort_by_key(|(h, _)| h.part);
    found.dedup_by_key(|(h, _)| h.part);
    if found.len() != first.total {
        return None;
    }
    let bodies = found
        .iter()
        .map(|(_, p)| p.split_once('\n').map_or("", |(_, b)| b));
    let text = if first.compressed {
        let joined: String = bodies
            .flat_map(|b| b.chars().filter(|c| !c.is_whitespace()))
            .collect();
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&b64_decode(&joined)?).ok()?;
        String::from_utf8(raw).ok()?
    } else {
        bodies.collect::<Vec<_>>().join("\n")
    };
    Some(text.split('\n').filter_map(parse_line).collect())
}

/// (key, parent key, name) in DFS order; depth jumps attach to the deepest open folder.
pub fn with_parents(entries: &[IndexEntry]) -> Vec<(String, Option<String>, String)> {
    let mut stack: Vec<&str> = Vec::new();
    entries
        .iter()
        .map(|e| {
            stack.truncate(e.depth.min(stack.len()));
            let parent = stack.last().map(|s| s.to_string());
            stack.push(&e.key);
            (e.key.clone(), parent, e.name.clone())
        })
        .collect()
}

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for b in s.bytes() {
        let v = B64.iter().position(|c| *c == b)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(depth: usize, key: &str, name: &str) -> IndexEntry {
        IndexEntry {
            depth,
            key: key.into(),
            name: name.into(),
        }
    }

    #[test]
    fn keys_are_base62_and_round_trip() {
        assert_eq!(encode_key(0), "0");
        assert_eq!(encode_key(61), "Z");
        assert_eq!(encode_key(62), "10");
        assert_eq!(encode_key(3843), "ZZ");
        for n in [0, 1, 61, 62, 3843, 3844, 1 << 40, u64::MAX] {
            assert_eq!(decode_key(&encode_key(n)), Some(n));
        }
        assert_eq!(decode_key(""), None);
        assert_eq!(decode_key("01"), None);
        assert_eq!(decode_key("a-b"), None);
    }

    #[test]
    fn spec_example_is_plain() {
        let entries = vec![
            e(0, "0", "Deadlock"),
            e(1, "1", "Clips"),
            e(2, "2", "Best"),
            e(0, "3", "Roblox"),
        ];
        let parts = encode(&entries);
        assert_eq!(
            parts,
            vec!["dyt1 1/1\n0 Deadlock\n.1 Clips\n..2 Best\n3 Roblox".to_string()]
        );
        assert_eq!(decode(&parts), Some(entries.clone()));
        let tree = with_parents(&entries);
        assert_eq!(tree[2].1.as_deref(), Some("1"));
        assert_eq!(tree[3].1, None);
    }

    #[test]
    fn empty_tree_round_trips() {
        let parts = encode(&[]);
        assert_eq!(parts, vec!["dyt1 1/1".to_string()]);
        assert_eq!(decode(&parts), Some(vec![]));
    }

    #[test]
    fn escaping_and_unicode() {
        let entries = vec![
            e(0, "a", "line1\nline2"),
            e(1, "b", r"back\slash \n literal"),
            e(1, "c", "ção 日本語 🎮 <b>"),
            e(2, "d", "trailing\\"),
            e(0, "e", " spaced  name "),
        ];
        let parts = encode(&entries);
        assert!(parts.iter().all(|p| !p.contains('<') && !p.contains('>')));
        assert_eq!(decode(&parts), Some(entries));
        assert_eq!(unescape_name(&escape_name("\r\\x")), "\r\\x");
    }

    #[test]
    fn decoder_ignores_unknown_lines_and_orders_parts() {
        let text = "dyt1 1/1\n-- comment\n0 A\n# note\n.1 B\n..\n.bad-key X\n";
        assert_eq!(decode(&[text]), Some(vec![e(0, "0", "A"), e(1, "1", "B")]));
        assert_eq!(decode(&["not an index"]), None);
        assert_eq!(decode(&["dyt1 2/2\n1 B"]), None);
        assert_eq!(
            decode(&["dyt1 2/2\n1 B", "dyt1 1/2\n0 A", "dyt1 1/1\n9 stale"]),
            Some(vec![e(0, "0", "A"), e(0, "1", "B")])
        );
        assert_eq!(decode(&["dyt2 1/1\n0 A"]), None);
    }

    #[test]
    fn deep_tree_round_trips() {
        let entries: Vec<IndexEntry> = (0..300)
            .map(|i| e(i, &encode_key(i as u64), &format!("level {i}")))
            .collect();
        let parts = encode(&entries);
        assert!(parts.iter().all(|p| p.chars().count() <= PART_LIMIT));
        assert_eq!(decode(&parts), Some(entries.clone()));
        let tree = with_parents(&entries);
        assert_eq!(tree[299].1.as_deref(), Some(encode_key(298).as_str()));
    }

    fn big_tree(n: u64) -> Vec<IndexEntry> {
        (0..n)
            .map(|i| {
                e(
                    (i % 4) as usize,
                    &encode_key(i * 7919 % 100_000),
                    &format!("Folder {i} {:x}", i.wrapping_mul(2654435761) % 0xffffff),
                )
            })
            .collect()
    }

    #[test]
    fn thousand_folders_round_trip() {
        let entries = big_tree(1000);
        let parts = encode(&entries);
        assert!(parts.iter().all(|p| p.chars().count() <= PART_LIMIT));
        let h = parse_header(&parts[0]).unwrap();
        assert_eq!(h.total, parts.len());
        assert_eq!(decode(&parts), Some(entries));
    }

    #[test]
    fn multi_part_split_plain_and_compressed() {
        let entries: Vec<IndexEntry> = (0..200)
            .map(|i| e(0, &encode_key(i), &format!("🎮{}", encode_key(i * 104729))))
            .collect();
        let parts = encode_with_limit(&entries, 300);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.chars().count() <= 300));
        for (i, p) in parts.iter().enumerate() {
            let h = parse_header(p).unwrap();
            assert_eq!((h.part, h.total), (i + 1, parts.len()));
        }
        let mut shuffled = parts.clone();
        shuffled.reverse();
        assert_eq!(decode(&shuffled), Some(entries.clone()));

        let repetitive: Vec<IndexEntry> = (0..400)
            .map(|i| e(1, &encode_key(i), "Same long folder name repeated"))
            .collect();
        let parts = encode_with_limit(&repetitive, 300);
        assert!(parse_header(&parts[0]).unwrap().compressed);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.chars().count() <= 300));
        assert_eq!(decode(&parts), Some(repetitive));
    }

    #[test]
    fn compressed_only_when_shorter() {
        let small = vec![e(0, "0", "A")];
        assert!(!parse_header(&encode(&small)[0]).unwrap().compressed);
        let rep: Vec<IndexEntry> = (0..100)
            .map(|i| e(0, &encode_key(i), "Repeated name"))
            .collect();
        let parts = encode(&rep);
        assert!(parts[0].starts_with("dyt1z 1/1\n"));
        assert_eq!(decode(&parts), Some(rep));
    }

    #[test]
    fn index_titles() {
        assert_eq!(part_title(1), "DriveYT index");
        assert_eq!(part_title(3), "DriveYT index 3");
        assert!(is_index_title("DriveYT index"));
        assert!(is_index_title("DriveYT index 12"));
        assert!(!is_index_title("DriveYT indexes"));
        assert!(!is_index_title("DriveYT index x"));
    }

    #[test]
    fn base64_round_trip() {
        for n in 0..20 {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + 5) as u8).collect();
            assert_eq!(b64_decode(&b64_encode(&data)), Some(data));
        }
        assert_eq!(b64_encode(b"Man"), "TWFu");
        assert_eq!(b64_encode(b"M"), "TQ==");
    }
}
