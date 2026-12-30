//! Natural / series sequence queue auto-ordering.
//!
//! When multiple files belonging to a series or numbered sequence (e.g., TV episodes like
//! `Narco-Saints.E06...`, `E05`, `E01..E04`, `S01E02`, `Part 3`, `01 - Intro.mp4`,
//! `movie.7z.002`, or `img_10.jpg`) sit in a queue out of order, [`reorganize_queue`] puts
//! them into ascending sequence order **without assigning priority tags** and while preserving
//! the relative slots of unrelated files and keeping any manually priority-tagged items (1..=9)
//! first in tag order.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

/// Extracted sequence identity and sort key for a filename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceKey {
    /// Normalized series/group identifier shared by sibling items.
    pub series: String,
    /// Primary sequence number (e.g., season number, or 0 when absent).
    pub major: u32,
    /// Secondary sequence number (e.g., episode, part, or volume number).
    pub minor: u32,
}

static RE_SEASON_EP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\(])s(\d{1,3})[\s._-]*e(\d{1,4})(?:$|[\s._\-\]\)])").unwrap()
});
static RE_NXN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\(])(\d{1,2})x(\d{1,4})(?:$|[\s._\-\]\)])").unwrap()
});
static RE_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\(])(?:episode|ep|e)[\s._-]*(\d{1,4})(?:$|[\s._\-\]\)])")
        .unwrap()
});
static RE_PART_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s._\-\[\(])(?:part|pt|chapter|chap|ch|volume|vol|disc|disk|cd|track|lesson|lecture|lec|module|mod|unit)[\s._-]*(\d{1,4})(?:$|[\s._\-\]\)])",
    )
    .unwrap()
});
static RE_PART_RAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(.*)\.part(\d{1,4})\.rar$").unwrap());
static RE_NUMERIC_EXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(.*)\.(\d{3})$").unwrap());
static RE_RAR_VOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*)\.r(\d{2})$").unwrap());
static RE_LEADING_NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\[\(]?(\d{1,4})[\]\)]?[\s._-]+").unwrap());

/// Known technical tokens whose digits must never be treated as a varying sequence slot.
const TECH_TOKENS: &[&str] = &[
    "1080p", "720p", "2160p", "1440p", "480p", "360p", "576p", "4k", "8k", "av1", "h264", "h265",
    "x264", "x265", "10bit", "8bit", "12bit", "5.1", "7.1", "2.0", "2.1", "mp4", "mp3", "m4a",
    "m4v", "7z", "aac2", "ddp5", "dd5", "hevc", "avc", "vp9", "hdr10",
];

fn normalize_series(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

fn split_ext(file_name: &str) -> (&str, &str) {
    match file_name.rfind('.') {
        Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot + 1..]),
        _ => (file_name, ""),
    }
}

fn series_for_match(stem: &str, start: usize, end: usize) -> String {
    let prefix = normalize_series(&stem[..start]);
    if !prefix.is_empty() {
        return prefix;
    }
    // Fallback when token sits at the beginning of the filename.
    let mut stripped = String::with_capacity(stem.len());
    stripped.push_str(&stem[..start]);
    stripped.push(' ');
    stripped.push_str(&stem[end..]);
    normalize_series(&stripped)
}

