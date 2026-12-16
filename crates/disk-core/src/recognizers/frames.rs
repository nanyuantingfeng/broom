//! Finds folders of rendered frames (`00000.jpg … 07303.jpg`) whose final video already
//! exists. Only the frame folder itself is offered, never its parent: render folders often hold
//! paid TTS audio and stills next to the frames.
//!
//! A video counts as the final only if its frame count matches almost exactly, it is not inside
//! another project, and no other frame folder sits closer to it.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};

use crate::fastscan::{F_COLLAPSED, F_DETACHED, F_DIR, F_FILE, F_PACKAGE, M_VIDEO_FILE};
use crate::fmt::{self, l};
use crate::guards;
use crate::model::{ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier};
use crate::paths;
use crate::tree::{NodeID, ScanTree};

use super::project::ProjectRecognizer;

#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    pub path: String,
    pub count: usize,
    pub ext: String,
    pub width: u32,
    pub height: u32,
    pub newest: Option<f64>,
}

pub struct FrameSequenceRecognizer;

const VIDEO_EXTS: [&str; 5] = ["mp4", "mov", "m4v", "mkv", "webm"];

impl FrameSequenceRecognizer {
    pub fn recognize(ctx: &RecognizeContext) -> Vec<Thing> {
        let tree = ctx.tree;
        let mut candidates: Vec<NodeID> = Vec::new();
        for i in 1..tree.count() as u32 {
            let x = tree.node(i);
            if x.flags() & F_DIR == 0
                || x.flags() & (F_COLLAPSED | F_PACKAGE | F_DETACHED) != 0
                || x.img_count() < 300
                || x.img_bytes() < 50_000_000
            {
                continue;
            }
            candidates.push(i);
        }
        let mut sequences: Vec<(NodeID, Sequence)> = Vec::new();
        for i in candidates {
            let path = tree.path(i);
            if guards::is_denied(&path) || ctx.is_off_limits(&path) {
                continue;
            }
            if let Some(seq) = Self::inspect(&path) {
                sequences.push((i, seq));
            }
        }
        // Folders holding a frame sequence: a video in one of them belongs to those frames.
        let mut holders: HashSet<NodeID> = HashSet::new();
        for &(i, _) in &sequences {
            let mut cur = Some(i);
            while let Some(c) = cur {
                if c == ScanTree::ROOT || !holders.insert(c) {
                    break;
                }
                cur = tree.parent(c);
            }
        }
        // Group by owning folder: the nearest ancestor with a git repo or manifest, else the grandparent.
        let mut groups: HashMap<String, Vec<ReclaimItem>> = HashMap::new();
        let mut group_bytes: HashMap<String, u64> = HashMap::new();
        let mut counts: HashMap<String, Option<f64>> = HashMap::new();
        for (i, seq) in sequences {
            let path = seq.path.clone();
            let (scope_node, scope) = Self::scope_dir(tree, i);
            let matched = nearest_final(tree, i, &seq, scope_node, &holders, &mut counts);
            let bytes = tree.size(i);
            let recent = seq.newest.is_some_and(|d| ctx.now - d < 7.0 * 86400.0);
            let mut item = match matched {
                Some(m) => {
                    let mut item = ReclaimItem::new(
                        format!("frames:{path}"),
                        l(
                            &format!("渲染帧 {} 张", seq.count),
                            &format!("{} rendered frames", seq.count),
                        ),
                        Some(path.clone()),
                        bytes,
                        Some(tree.node(i).t_alloc()),
                        Tier::Regenerable,
                        ReclaimAction::Delete { path: path.clone() },
                        Some(l("用原工程重新渲染", "re-render from the source project")),
                        l(
                            &format!("成片已存在：{}（帧数和成片一致）", fmt::tilde(&m)),
                            &format!(
                                "final video exists: {} (same number of frames)",
                                fmt::tilde(&m)
                            ),
                        ),
                        !recent,
                    );
                    if let Some(d) = seq.newest.filter(|_| recent) {
                        item.warnings.push(l(
                            &format!("{} 刚渲染过，所以没预选", fmt::stamp(d, ctx.now)),
                            &format!("rendered {}, so not preselected", fmt::stamp(d, ctx.now)),
                        ));
                    }
                    item
                }
                None => {
                    let mut item = ReclaimItem::new(
                        format!("frames:{path}"),
                        l(
                            &format!("图片序列 {} 张", seq.count),
                            &format!("{}-image sequence", seq.count),
                        ),
                        Some(path.clone()),
                        bytes,
                        None,
                        Tier::Yours,
                        ReclaimAction::Trash { path: path.clone() },
                        None,
                        l(
                            "像渲染帧，但没找到对应的成片，按你的文件处理",
                            "looks like frames, but no matching final video was found",
                        ),
                        false,
                    );
                    // Still being worked on, perhaps: said on the item, and it goes if ticked all the same.
                    if let Some(d) = guards::recent_change(&path, ctx.now) {
                        item.warnings.push(guards::recent_note(d, ctx.now));
                    }
                    item
                }
            };
            item.estimate_is_lower_bound = tree.node(i).t_shared() > 0;
            groups.entry(scope.clone()).or_default().push(item);
            *group_bytes.entry(scope).or_insert(0) += bytes;
        }
        let mut things: Vec<Thing> = groups
            .into_iter()
            .map(|(scope, mut items)| {
                items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
                let n = items.len();
                let mut t = Thing::new(
                    format!("media:{scope}"),
                    ThingKind::Media,
                    l(
                        &format!("渲染中间帧 · {}", paths::last_component(&scope)),
                        &format!("Render frames · {}", paths::last_component(&scope)),
                    ),
                    Some(scope.clone()),
                    group_bytes.get(&scope).copied().unwrap_or(0),
                );
                t.detail = Some(l(&format!("{n} 组帧序列"), &format!("{n} frame folders")));
                t.items = items;
                t
            })
            .collect();
        things.sort_by_key(|t| std::cmp::Reverse(t.reclaimable()));
        things
    }

