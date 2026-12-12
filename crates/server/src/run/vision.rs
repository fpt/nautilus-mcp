//! Pixels, for the commands: colour tests, blobs, and a reader for the digits
//! a game draws in its own font.
//!
//! **The reader is not OCR, and is not meant to grow into one.** The general
//! tesseract path was removed because it returned plausible wrong text (see
//! the CLAUDE.md section *There is no OCR on Linux*). This reads one thing: a
//! short line of digits and punctuation, drawn in a font we have labelled
//! samples of, at a place we already know holds such a line. Every sample is a
//! crop under `glyphs/`, labelled in `labels.tsv`; the samples *are* the
//! templates, and the test reads every one of them back.
//!
//! A glyph that matches no template well enough comes back as `?`, and the
//! callers parse with a pattern (`X:<digits>Y:<digits>`), so a misread is a
//! refusal rather than a wrong number.

use std::sync::OnceLock;

use nautilus_core::RawImage;

/// A pixel rectangle, `x2`/`y2` exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x1: u32,
    pub y1: u32,
    pub x2: u32,
    pub y2: u32,
}

impl Rect {
    pub const fn new(x1: u32, y1: u32, x2: u32, y2: u32) -> Self {
        Self { x1, y1, x2, y2 }
    }
    pub fn w(&self) -> u32 {
        self.x2.saturating_sub(self.x1)
    }
    pub fn h(&self) -> u32 {
        self.y2.saturating_sub(self.y1)
    }
    pub fn cx(&self) -> u32 {
        (self.x1 + self.x2) / 2
    }
    pub fn cy(&self) -> u32 {
        (self.y1 + self.y2) / 2
    }
    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x1 && x < self.x2 && y >= self.y1 && y < self.y2
    }
    /// Clipped to an image.
    pub fn clip(&self, img: &RawImage) -> Rect {
        Rect::new(
            self.x1.min(img.width),
            self.y1.min(img.height),
            self.x2.min(img.width),
            self.y2.min(img.height),
        )
    }
}

#[inline]
pub fn rgb(img: &RawImage, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * img.width + x) * 4) as usize;
    [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2]]
}

#[inline]
pub fn lum(p: [u8; 3]) -> f32 {
    (p[0] as f32 * 0.299) + (p[1] as f32 * 0.587) + (p[2] as f32 * 0.114)
}

#[inline]
pub fn sat(p: [u8; 3]) -> u8 {
    let mx = p[0].max(p[1]).max(p[2]);
    let mn = p[0].min(p[1]).min(p[2]);
    mx - mn
}

/// The fraction of pixels in `r` for which `pred` holds.
pub fn fraction(img: &RawImage, r: Rect, pred: impl Fn([u8; 3]) -> bool) -> f32 {
    let r = r.clip(img);
    let total = (r.w() * r.h()) as f32;
    if total == 0.0 {
        return 0.0;
    }
    let mut n = 0u32;
    for y in r.y1..r.y2 {
        for x in r.x1..r.x2 {
            if pred(rgb(img, x, y)) {
                n += 1;
            }
        }
    }
    n as f32 / total
}

/// Mean luminance of a rectangle.
pub fn mean_lum(img: &RawImage, r: Rect) -> f32 {
    let r = r.clip(img);
    let total = (r.w() * r.h()) as f32;
    if total == 0.0 {
        return 0.0;
    }
    let mut s = 0.0;
    for y in r.y1..r.y2 {
        for x in r.x1..r.x2 {
            s += lum(rgb(img, x, y));
        }
    }
    s / total
}