/// Attempt to extract a structured series + sequence key from `file_name`.
pub fn extract_sequence(file_name: &str) -> Option<SequenceKey> {
    let name = file_name.trim();
    if name.is_empty() {
        return None;
    }

    // Split archive volumes first (before stripping a single extension).
    if let Some(caps) = RE_PART_RAR.captures(name) {
        let base = normalize_series(caps.get(1)?.as_str());
        let vol: u32 = caps.get(2)?.as_str().parse().ok()?;
        return Some(SequenceKey {
            series: format!("__rar_part__:{base}"),
            major: 0,
            minor: vol,
        });
    }
    if let Some(caps) = RE_NUMERIC_EXT.captures(name) {
        let base = normalize_series(caps.get(1)?.as_str());
        let vol: u32 = caps.get(2)?.as_str().parse().ok()?;
        return Some(SequenceKey {
            series: format!("__num_ext__:{base}"),
            major: 0,
            minor: vol,
        });
    }
    if let Some(caps) = RE_RAR_VOL.captures(name) {
        let base = normalize_series(caps.get(1)?.as_str());
        let vol: u32 = caps.get(2)?.as_str().parse().ok()?;
        return Some(SequenceKey {
            series: format!("__rar_r__:{base}"),
            major: 0,
            minor: vol,
        });
    }

    let (stem, ext) = split_ext(name);

    // 1. Season + Episode (S01E02)
    if let Some(caps) = RE_SEASON_EP.captures(stem) {
        let m = caps.get(0)?;
        let season: u32 = caps.get(1)?.as_str().parse().ok()?;
        let ep: u32 = caps.get(2)?.as_str().parse().ok()?;
        let series = series_for_match(stem, m.start(), m.end());
        return Some(SequenceKey {
            series,
            major: season,
            minor: ep,
        });
    }

    // 2. NxNN (1x02), ignoring video resolutions like 1920x1080 or 1280x720
    if let Some(caps) = RE_NXN.captures(stem) {
        let m = caps.get(0)?;
        let a: u32 = caps.get(1)?.as_str().parse().ok()?;
        let b: u32 = caps.get(2)?.as_str().parse().ok()?;
        if a < 100 && b < 240 {
            let series = series_for_match(stem, m.start(), m.end());
            return Some(SequenceKey {
                series,
                major: a,
                minor: b,
            });
        }
    }

    // 3. Episode token (E06, Ep02, Episode 3)
    if let Some(caps) = RE_EPISODE.captures(stem) {
        let m = caps.get(0)?;
        let ep: u32 = caps.get(1)?.as_str().parse().ok()?;
        let series = series_for_match(stem, m.start(), m.end());
        if !series.is_empty() {
            return Some(SequenceKey {
                series,
                major: 0,
                minor: ep,
            });
        }
    }

    // 4. Part / Chapter / Volume / Disc / Track / Lesson / Lecture / Module / Unit
    if let Some(caps) = RE_PART_TOKEN.captures(stem) {
        let m = caps.get(0)?;
        let num: u32 = caps.get(1)?.as_str().parse().ok()?;
        let series = series_for_match(stem, m.start(), m.end());
        if !series.is_empty() {
            return Some(SequenceKey {
                series,
                major: 0,
                minor: num,
            });
        }
    }

    // 5. Leading number (`01 - Intro.mp4`)
    if let Some(caps) = RE_LEADING_NUM.captures(stem) {
        let num: u32 = caps.get(1)?.as_str().parse().ok()?;
        return Some(SequenceKey {
            series: format!("__leading__:{}", ext.to_ascii_lowercase()),
            major: 0,
            minor: num,
        });
    }

    None
}

/// Tokenized filename for the general varying-number fallback (e.g., `img_1.jpg`, `img_10.jpg`).
#[derive(Clone, Debug)]
enum Span {
    Text(String),
    Num(u64),
    /// A number belonging to a technical token or too long (>6 digits): treated as literal text.
    Fixed(String),
}

fn is_tech_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    // Expand to enclosing word token (`[A-Za-z0-9.]*`).
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'.';
    let mut lo = start;
    while lo > 0 && is_word(bytes[lo - 1]) {
        lo -= 1;
    }
    let mut hi = end;
    while hi < bytes.len() && is_word(bytes[hi]) {
        hi += 1;
    }
    let tok = String::from_utf8_lossy(&bytes[lo..hi]).to_ascii_lowercase();
    if TECH_TOKENS.contains(&tok.as_str()) {
        return true;
    }
    // Also check without trailing dots or exact match around the digit span (e.g. `1080p` inside `a.1080p.b`).
    let mut lo2 = start;
    while lo2 > 0 && bytes[lo2 - 1].is_ascii_alphanumeric() {
        lo2 -= 1;
    }
    let mut hi2 = end;
    while hi2 < bytes.len() && bytes[hi2].is_ascii_alphanumeric() {
        hi2 += 1;
    }
    let tok2 = String::from_utf8_lossy(&bytes[lo2..hi2]).to_ascii_lowercase();
    TECH_TOKENS.contains(&tok2.as_str())
}

fn tokenize_for_fallback(file_name: &str) -> Vec<Span> {
    let bytes = file_name.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let len = i - start;
            let raw = &file_name[start..i];
            if len > 6 || is_tech_boundary(bytes, start, i) {
                spans.push(Span::Fixed(raw.to_owned()));
            } else if let Ok(v) = raw.parse::<u64>() {
                spans.push(Span::Num(v));
            } else {
                spans.push(Span::Fixed(raw.to_owned()));
            }
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_digit() {
                i += file_name[i..].chars().next().map_or(1, char::len_utf8);
            }
            spans.push(Span::Text(file_name[start..i].to_ascii_lowercase()));
        }
    }
    spans
}

fn skeleton_of(spans: &[Span]) -> (String, Vec<u64>) {
    let mut skel = String::new();
    let mut nums = Vec::new();
    for s in spans {
        match s {
            Span::Text(t) | Span::Fixed(t) => skel.push_str(t),
            Span::Num(n) => {
                skel.push('#');
                nums.push(*n);
            }
        }
    }
    (skel, nums)
}