    /// The folder a frame folder's item is grouped under.
    pub fn scope_dir(tree: &ScanTree, i: NodeID) -> (NodeID, String) {
        let mut cur = i;
        let mut hops = 0;
        while let Some(p) = tree.parent(cur) {
            if p == ScanTree::ROOT {
                break;
            }
            cur = p;
            hops += 1;
            if tree.node(cur).markers() & ProjectRecognizer::MANIFEST_MASK != 0 {
                return (cur, tree.path(cur));
            }
            if hops >= 6 {
                break;
            }
        }
        // No project found: use two levels up (e.g. ch28/ for ch28/build/frames).
        let mut up = i;
        for _ in 0..2 {
            if let Some(p) = tree.parent(up)
                && p != ScanTree::ROOT
            {
                up = p;
            }
        }
        (up, tree.path(up))
    }

    /// Videos under `root`, leaving out other projects (folders with their own git repo or
    /// manifest) and folders in `skip`.
    pub fn videos(tree: &ScanTree, root: NodeID, skip: &HashSet<NodeID>) -> Vec<String> {
        let enter = |j: NodeID| {
            let n = tree.node(j);
            j == root
                || (n.flags() & F_COLLAPSED == 0
                    && n.markers() & ProjectRecognizer::MANIFEST_MASK == 0
                    && !skip.contains(&j))
        };
        let ext_of = |name: &str| {
            crate::fastscan::ext_of(name)
                .map(str::to_ascii_lowercase)
                .unwrap_or_default()
        };
        let mut out: Vec<String> = Vec::new();
        tree.walk(root, |j| {
            let n = tree.node(j);
            if n.flags() & F_FILE != 0 {
                let name = tree.name(j);
                if VIDEO_EXTS.contains(&ext_of(name).as_str()) {
                    out.push(tree.path(j));
                }
                return false;
            }
            enter(j)
        });
        // Small finals (< 1 MiB) are not nodes; pick them up from folders that hold videos.
        tree.walk(root, |j| {
            let n = tree.node(j);
            if n.flags() & F_DIR == 0 || !enter(j) {
                return false;
            }
            if n.markers() & M_VIDEO_FILE != 0 {
                let dir = tree.path(j);
                if let Ok(names) = std::fs::read_dir(&dir) {
                    for e in names.flatten() {
                        let f = e.file_name().to_string_lossy().into_owned();
                        if VIDEO_EXTS.contains(&ext_of(&f).as_str()) {
                            let p = paths::append(&dir, &f);
                            if !out.contains(&p) {
                                out.push(p);
                            }
                        }
                    }
                }
            }
            true
        });
        out
    }