/// Connected regions of pixels matching `pred`, found on a grid of `cell`
/// pixels (a cell counts when at least `min_fill` of it matches). Coarse on
/// purpose: it finds panels and badges, not outlines.
pub fn blobs(
    img: &RawImage,
    area: Rect,
    cell: u32,
    min_fill: f32,
    pred: impl Fn([u8; 3]) -> bool,
) -> Vec<Blob> {
    let area = area.clip(img);
    let cols = (area.w() / cell) as usize;
    let rows = (area.h() / cell) as usize;
    if cols == 0 || rows == 0 {
        return vec![];
    }
    let mut on = vec![false; cols * rows];
    for r in 0..rows {
        for c in 0..cols {
            let x1 = area.x1 + c as u32 * cell;
            let y1 = area.y1 + r as u32 * cell;
            on[r * cols + c] =
                fraction(img, Rect::new(x1, y1, x1 + cell, y1 + cell), &pred) >= min_fill;
        }
    }
    let mut seen = vec![false; cols * rows];
    let mut out = Vec::new();
    for start in 0..on.len() {
        if !on[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let (mut c1, mut r1, mut c2, mut r2, mut n) = (cols, rows, 0, 0, 0u32);
        while let Some(i) = stack.pop() {
            let (r, c) = (i / cols, i % cols);
            n += 1;
            c1 = c1.min(c);
            r1 = r1.min(r);
            c2 = c2.max(c);
            r2 = r2.max(r);
            let mut push = |rr: isize, cc: isize| {
                if rr >= 0 && cc >= 0 && (rr as usize) < rows && (cc as usize) < cols {
                    let j = rr as usize * cols + cc as usize;
                    if on[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            };
            let (ri, ci) = (r as isize, c as isize);
            push(ri - 1, ci);
            push(ri + 1, ci);
            push(ri, ci - 1);
            push(ri, ci + 1);
        }
        out.push(Blob {
            rect: Rect::new(
                area.x1 + c1 as u32 * cell,
                area.y1 + r1 as u32 * cell,
                area.x1 + (c2 as u32 + 1) * cell,
                area.y1 + (r2 as u32 + 1) * cell,
            ),
            cells: n,
            cell,
        });
    }
    out.sort_by_key(|b| std::cmp::Reverse(b.cells));
    out
}

#[derive(Debug, Clone, Copy)]
pub struct Blob {
    pub rect: Rect,
    pub cells: u32,
    pub cell: u32,
}

impl Blob {
    /// How much of its bounding box the blob fills.
    pub fn fill(&self) -> f32 {
        let bw = self.rect.w() / self.cell;
        let bh = self.rect.h() / self.cell;
        self.cells as f32 / (bw * bh).max(1) as f32
    }
}

// ============================================================================
// The digit reader
// ============================================================================

/// What the text looks like against what is behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    /// Dark or grey text on a light panel: tile-panel footers, the march
    /// list, the daily challenges. The threshold follows the panel's own
    /// contrast, so a cream row and a white footer both work.
    Dark,
    /// White text over anything: the map coordinate readout, which has no
    /// panel behind it, only a dark outline.
    Light,
}

impl Ink {
    fn parse(s: &str) -> Option<Ink> {
        match s {
            "dark" => Some(Ink::Dark),
            "light" => Some(Ink::Light),
            _ => None,
        }
    }
}

/// 0..1, how much a pixel looks like text.
/// The thresholds a line is read at: the measured best, then either side of
/// it. A reader threshold derived from a crop's own percentiles shifts with
/// what else the crop holds — the same footer, boxed a little wider, joins or
/// drops a colon — so templates are learned at all three and a line is read
/// at each in turn until one reading is sure of every glyph.
const LEVELS: [i32; 3] = [0, -1, 1];

/// 0..1, how much a pixel looks like text, at threshold `level` (see LEVELS).
fn ink_map(img: &RawImage, r: Rect, ink: Ink, level: i32) -> Vec<f32> {
    let r = r.clip(img);
    let mut out = Vec::with_capacity((r.w() * r.h()) as usize);
    // Dark text: the threshold is placed between the panel (85th percentile,
    // so the text cannot drag it down) and the text's own core (3rd
    // percentile), relative to the contrast rather than at a fixed offset, so
    // one rule holds on white and on cream. It sits nearer the core (0.7 of
    // the way): the grey antialiasing between tightly kerned glyphs — a colon
    // against its X — then stays out. Measured on every sample: 0.65-0.8
    // segments all of them correctly, 0.6 and below starts joining glyphs.
    let (mid, span) = match ink {
        Ink::Dark => {
            let mut ls: Vec<f32> = Vec::new();
            for y in r.y1..r.y2 {
                for x in r.x1..r.x2 {
                    ls.push(lum(rgb(img, x, y)));
                }
            }
            ls.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let at = |p: usize| ls.get(ls.len() * p / 100).copied().unwrap_or(0.0);
            let (bg, core) = (at(85), at(3));
            let span = (bg - core).max(1.0);
            let k = 0.7 + 0.07 * level as f32;
            (bg - k * span, span)
        }
        Ink::Light => (0.0, 1.0),
    };
    let faint = span < 40.0;
    for y in r.y1..r.y2 {
        for x in r.x1..r.x2 {
            let p = rgb(img, x, y);
            let v = match ink {
                Ink::Dark if faint => 0.0,
                Ink::Dark => ((mid - lum(p)) / (0.25 * span) + 0.5).clamp(0.0, 1.0),
                Ink::Light => {
                    let mn = p[0].min(p[1]).min(p[2]) as f32;
                    if sat(p) < 45 {
                        // 50% at 215. Measured: 210-220 separates the march
                        // timers' digits (white on grey, where 190 joins
                        // "49"); 230 breaks the map readout into fragments.
                        ((mn - 190.0 - 5.0 * level as f32) / 50.0).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                }
            };
            out.push(v);
        }
    }
    out
}

const GW: usize = 6;
const GH: usize = 9;

#[derive(Debug, Clone)]
struct Shape {
    grid: [f32; GW * GH],
    /// width / height of the glyph's box.
    aspect: f32,
    /// glyph height / line height.
    hrel: f32,
    /// where the glyph's middle sits, as a fraction of the line height.
    mid: f32,
}

struct Template {
    ch: char,
    shape: Shape,
    /// Which sample it came from, so a test can leave one sample out.
    #[cfg_attr(not(test), allow(dead_code))]
    source: usize,
}

/// One glyph read off the screen, in screen pixels. The position and
/// distances are for diagnosing a read (see the `glyph_probe` test); callers
/// use `ch`.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct Glyph {
    pub ch: char,
    pub x1: u32,
    pub x2: u32,
    pub dist: f32,
    /// Distance to the nearest template of any *other* character.
    pub second: f32,
}

#[derive(Debug, Clone, Copy)]
struct Seg {
    x1: u32,
    x2: u32,
    y1: u32,
    y2: u32,
}

/// The rows the line of text occupies: the longest run of rows carrying a
/// real share of the ink. Anything bright above or below — a tree behind the
/// map readout, a badge — is outside it and ignored, instead of stretching one
/// glyph and with it the line height every glyph is measured against.
fn text_band(map: &[f32], w: usize, h: usize) -> (usize, usize) {
    let counts: Vec<usize> = (0..h)
        .map(|y| (0..w).filter(|&x| map[y * w + x] > 0.5).count())
        .collect();
    let peak = counts.iter().copied().max().unwrap_or(0);
    let floor = (peak / 8).max(1);
    let (mut best, mut cur) = ((0, 0), None::<usize>);
    for y in 0..=h {
        let on = counts.get(y).is_some_and(|&c| c >= floor);
        match (on, cur) {
            (true, None) => cur = Some(y),
            (false, Some(s)) => {
                if y - s > best.1 - best.0 {
                    best = (s, y);
                }
                cur = None;
            }
            _ => {}
        }
    }
    best
}

/// Columns of ink separated by empty columns, within the text's band; each
/// run is a glyph. The game's digits never touch at the sizes it draws them,
/// which is what makes this enough — the labelled samples would fail to
/// segment to their own length if that ever stopped being true.
fn segment(img: &RawImage, r: Rect, ink: Ink, level: i32) -> (Vec<Seg>, Vec<f32>, Rect) {
    let r = r.clip(img);
    let map = ink_map(img, r, ink, level);
    let (w, h) = (r.w() as usize, r.h() as usize);
    let (b1, b2) = text_band(&map, w, h);
    // One row of slack each side, for antialiased edges.
    let (b1, b2) = (b1.saturating_sub(1), (b2 + 1).min(h));
    let on = |x: usize, y: usize| map[y * w + x] > 0.5;
    let mut segs = Vec::new();
    let mut start: Option<usize> = None;
    for x in 0..=w {
        let any = x < w && (b1..b2).any(|y| on(x, y));
        match (any, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                let (mut y1, mut y2) = (h, 0);
                for xx in s..x {
                    for y in b1..b2 {
                        if on(xx, y) {
                            y1 = y1.min(y);
                            y2 = y2.max(y + 1);
                        }
                    }
                }
                segs.push(Seg {
                    x1: s as u32,
                    x2: x as u32,
                    y1: y1 as u32,
                    y2: y2 as u32,
                });
                start = None;
            }
            _ => {}
        }
    }
    (segs, map, r)
}

fn shape(map: &[f32], w: usize, s: &Seg, line_top: u32, line_h: u32) -> Shape {
    let mut grid = [0f32; GW * GH];
    let sw = (s.x2 - s.x1) as f32;
    let sh = (s.y2 - s.y1) as f32;
    for gy in 0..GH {
        for gx in 0..GW {
            let x1 = s.x1 as f32 + sw * gx as f32 / GW as f32;
            let x2 = s.x1 as f32 + sw * (gx + 1) as f32 / GW as f32;
            let y1 = s.y1 as f32 + sh * gy as f32 / GH as f32;
            let y2 = s.y1 as f32 + sh * (gy + 1) as f32 / GH as f32;
            let (mut sum, mut n) = (0.0, 0.0);
            let mut y = y1.floor() as usize;
            while (y as f32) < y2 {
                let mut x = x1.floor() as usize;
                while (x as f32) < x2 {
                    sum += map[y * w + x];
                    n += 1.0;
                    x += 1;
                }
                y += 1;
            }
            grid[gy * GW + gx] = if n > 0.0 { sum / n } else { 0.0 };
        }
    }
    let lh = line_h.max(1) as f32;
    Shape {
        grid,
        aspect: sw / sh.max(1.0),
        hrel: sh / lh,
        mid: ((s.y1 + s.y2) as f32 / 2.0 - line_top as f32) / lh,
    }
}

fn distance(a: &Shape, b: &Shape) -> f32 {
    let g: f32 = a
        .grid
        .iter()
        .zip(b.grid.iter())
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f32>()
        / (GW * GH) as f32;
    g + 0.15 * (a.aspect - b.aspect).abs()
        + 0.6 * (a.hrel - b.hrel).abs()
        + 0.6 * (a.mid - b.mid).abs()
}

/// Above this a glyph is reported as `?` rather than guessed.
const MAX_DIST: f32 = 0.09;
/// And it is refused too unless the nearest *other* character is clearly
/// further away. Distance alone cannot catch a digit whose own template is
/// missing: a 9 with no 9 to compare against sat at 0.035 from a 0, well inside
/// the range of correct reads. Its runner-up was 1.31x as far; of 188 correct
/// leave-one-out reads, 6 had a ratio under 1.4 — refusing those is the price,
/// and more samples pay it back.
const MARGIN: f32 = 1.4;

pub struct Reader {
    templates: Vec<Template>,
}

macro_rules! samples {
    ($($f:literal),* $(,)?) => { &[$(($f, include_bytes!(concat!("glyphs/", $f)) as &[u8])),*] };
}

/// The samples, compiled in. Every file `labels.tsv` names must be listed
/// here; the test says which one is missing.
const SAMPLES: &[(&str, &[u8])] = samples![
    "hud-1131-806.png",
    "hud-1133-808.png",
    "hud-1140-810.png",
    "hud-1157-796.png",
    "foot-1139-809.png",
    "foot-1140-810.png",
    "foot-1140-811.png",
    "foot-1141-809.png",
    "foot-1142-811.png",
    "foot-1156-796.png",
    "foot-1157-796.png",
    "bar-k-25142.png",
    "bar-x-1157.png",
    "bar-y-796.png",
    "bar-x-1140.png",
    "bar-y-810.png",
    "slots-5-5.png",
    "march-1135-812.png",
    "march-1134-809.png",
    "march-1128-799.png",
    "march-1125-789.png",
    "march-1134-808.png",
    "timer-014925.png",
    "timer-014134.png",
    "timer-014046.png",
    "timer-014014.png",
    "timer-153119.png",
    "daily-288.png",
    "daily-422.png",
    "daily-556.png",
    "daily-690.png",
    "troops-20952.png",
    "load-859032.png",
    "unit-20952.png",
    "timer-out-000102.png",
    "foot-kanji-1151-802.png",
    "foot-kanji-1157-796.png",
];
const LABELS: &str = include_str!("glyphs/labels.tsv");

/// The line's top and height, from its tall glyphs (within a quarter of the
/// tallest), by median. Not the tallest glyph alone: a footer's kanji prefix
/// stands a little taller than its digits, and measuring the digits against
/// the kanji made them look unlike every template learned without one.
fn line_metrics(segs: &[Seg]) -> (u32, u32) {
    let tallest = segs.iter().map(|s| s.y2 - s.y1).max().unwrap_or(1);
    let mut tall: Vec<&Seg> = segs
        .iter()
        .filter(|s| (s.y2 - s.y1) * 4 >= tallest * 3)
        .collect();
    if tall.is_empty() {
        return (0, 1);
    }
    tall.sort_by_key(|s| s.y2 - s.y1);
    let h = tall[tall.len() / 2].y2 - tall[tall.len() / 2].y1;
    let mut tops: Vec<u32> = tall.iter().map(|s| s.y1).collect();
    tops.sort();
    (tops[tops.len() / 2], h.max(1))
}

/// Shapes of the glyphs in one line, with the line metrics they were measured against.
fn shapes(img: &RawImage, r: Rect, ink: Ink, level: i32) -> (Vec<Seg>, Vec<Shape>, Rect) {
    let (segs, map, rr) = segment(img, r, ink, level);
    let (line_top, line_h) = line_metrics(&segs);
    let w = rr.w() as usize;
    let sh = segs
        .iter()
        .map(|s| shape(&map, w, s, line_top, line_h))
        .collect();
    (segs, sh, rr)
}

impl Reader {
    /// The reader built from the compiled-in samples. A sample that does not
    /// segment to its label's length is skipped with a note on stderr; the
    /// test refuses it outright.
    pub fn builtin() -> &'static Reader {
        static R: OnceLock<Reader> = OnceLock::new();
        R.get_or_init(|| {
            let (r, problems) = Reader::from_samples();
            for p in problems {
                eprintln!("nautilus-mcp: glyph sample skipped: {p}");
            }
            r
        })
    }

    fn from_samples() -> (Reader, Vec<String>) {
        let mut templates = Vec::new();
        let mut problems = Vec::new();
        let lines = LABELS
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty());
        for (source, line) in lines.enumerate() {
            let cols: Vec<&str> = line.split('\t').collect();
            let [file, ink, text] = cols[..] else {
                problems.push(format!("bad label line: {line}"));
                continue;
            };
            let Some(ink) = Ink::parse(ink) else {
                problems.push(format!("{file}: unknown ink {ink}"));
                continue;
            };
            let Some((_, bytes)) = SAMPLES.iter().find(|(n, _)| *n == file) else {
                problems.push(format!("{file}: not compiled in (glyphs/samples.rs)"));
                continue;
            };
            let img = match nautilus_core::image::decode_png(bytes) {
                Ok(i) => i,
                Err(e) => {
                    problems.push(format!("{file}: {e}"));
                    continue;
                }
            };
            let full = Rect::new(0, 0, img.width, img.height);
            let chars: Vec<char> = text.chars().collect();
            for level in LEVELS {
                let (_, sh, _) = shapes(&img, full, ink, level);
                if sh.len() != chars.len() {
                    // Required at the measured threshold; a bonus either side.
                    if level == 0 {
                        problems.push(format!(
                            "{file}: {} glyphs found, label has {}",
                            sh.len(),
                            chars.len()
                        ));
                    }
                    continue;
                }
                // `_` marks a glyph that is there but not learned (the kanji
                // before a footer's coordinates): it keeps the count honest.
                for (&ch, shape) in chars.iter().zip(sh) {
                    if ch != '_' {
                        templates.push(Template { ch, shape, source });
                    }
                }
            }
        }
        (Reader { templates }, problems)
    }

    /// Read the glyphs in `r` at every threshold, and keep a glyph only where
    /// at least two readings agree on it (and none is sure of something else).
    /// One threshold alone is too easily confident: with a font's only 7 left
    /// out of the templates, one of three readings called it a Y.
    pub fn read(&self, img: &RawImage, r: Rect, ink: Ink) -> Vec<Glyph> {
        let readings: Vec<Vec<Glyph>> = LEVELS
            .iter()
            .map(|&l| self.read_at(img, r, ink, l))
            .collect();
        // The segmentation most readings agree on, preferring the measured threshold's.
        let count = |n: usize| readings.iter().filter(|g| g.len() == n).count();
        let n = readings
            .iter()
            .map(|g| g.len())
            .max_by_key(|&n| (count(n), n == readings[0].len()))
            .unwrap_or(0);
        let same: Vec<&Vec<Glyph>> = readings.iter().filter(|g| g.len() == n).collect();
        let base = same.first().map(|g| (*g).clone()).unwrap_or_default();
        base.into_iter()
            .enumerate()
            .map(|(i, mut g)| {
                let sure: Vec<char> = same.iter().map(|r| r[i].ch).filter(|&c| c != '?').collect();
                let agreed = sure
                    .first()
                    .copied()
                    .filter(|&c| sure.iter().all(|&d| d == c) && sure.len() >= 2);
                g.ch = agreed.unwrap_or('?');
                g
            })
            .collect()
    }

    fn read_at(&self, img: &RawImage, r: Rect, ink: Ink, level: i32) -> Vec<Glyph> {
        let (segs, sh, rr) = shapes(img, r, ink, level);
        segs.iter()
            .zip(sh.iter())
            .map(|(s, shape)| {
                let mut best = ('?', f32::MAX);
                let mut per_char: Vec<(char, f32)> = Vec::new();
                for t in &self.templates {
                    let d = distance(&t.shape, shape);
                    match per_char.iter_mut().find(|(c, _)| *c == t.ch) {
                        Some(e) => e.1 = e.1.min(d),
                        None => per_char.push((t.ch, d)),
                    }
                    if d < best.1 {
                        best = (t.ch, d);
                    }
                }
                let second = per_char
                    .iter()
                    .filter(|(c, _)| *c != best.0)
                    .map(|(_, d)| *d)
                    .fold(f32::MAX, f32::min);
                let sure = best.1 <= MAX_DIST && second >= best.1 * MARGIN;
                Glyph {
                    ch: if sure { best.0 } else { '?' },
                    x1: rr.x1 + s.x1,
                    x2: rr.x1 + s.x2,
                    dist: best.1,
                    second,
                }
            })
            .collect()
    }

    /// The glyphs in `r` as a string, with no spaces: callers parse it with a
    /// pattern rather than trusting it.
    pub fn text(&self, img: &RawImage, r: Rect, ink: Ink) -> String {
        self.read(img, r, ink).iter().map(|g| g.ch).collect()
    }
}