/// Natural ASCII case-insensitive comparison used as a stable tie-breaker.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let (si, sj) = (i, j);
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na = a[si..i].trim_start_matches('0');
            let nb = b[sj..j].trim_start_matches('0');
            let ord = na
                .len()
                .cmp(&nb.len())
                .then_with(|| na.cmp(nb))
                .then_with(|| (i - si).cmp(&(j - sj)));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ca = a[i..].chars().next().unwrap();
            let cb = b[j..].chars().next().unwrap();
            let ord = ca
                .to_ascii_lowercase()
                .cmp(&cb.to_ascii_lowercase())
                .then_with(|| ca.cmp(&cb));
            if ord != Ordering::Equal {
                return ord;
            }
            i += ca.len_utf8();
            j += cb.len_utf8();
        }
    }
    ab.len().cmp(&bb.len())
}

/// Reorganize a queue's item IDs in place:
/// 1. Manually priority-tagged items (`priority_tag.is_some()`) always come first in ascending
///    tag order (`1..=9`).
/// 2. Among untagged items, detected series / numbered sequences (with >= 2 items and >= 2
///    distinct sequence numbers) are sorted into ascending sequence order inside the exact slot
///    indices those items already occupied, leaving unrelated items in place.
/// 3. Priority tags are never assigned or modified.
pub fn reorganize_queue<F>(items: &mut [u64], lookup: F)
where
    F: Fn(u64) -> Option<(String, Option<u8>)>,
{
    if items.len() < 2 {
        return;
    }

    let mut tagged: Vec<(u8, usize, u64)> = Vec::new();
    let mut untagged: Vec<(u64, String)> = Vec::new();

    for (orig_idx, &id) in items.iter().enumerate() {
        match lookup(id) {
            Some((_name, Some(tag))) => tagged.push((tag, orig_idx, id)),
            Some((name, None)) => untagged.push((id, name)),
            None => untagged.push((id, String::new())),
        }
    }

    tagged.sort_by_key(|&(tag, orig_idx, _)| (tag, orig_idx));

    // Pass 1: explicit sequence keys (SxxEyy, Exx, Part N, split archives, leading numbers).
    let mut groups: BTreeMap<String, Vec<(usize, u32, u32)>> = BTreeMap::new();
    let mut unmatched: Vec<usize> = Vec::new();
    for (idx, (_, name)) in untagged.iter().enumerate() {
        if let Some(key) = extract_sequence(name) {
            groups
                .entry(key.series)
                .or_default()
                .push((idx, key.major, key.minor));
        } else {
            unmatched.push(idx);
        }
    }

    for members in groups.values() {
        if members.len() < 2 {
            continue;
        }
        let distinct: HashSet<(u32, u32)> = members.iter().map(|&(_, mj, mn)| (mj, mn)).collect();
        if distinct.len() < 2 {
            continue;
        }
        let mut slots: Vec<usize> = members.iter().map(|&(idx, _, _)| idx).collect();
        slots.sort_unstable();
        let mut ordered: Vec<(u32, u32, u64, String)> = members
            .iter()
            .map(|&(idx, mj, mn)| (mj, mn, untagged[idx].0, untagged[idx].1.clone()))
            .collect();
        ordered.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| natural_cmp(&a.3, &b.3))
        });
        for (slot, (_, _, id, name)) in slots.into_iter().zip(ordered) {
            untagged[slot] = (id, name);
        }
    }

    // Pass 2: general varying-number fallback for remaining unmatched items sharing a skeleton
    // and differing in exactly one numeric slot (e.g., `img_10.jpg`, `img_2.jpg`, `img_1.jpg`).
    let mut by_skel: BTreeMap<String, Vec<(usize, Vec<u64>)>> = BTreeMap::new();
    for idx in unmatched {
        let spans = tokenize_for_fallback(unmatched_name(&untagged, idx));
        let (skel, nums) = skeleton_of(&spans);
        if !nums.is_empty() {
            by_skel.entry(skel).or_default().push((idx, nums));
        }
    }

    for members in by_skel.values() {
        if members.len() < 2 {
            continue;
        }
        let arity = members[0].1.len();
        if members.iter().any(|(_, nums)| nums.len() != arity) {
            continue;
        }
        let varying: Vec<usize> = (0..arity)
            .filter(|&pos| {
                let first = members[0].1[pos];
                members.iter().any(|(_, nums)| nums[pos] != first)
            })
            .collect();
        if varying.len() != 1 {
            continue;
        }
        let pos = varying[0];
        let mut slots: Vec<usize> = members.iter().map(|&(idx, _)| idx).collect();
        slots.sort_unstable();
        let mut ordered: Vec<(u64, u64, String)> = members
            .iter()
            .map(|(idx, nums)| (nums[pos], untagged[*idx].0, untagged[*idx].1.clone()))
            .collect();
        ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.2, &b.2)));
        for (slot, (_, id, name)) in slots.into_iter().zip(ordered) {
            untagged[slot] = (id, name);
        }
    }

    let mut out_pos = 0;
    for (_, _, id) in tagged {
        items[out_pos] = id;
        out_pos += 1;
    }
    for (id, _) in untagged {
        items[out_pos] = id;
        out_pos += 1;
    }
}