    /// Checks the folder really is a numbered, uniform, camera-less image sequence.
    pub fn inspect(dir: &str) -> Option<Sequence> {
        let names = std::fs::read_dir(dir).ok()?;
        const IMAGE_EXTS: [&str; 10] = [
            "jpg", "jpeg", "png", "webp", "tif", "tiff", "exr", "dpx", "bmp", "tga",
        ];
        #[derive(Hash, PartialEq, Eq)]
        struct Key {
            prefix: String,
            width: usize,
            ext: String,
        }
        let mut groups: HashMap<Key, Vec<u64>> = HashMap::new();
        let mut images = 0usize;
        for n in names.flatten() {
            let n = n.file_name().to_string_lossy().into_owned();
            let ext = crate::fastscan::ext_of(&n)
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if !IMAGE_EXTS.contains(&ext.as_str()) {
                continue;
            }
            images += 1;
            let stem = n
                .rfind('.')
                .filter(|&i| i > 0)
                .map_or(n.clone(), |i| n[..i].to_string());
            let digits: String = stem
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.len() < 3 {
                continue;
            }
            let Ok(v) = digits.chars().rev().collect::<String>().parse::<u64>() else {
                continue;
            };
            let prefix = stem[..stem.len() - digits.len()].to_string();
            groups
                .entry(Key {
                    prefix,
                    width: digits.len(),
                    ext,
                })
                .or_default()
                .push(v);
        }
        let (key, nums) = groups.into_iter().max_by_key(|(_, v)| v.len())?;
        if nums.len() < 300 || (nums.len() as f64) < 0.9 * images as f64 {
            return None;
        }
        // Zero-padded and (almost) consecutive.
        let lo = nums.iter().min().copied().unwrap_or(0);
        let hi = nums.iter().max().copied().unwrap_or(0);
        let gaps = (hi - lo + 1) - nums.len() as u64;
        if gaps as f64 > 0.05 * nums.len() as f64 {
            return None;
        }
        let mut sorted = nums.clone();
        sorted.sort_unstable();
        let sample = [
            sorted[0],
            sorted[sorted.len() / 2],
            sorted[sorted.len() - 1],
        ];
        let mut dims: Option<(u32, u32)> = None;
        for v in sample {
            let name = format!("{}{:0width$}.{}", key.prefix, v, key.ext, width = key.width);
            let path = paths::append(dir, &name);
            // Camera photos (bursts, timelapse originals) carry a maker / capture date.
            if is_camera_photo(&path) {
                return None;
            }
            let (w, h) = image_dimensions(&path)?;
            if dims.is_some_and(|d| d != (w, h)) {
                return None;
            }
            dims = Some((w, h));
        }
        let newest = std::fs::metadata(dir)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64());
        Some(Sequence {
            path: dir.to_string(),
            count: nums.len(),
            ext: key.ext,
            width: dims.map_or(0, |d| d.0),
            height: dims.map_or(0, |d| d.1),
            newest,
        })
    }

    /// The video newer than the frames whose frame count is closest to theirs. A render's own
    /// video has the same count, give or take a frame; a 0.5% window lets unrelated videos of
    /// about the same length match. On a tie, the newest, usually the final mix.
    pub fn best_match(
        seq: &Sequence,
        finals: &[String],
        cache: &mut HashMap<String, Option<f64>>,
    ) -> Option<String> {
        let mut best: Option<(String, f64, f64)> = None;
        for v in finals {
            let m = std::fs::metadata(v)
                .ok()
                .and_then(|md| md.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(f64::NEG_INFINITY, |d| d.as_secs_f64());
            if let Some(newest) = seq.newest
                && m < newest - 300.0
            {
                continue;
            }
            let expected = match cache.get(v) {
                Some(c) => *c,
                None => {
                    let c = frame_count(v);
                    cache.insert(v.clone(), c);
                    c
                }
            };
            let Some(expected) = expected.filter(|e| *e > 0.0) else {
                continue;
            };
            let err = (seq.count as f64 - expected.round()).abs(); // whole frames, so ties are exact
            if err > 3.0_f64.max(0.005 * expected) {
                continue;
            }
            if let Some((_, berr, bdate)) = &best
                && (err > *berr || (err == *berr && m <= *bdate))
            {
                continue;
            }
            best = Some((v.clone(), err, m));
        }
        best.map(|b| b.0)
    }
}