/// `X:<digits>Y:<digits>` anywhere in `s`.
pub fn parse_xy(s: &str) -> Option<(u32, u32)> {
    let xi = s.find("X:")?;
    let rest = &s[xi + 2..];
    let xd: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let rest = &rest[xd.len()..];
    let rest = rest.strip_prefix("Y:")?;
    let yd: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if xd.is_empty() || yd.is_empty() {
        return None;
    }
    // A number that runs into a glyph in doubt may be missing digits: Y:796
    // read as "Y:7??" must not come back as 7.
    if rest[yd.len()..].starts_with('?') {
        return None;
    }
    Some((xd.parse().ok()?, yd.parse().ok()?))
}

/// The digits of a number drawn with thousands separators (`1,157`). `None`
/// if anything else is in the string.
pub fn parse_number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit() || c == ',') {
        return None;
    }
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sample_segments_and_reads_back_as_its_label() {
        let (reader, problems) = Reader::from_samples();
        assert!(problems.is_empty(), "{problems:?}");
        for line in LABELS
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            let cols: Vec<&str> = line.split('\t').collect();
            let (file, ink, text) = (cols[0], Ink::parse(cols[1]).unwrap(), cols[2]);
            let bytes = SAMPLES.iter().find(|(n, _)| *n == file).unwrap().1;
            let img = nautilus_core::image::decode_png(bytes).unwrap();
            let got = reader.text(&img, Rect::new(0, 0, img.width, img.height), ink);
            let got: String = got
                .chars()
                .zip(text.chars())
                .map(|(g, w)| if w == '_' { '_' } else { g })
                .collect();
            assert_eq!(got, text, "{file}");
        }
    }

    /// Leave-one-out: each sample read with templates from the *other*
    /// samples only — reading a sample back against itself always succeeds,
    /// so this is the honest test. It asserts the property the callers rely
    /// on: a glyph is either read correctly or refused as `?`, and never read
    /// as a *different* digit. A digit drawn in one sample only is refused
    /// here, which is the reader working as intended.
    #[test]
    fn without_its_own_templates_a_sample_is_refused_never_misread() {
        let lines: Vec<&str> = LABELS
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .collect();
        let (all, _) = Reader::from_samples();
        let (mut wrong, mut read, mut refused) = (Vec::new(), 0, 0);
        for (source, line) in lines.iter().enumerate() {
            let cols: Vec<&str> = line.split('\t').collect();
            let (file, ink, text) = (cols[0], Ink::parse(cols[1]).unwrap(), cols[2]);
            let others = Reader {
                templates: all
                    .templates
                    .iter()
                    .filter(|t| t.source != source)
                    .map(|t| Template {
                        ch: t.ch,
                        shape: t.shape.clone(),
                        source: t.source,
                    })
                    .collect(),
            };
            let bytes = SAMPLES.iter().find(|(n, _)| *n == file).unwrap().1;
            let img = nautilus_core::image::decode_png(bytes).unwrap();
            let glyphs = others.read(&img, Rect::new(0, 0, img.width, img.height), ink);
            let got: String = glyphs.iter().map(|g| g.ch).collect();
            if std::env::var("GLYPH_DIST").is_ok() {
                for (w, g) in text.chars().zip(glyphs.iter()) {
                    println!(
                        "DIST {} want {w} got {} d {:.4} second {:.4}",
                        file, g.ch, g.dist, g.second
                    );
                }
            }
            for (w, g) in text.chars().zip(got.chars()) {
                if !w.is_ascii_digit() {
                    continue;
                }
                match g {
                    '?' => refused += 1,
                    g if g == w => read += 1,
                    g => wrong.push(format!("{file}: {w} read as {g} (want {text}, got {got})")),
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        // Most digits must still be read, or the test passes by refusing everything.
        assert!(read > refused * 5, "read {read}, refused {refused}");
    }

    #[test]
    fn coordinates_parse_only_when_whole() {
        assert_eq!(parse_xy("??X:1140Y:811"), Some((1140, 811)));
        assert_eq!(parse_xy("K:SoS3-5142X:1131Y:806"), Some((1131, 806)));
        assert_eq!(parse_xy("X:11?0Y:811"), None);
        assert_eq!(parse_xy("X:Y:811"), None);
        assert_eq!(parse_xy("X:1156Y:7??"), None, "a doubt after the digits");
        assert_eq!(parse_xy("X:1156Y:796"), Some((1156, 796)));
        assert_eq!(parse_number("1,157"), Some(1157));
        assert_eq!(parse_number("1,1?7"), None);
    }
}
#[cfg(test)]
mod debug {
    use super::*;
    /// `NAUTILUS_GLYPHS="shot.png:x1,y1,x2,y2:dark;..." cargo test glyph_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn glyph_probe() {
        let spec = std::env::var("NAUTILUS_GLYPHS").unwrap_or_default();
        for item in spec.split(';').filter(|s| !s.is_empty()) {
            let parts: Vec<&str> = item.split(':').collect();
            let img = nautilus_core::image::decode_png(&std::fs::read(parts[0]).unwrap()).unwrap();
            let n: Vec<u32> = parts[1].split(',').map(|v| v.parse().unwrap()).collect();
            let ink = Ink::parse(parts[2]).unwrap();
            let g = Reader::builtin().read(&img, Rect::new(n[0], n[1], n[2], n[3]), ink);
            let text: String = g.iter().map(|g| g.ch).collect();
            let worst = g.iter().map(|g| g.dist).fold(0.0, f32::max);
            println!("{item} => {text:?} ({} glyphs, worst {worst:.3})", g.len());
            if std::env::var("NAUTILUS_GLYPHS_SEGS").is_ok() {
                let spans: Vec<String> = g.iter().map(|g| format!("{}-{}", g.x1, g.x2)).collect();
                println!("   {}", spans.join(" "));
            }
        }
    }
}