#[inline]
fn unmatched_name(untagged: &[(u64, String)], idx: usize) -> &str {
    &untagged[idx].1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn run(entries: &[(u64, &str, Option<u8>)]) -> Vec<u64> {
        let map: HashMap<u64, (String, Option<u8>)> = entries
            .iter()
            .map(|&(id, name, tag)| (id, (name.to_owned(), tag)))
            .collect();
        let mut ids: Vec<u64> = entries.iter().map(|&(id, _, _)| id).collect();
        reorganize_queue(&mut ids, |id| map.get(&id).cloned());
        ids
    }

    #[test]
    fn reorders_narco_saints_screenshot_example() {
        let entries = [
            (6, "Narco-Saints.E06.END.NF.e-subs.av1.1080p-SiN.mkv", None),
            (5, "Narco-Saints.E05.NF.e-subs.av1.1080p-SiN.mkv", None),
            (1, "Narco-Saints.E01.NF.e-subs.av1.1080p-SiN.mkv", None),
            (2, "Narco-Saints.E02.NF.e-subs.av1.1080p-SiN.mkv", None),
            (3, "Narco-Saints.E03.NF.e-subs.av1.1080p-SiN.mkv", None),
            (4, "Narco-Saints.E04.NF.e-subs.av1.1080p-SiN.mkv", None),
        ];
        assert_eq!(run(&entries), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn reorders_season_and_episode() {
        let entries = [
            (4, "Show.S02E01.1080p.mkv", None),
            (3, "Show.S01E10.1080p.mkv", None),
            (2, "Show.S01E02.1080p.mkv", None),
            (1, "Show.S01E01.1080p.mkv", None),
        ];
        assert_eq!(run(&entries), vec![1, 2, 3, 4]);
    }

    #[test]
    fn reorders_parts_leading_numbers_and_split_archives() {
        assert_eq!(
            run(&[
                (3, "Course Part 3.mp4", None),
                (1, "Course Part 1.mp4", None),
                (2, "Course Part 2.mp4", None),
            ]),
            vec![1, 2, 3]
        );
        assert_eq!(
            run(&[
                (3, "03 - Summary.mp4", None),
                (1, "01 - Intro.mp4", None),
                (2, "02 - Basics.mp4", None),
            ]),
            vec![1, 2, 3]
        );
        assert_eq!(
            run(&[
                (3, "movie.7z.003", None),
                (1, "movie.7z.001", None),
                (2, "movie.7z.002", None),
            ]),
            vec![1, 2, 3]
        );
        assert_eq!(
            run(&[
                (3, "backup.part03.rar", None),
                (1, "backup.part01.rar", None),
                (2, "backup.part02.rar", None),
            ]),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn reorders_general_varying_number_fallback() {
        assert_eq!(
            run(&[
                (10, "img_10.jpg", None),
                (2, "img_2.jpg", None),
                (1, "img_1.jpg", None),
            ]),
            vec![1, 2, 10]
        );
    }

    #[test]
    fn preserves_unrelated_positions_and_manual_priority_tags() {
        let entries = [
            (99, "readme.pdf", None),
            (3, "Narco-Saints.E03.mkv", None),
            (50, "urgent.zip", Some(2)),
            (88, "notes.txt", None),
            (1, "Narco-Saints.E01.mkv", None),
            (40, "first.iso", Some(1)),
            (2, "Narco-Saints.E02.mkv", None),
        ];
        // Tagged first (40 -> tag 1, 50 -> tag 2); then untagged with readme.pdf & notes.txt
        // keeping their exact relative slots and E01, E02, E03 sorted into the series slots.
        assert_eq!(run(&entries), vec![40, 50, 99, 1, 88, 2, 3]);
    }

    #[test]
    fn ignores_technical_numbers_without_sequence() {
        let entries = [
            (1, "movie.x265.1080p.mkv", None),
            (2, "movie.x264.720p.mkv", None),
        ];
        assert_eq!(run(&entries), vec![1, 2]);
    }
}