/// Looks for the final video from the frames folder upwards, nearest folder first, so chapter
/// 20's frames match chapter 20's video and not chapter 19's. Going up, folders holding other
/// frames (`holders`, minus this folder and its parents) are passed over.
fn nearest_final(
    tree: &ScanTree,
    frames: NodeID,
    seq: &Sequence,
    stop_at: NodeID,
    holders: &HashSet<NodeID>,
    cache: &mut HashMap<String, Option<f64>>,
) -> Option<String> {
    let mut own: HashSet<NodeID> = HashSet::from([frames]);
    let mut up = frames;
    while let Some(p) = tree.parent(up) {
        if p == ScanTree::ROOT {
            break;
        }
        own.insert(p);
        up = p;
    }
    let skip: HashSet<NodeID> = holders.difference(&own).copied().collect();
    let mut cur = frames;
    let mut tried: HashSet<String> = HashSet::new();
    for _ in 0..6 {
        let Some(p) = tree.parent(cur) else { break };
        if p == ScanTree::ROOT {
            break;
        }
        cur = p;
        let vids: Vec<String> = FrameSequenceRecognizer::videos(tree, cur, &skip)
            .into_iter()
            .filter(|v| !tried.contains(v))
            .collect();
        tried.extend(vids.iter().cloned());
        if let Some(m) = FrameSequenceRecognizer::best_match(seq, &vids, cache) {
            return Some(m);
        }
        if cur == stop_at {
            break;
        }
    }
    None
}

fn is_camera_photo(path: &str) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = std::io::BufReader::new(file);
    let exif = match exif::Reader::new().read_from_container(&mut buf) {
        Ok(e) => e,
        Err(_) => return false,
    };
    exif.get_field(exif::Tag::Make, exif::In::PRIMARY).is_some()
        || exif
            .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
            .is_some()
}

fn image_dimensions(path: &str) -> Option<(u32, u32)> {
    image::ImageReader::open(path).ok()?.into_dimensions().ok()
}

/// Frames in the video track: its own duration, not the file's, which a longer audio track can
/// stretch. MP4 and QuickTime files say it in their sample tables (plus the fragments of a
/// file written that way); Matroska and WebM by counting the track's blocks.
pub fn frame_count(path: &str) -> Option<f64> {
    let ext = crate::fastscan::ext_of(path)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mov" | "m4v" => mp4::video_frames(path),
        "mkv" | "webm" => mkv::video_frames(path),
        _ => None,
    }
}

mod mp4 {
    use std::collections::HashMap;
    use std::os::unix::fs::FileExt;

    /// A positioned read: every box walk shares the file, nothing seeks.
    fn at(f: &std::fs::File, pos: u64, buf: &mut [u8]) -> bool {
        f.read_at(buf, pos).is_ok_and(|n| n == buf.len())
    }

    fn u32_at(f: &std::fs::File, pos: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        at(f, pos, &mut b).then(|| u32::from_be_bytes(b))
    }

    /// Calls `visit` for every box between `pos` and `end`, with its type and content range.
    fn boxes(f: &std::fs::File, mut pos: u64, end: u64, visit: &mut dyn FnMut(&[u8; 4], u64, u64)) {
        while pos + 8 <= end {
            let Some(word) = u32_at(f, pos) else { return };
            let mut ty = [0u8; 4];
            if !at(f, pos + 4, &mut ty) {
                return;
            }
            let (hdr, size) = match word {
                1 => {
                    let mut b = [0u8; 8];
                    if !at(f, pos + 8, &mut b) {
                        return;
                    }
                    (16u64, u64::from_be_bytes(b))
                }
                0 => (8u64, end - pos),
                s => (8u64, s as u64),
            };
            if size < hdr || pos + size > end {
                return;
            }
            visit(&ty, pos + hdr, pos + size);
            pos += size;
        }
    }

    /// What one track says about itself.
    #[derive(Default)]
    struct Track {
        id: u32,
        is_video: bool,
        samples: u64,
    }

    /// `stsz` names the count; `stts` adds the entries' counts when there is no `stsz`.
    fn read_sample_table(f: &std::fs::File, cs: u64, ce: u64, samples: &mut u64) {
        let mut from_stsz = 0u64;
        let mut stts_span: Option<(u64, u64)> = None;
        boxes(f, cs, ce, &mut |ty, s, e| match ty {
            b"stsz" => from_stsz = u32_at(f, s + 8).unwrap_or(0) as u64,
            b"stts" => stts_span = Some((s, e)),
            _ => {}
        });
        if from_stsz > 0 {
            *samples = from_stsz;
            return;
        }
        if let Some((s, e)) = stts_span {
            let n = u32_at(f, s + 4).unwrap_or(0) as u64;
            let avail = e.saturating_sub(s + 8) / 8;
            let count = n.min(avail).min((1 << 20) - 1);
            if count > 0 {
                // Read stts payload in buffered 64 KiB chunks instead of one pread per entry.
                let mut total = 0u64;
                let mut off = s + 8;
                let mut rem = count as usize;
                let mut buf = vec![0u8; (rem * 8).min(64 * 1024)];
                while rem > 0 {
                    let entries = rem.min(buf.len() / 8);
                    let bytes = entries * 8;
                    if f.read_exact_at(&mut buf[..bytes], off).is_err() {
                        break;
                    }
                    for chunk in buf[..bytes].as_chunks::<8>().0 {
                        total += u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as u64;
                    }
                    off += bytes as u64;
                    rem -= entries;
                }
                *samples = total;
            }
        }
    }

    fn read_track(f: &std::fs::File, cs: u64, ce: u64) -> Track {
        let mut t = Track::default();
        boxes(f, cs, ce, &mut |ty, a, b| match ty {
            b"tkhd" => {
                let version = u32_at(f, a).unwrap_or(0) >> 24;
                t.id = u32_at(f, a + if version == 1 { 20 } else { 12 }).unwrap_or(0);
            }
            b"mdia" => boxes(f, a, b, &mut |ty, x, y| match ty {
                b"hdlr" => t.is_video = u32_at(f, x + 8) == Some(u32::from_be_bytes(*b"vide")),
                b"minf" => boxes(f, x, y, &mut |ty, p, q| {
                    if ty == b"stbl" {
                        read_sample_table(f, p, q, &mut t.samples);
                    }
                }),
                _ => {}
            }),
            _ => {}
        });
        t
    }

    pub fn video_frames(path: &str) -> Option<f64> {
        let f = std::fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        let mut tracks: Vec<Track> = Vec::new();
        let mut fragmented = false;
        // Samples the fragments (moof) add, by track id.
        let mut fragment_samples: HashMap<u32, u64> = HashMap::new();
        boxes(&f, 0, len, &mut |ty, a, b| match ty {
            b"moov" => boxes(&f, a, b, &mut |ty, x, y| {
                if ty == b"trak" {
                    tracks.push(read_track(&f, x, y));
                }
            }),
            b"moof" => {
                fragmented = true;
                boxes(&f, a, b, &mut |ty, x, y| {
                    if ty != b"traf" {
                        return;
                    }
                    let mut id = 0u32;
                    boxes(&f, x, y, &mut |ty, p, _| match ty {
                        b"tfhd" => id = u32_at(&f, p + 4).unwrap_or(0),
                        b"trun" => {
                            *fragment_samples.entry(id).or_insert(0) +=
                                u32_at(&f, p + 4).unwrap_or(0) as u64
                        }
                        _ => {}
                    });
                });
            }
            _ => {}
        });
        let t = tracks.iter().find(|t| t.is_video)?;
        let samples = if fragmented {
            fragment_samples.get(&t.id).copied().unwrap_or(0)
        } else {
            t.samples
        };
        (samples > 0).then_some(samples as f64)
    }
}

mod mkv {
    use std::io::BufReader;

    use super::*;

    /// Buffered EBML reader that tracks byte offset in memory so element/block parsing avoids
    /// per-byte `read(2)` and per-element `lseek(2)` syscalls.
    struct MkvReader {
        r: BufReader<std::fs::File>,
        pos: u64,
    }

    impl MkvReader {
        fn new(f: std::fs::File) -> Self {
            Self {
                r: BufReader::with_capacity(64 * 1024, f),
                pos: 0,
            }
        }

        #[inline]
        fn read_u8(&mut self) -> Option<u8> {
            let mut b = [0u8; 1];
            self.r.read_exact(&mut b).ok()?;
            self.pos += 1;
            Some(b[0])
        }

        #[inline]
        fn seek_to(&mut self, target: u64) -> Option<()> {
            if target == self.pos {
                return Some(());
            }
            let diff = target as i128 - self.pos as i128;
            if let Ok(rel) = i64::try_from(diff) {
                self.r.seek_relative(rel).ok()?;
            } else {
                self.r.seek(SeekFrom::Start(target)).ok()?;
            }
            self.pos = target;
            Some(())
        }
    }

    /// A variable-size integer; `strip` drops the length marker from the value.
    fn vint(f: &mut MkvReader, strip: bool) -> Option<(u64, u8)> {
        let first = f.read_u8()?;
        let len = if first == 0 {
            8
        } else {
            (first.leading_zeros() | 1) as u8
        };
        let mut v = if strip {
            (first & (0xFF >> len)) as u64
        } else {
            first as u64
        };
        for _ in 1..len {
            let b = f.read_u8()?;
            v = (v << 8) | b as u64;
        }
        Some((v, len))
    }

    fn uint(f: &mut MkvReader, size: u64) -> Option<u64> {
        let mut v = 0u64;
        for _ in 0..size.min(8) {
            let b = f.read_u8()?;
            v = (v << 8) | b as u64;
        }
        Some(v)
    }

    /// One element at the reading position; the position is left at its content.
    fn element(f: &mut MkvReader, end: u64) -> Option<(u64, u64)> {
        if f.pos >= end {
            return None;
        }
        let (id, _) = vint(f, false)?;
        let (size, _) = vint(f, true)?;
        Some((id, size))
    }

    /// Counts the blocks of the video tracks in a cluster, or in a block group (`inner`).
    fn count_blocks(
        f: &mut MkvReader,
        end: u64,
        video: &HashSet<u64>,
        inner: bool,
        counts: &mut HashMap<u64, u64>,
    ) {
        while f.pos < end {
            let Some((id, s)) = element(f, end) else {
                return;
            };
            let e = f.pos.saturating_add(s);
            if (inner && id == 0xA1) || (!inner && id == 0xA3) {
                if let Some((track, _)) = vint(f, true)
                    && video.contains(&track)
                {
                    *counts.entry(track).or_insert(0) += 1;
                }
            } else if !inner && id == 0xA0 {
                count_blocks(f, e, video, true, counts);
            }
            if f.seek_to(e).is_none() {
                return;
            }
        }
    }

    pub fn video_frames(path: &str) -> Option<f64> {
        let file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let mut f = MkvReader::new(file);
        let mut video: HashSet<u64> = HashSet::new();
        let mut counts: HashMap<u64, u64> = HashMap::new();
        let mut in_segment = false;
        while let Some((id, size)) = element(&mut f, len) {
            let content_end = f.pos.saturating_add(size);
            match id {
                0x18538067 => in_segment = true,
                // Tracks
                0x1654AE6B if in_segment => {
                    let mut end = content_end;
                    let mut number = 0u64;
                    let mut is_video = false;
                    while let Some((id, s)) = element(&mut f, end) {
                        let e = f.pos.saturating_add(s);
                        match id {
                            0xAE => {
                                end = e;
                            }
                            0xD7 => number = uint(&mut f, s)?,
                            0x83 => is_video = uint(&mut f, s)? == 1,
                            _ => {}
                        }
                        f.seek_to(e)?;
                    }
                    if is_video {
                        video.insert(number);
                    }
                }
                // Cluster
                0x1F43B675 if in_segment => {
                    count_blocks(&mut f, content_end, &video, false, &mut counts);
                    f.seek_to(content_end)?;
                }
                _ => {}
            }
            f.seek_to(content_end)?;
        }
        let n: u64 = counts.values().sum();
        (n > 0).then_some(n as f64)
    }
}

#[allow(dead_code)]
fn unused(_: SeekFrom) {}
