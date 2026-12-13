//! Finding a known picture on the screen: template matching, and nothing
//! more.
//!
//! The game draws its widgets at one size, and every screenshot is resampled
//! to the reference size before anything looks at it, so a button is the same
//! pixels every time it appears. That makes plain template matching enough —
//! no scales, no rotation, no keypoints, no OpenCV. A template is a PNG cut
//! from a real screenshot (`templates/`), with an area to look in and a score
//! it must reach (`templates.tsv`).
//!
//! **The score** is normalised cross-correlation over the template's pixels
//! with the three channels taken together as one vector: brightness and
//! contrast changes (a panel dimming the map behind it) barely move it, while
//! colour still counts — a red button with a blue button's shape does not
//! match. **Transparent pixels are ignored**, so an icon drawn over the moving
//! map is compared on the icon alone.
//!
//! **It refuses rather than guesses**, like the digit reader: `find` answers
//! only when the best place reaches the template's score *and* beats the
//! best place elsewhere in the area by `MARGIN`. Two places that look alike
//! are an answer of "not sure", not a coin toss.
//!
//! Speed comes from looking at a reduced copy first and refining only the few
//! best places at full size, inside an area that is usually a few hundred
//! pixels across.

use std::collections::HashMap;
use std::sync::OnceLock;

use nautilus_core::RawImage;

use super::vision::Rect;

/// How much better than the best place elsewhere a match must be.
pub const MARGIN: f32 = 0.1;

/// Below this the template's own pixels vary too little to correlate
/// against: a flat template matches any flat patch.
const MIN_SPREAD: f32 = 8.0;

/// RGB as floats, for one area of a screen.
struct Plane {
    w: u32,
    h: u32,
    px: Vec<[f32; 3]>,
}

impl Plane {
    fn of(img: &RawImage, r: Rect) -> Plane {
        let r = r.clip(img);
        let mut px = Vec::with_capacity((r.w() * r.h()) as usize);
        for y in r.y1..r.y2 {
            for x in r.x1..r.x2 {
                let i = ((y * img.width + x) * 4) as usize;
                px.push([
                    img.rgba[i] as f32,
                    img.rgba[i + 1] as f32,
                    img.rgba[i + 2] as f32,
                ]);
            }
        }
        Plane {
            w: r.w(),
            h: r.h(),
            px,
        }
    }

    /// Box-averaged by `f` in both directions.
    fn reduce(&self, f: u32) -> Plane {
        let (w, h) = (self.w / f, self.h / f);
        let mut px = Vec::with_capacity((w * h) as usize);
        let n = (f * f) as f32;
        for y in 0..h {
            for x in 0..w {
                let mut s = [0.0f32; 3];
                for dy in 0..f {
                    for dx in 0..f {
                        let p = self.px[((y * f + dy) * self.w + x * f + dx) as usize];
                        for (acc, v) in s.iter_mut().zip(p) {
                            *acc += v;
                        }
                    }
                }
                px.push([s[0] / n, s[1] / n, s[2] / n]);
            }
        }
        Plane { w, h, px }
    }
}

/// A template's opaque pixels, zero-mean over all three channels together,
/// at one reduction.
struct Pattern {
    w: u32,
    h: u32,
    /// (x, y, value with the mean taken off)
    pts: Vec<(u32, u32, [f32; 3])>,
    norm: f32,
}

impl Pattern {
    fn new(rgba: &RawImage, f: u32) -> Option<Pattern> {
        let (w, h) = (rgba.width / f, rgba.height / f);
        let mut pts = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (mut s, mut a) = ([0.0f32; 3], 0.0f32);
                for dy in 0..f {
                    for dx in 0..f {
                        let i = (((y * f + dy) * rgba.width + x * f + dx) * 4) as usize;
                        for (c, v) in s.iter_mut().enumerate() {
                            *v += rgba.rgba[i + c] as f32;
                        }
                        a += rgba.rgba[i + 3] as f32;
                    }
                }
                let n = (f * f) as f32;
                // Half or more opaque counts; the rest is background.
                if a / n >= 128.0 {
                    pts.push((x, y, [s[0] / n, s[1] / n, s[2] / n]));
                }
            }
        }
        let count = (pts.len() * 3) as f32;
        let mean = pts.iter().map(|p| p.2[0] + p.2[1] + p.2[2]).sum::<f32>() / count;
        for p in pts.iter_mut() {
            for v in p.2.iter_mut() {
                *v -= mean;
            }
        }
        let norm = pts
            .iter()
            .map(|p| p.2[0] * p.2[0] + p.2[1] * p.2[1] + p.2[2] * p.2[2])
            .sum::<f32>()
            .sqrt();
        // Too flat to tell from any flat patch.
        (norm / count.sqrt() >= MIN_SPREAD).then_some(Pattern { w, h, pts, norm })
    }

    /// The correlation with the plane at (x, y), -1..1. Summed in f64: the
    /// squares of a few thousand pixel values lose the variance of a flat
    /// patch in f32, and the score runs past 1.
    fn score(&self, plane: &Plane, x: u32, y: u32) -> f32 {
        let (mut st, mut s, mut ss) = (0.0f64, 0.0f64, 0.0f64);
        for &(dx, dy, t) in &self.pts {
            let p = plane.px[((y + dy) * plane.w + x + dx) as usize];
            for (pc, tc) in p.into_iter().zip(t) {
                let v = pc as f64;
                st += tc as f64 * v;
                s += v;
                ss += v * v;
            }
        }
        let n = (self.pts.len() * 3) as f64;
        let var = ss - s * s / n;
        if var <= 1.0 {
            return 0.0;
        }
        (st / (self.norm as f64 * var.sqrt())) as f32
    }
}

/// A picture to look for, and where.
pub struct Template {
    /// Where it may be, in reference pixels.
    pub area: Rect,
    /// The score a match must reach.
    pub min_score: f32,
    w: u32,
    h: u32,
    /// The reduction the first pass looks at.
    factor: u32,
    full: Pattern,
    coarse: Pattern,
}

/// Where a template was found, in screen pixels. The scores are for
/// diagnosing a match (the tests, the screenshot harness); callers use `rect`.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct Match {
    pub rect: Rect,
    pub score: f32,
    /// The best score anywhere else in the area (not overlapping this one).
    pub runner_up: f32,
}

impl Template {
    pub fn from_png(
        name: &str,
        bytes: &[u8],
        area: Rect,
        min_score: f32,
    ) -> Result<Template, String> {
        let img = nautilus_core::image::decode_png(bytes).map_err(|e| format!("{name}: {e}"))?;
        // Small templates are reduced less: a 20 px icon at a quarter is 5 px
        // of mush.
        let factor = (img.width.min(img.height) / 12).clamp(1, 4);
        let full = Pattern::new(&img, 1).ok_or(format!("{name}: too flat to match"))?;
        let coarse = Pattern::new(&img, factor).ok_or(format!("{name}: too flat when reduced"))?;
        Ok(Template {
            area,
            min_score,
            w: img.width,
            h: img.height,
            factor,
            full,
            coarse,
        })
    }

    /// Up to `max` places scoring at least `floor`, best first, overlaps
    /// removed.
    fn places(&self, img: &RawImage, area: Rect, floor: f32, max: usize) -> Vec<(Rect, f32)> {
        let area = area.clip(img);
        if area.w() < self.w || area.h() < self.h {
            return vec![];
        }
        let f = self.factor;
        let plane = Plane::of(img, area);
        let small = plane.reduce(f);
        // Pass 1: everywhere, reduced.
        let mut cands = Vec::new();
        if small.w >= self.coarse.w && small.h >= self.coarse.h {
            for y in 0..=small.h - self.coarse.h {
                for x in 0..=small.w - self.coarse.w {
                    cands.push((x, y, self.coarse.score(&small, x, y)));
                }
            }
        }
        cands.sort_by(|a, b| b.2.total_cmp(&a.2));
        // Keep separated peaks only: a match is surrounded by near-matches.
        let (sep_x, sep_y) = ((self.coarse.w / 2).max(1), (self.coarse.h / 2).max(1));
        let mut peaks: Vec<(u32, u32)> = Vec::new();
        for (x, y, _) in cands {
            if peaks.len() >= max * 3 + 2 {
                break;
            }
            if peaks
                .iter()
                .all(|&(px, py)| px.abs_diff(x) >= sep_x || py.abs_diff(y) >= sep_y)
            {
                peaks.push((x, y));
            }
        }
        // Pass 2: each peak at full size, a little either side.
        let reach = f as i64 + 1;
        let mut found: Vec<(Rect, f32)> = Vec::new();
        for (px, py) in peaks {
            let (mut best, mut at) = (f32::MIN, (0, 0));
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let x = (px * f) as i64 + dx;
                    let y = (py * f) as i64 + dy;
                    if x < 0 || y < 0 || x as u32 + self.w > plane.w || y as u32 + self.h > plane.h
                    {
                        continue;
                    }
                    let s = self.full.score(&plane, x as u32, y as u32);
                    if s > best {
                        best = s;
                        at = (x as u32, y as u32);
                    }
                }
            }
            if best == f32::MIN {
                continue;
            }
            let r = Rect::new(
                area.x1 + at.0,
                area.y1 + at.1,
                area.x1 + at.0 + self.w,
                area.y1 + at.1 + self.h,
            );
            found.push((r, best));
        }
        found.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut kept: Vec<(Rect, f32)> = Vec::new();
        for (r, s) in found {
            if kept.iter().all(|(k, _)| !overlaps(k, &r)) {
                kept.push((r, s));
            }
        }
        kept.retain(|(_, s)| *s >= floor);
        kept.truncate(max);
        kept
    }

    /// The one place in `area` (the template's own area if `None`), or
    /// nothing if no place is good enough or two are too alike.
    pub fn find_in(&self, img: &RawImage, area: Option<Rect>) -> Option<Match> {
        let places = self.places(img, area.unwrap_or(self.area), f32::MIN, 2);
        let (rect, score) = *places.first()?;
        let runner_up = places.get(1).map(|p| p.1).unwrap_or(-1.0);
        (score >= self.min_score && score - runner_up >= MARGIN).then_some(Match {
            rect,
            score,
            runner_up,
        })
    }

    pub fn find(&self, img: &RawImage) -> Option<Match> {
        self.find_in(img, None)
    }

    /// The best score anywhere in an area, for diagnosis.
    #[cfg(test)]
    pub fn best(&self, img: &RawImage, area: Option<Rect>) -> Option<(Rect, f32)> {
        self.places(img, area.unwrap_or(self.area), f32::MIN, 1)
            .first()
            .copied()
    }
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    // More than a quarter of the smaller one.
    let w = a.x2.min(b.x2).saturating_sub(a.x1.max(b.x1));
    let h = a.y2.min(b.y2).saturating_sub(a.y1.max(b.y1));
    w * h * 4 > (a.w() * a.h()).min(b.w() * b.h())
}

const TABLE: &str = include_str!("templates/templates.tsv");

macro_rules! templates {
    ($($f:literal),* $(,)?) => { &[$(($f, include_bytes!(concat!("templates/", $f)) as &[u8])),*] };
}

/// The template files, compiled in. Every file `templates.tsv` names must be
/// listed here; the test says which one is missing.
const FILES: &[(&str, &[u8])] = templates![
    "recall.png",
    "march-toggle.png",
    "back-arrow.png",
    "label-gather.png",
    "label-create-march.png",
    "label-march.png",
    "label-join.png",
    "title-march-panel.png",
    "btn-to-city.png",
    "btn-to-map.png",
];

fn load() -> (HashMap<String, Template>, Vec<String>) {
    let mut out = HashMap::new();
    let mut problems = Vec::new();
    for line in TABLE
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let cols: Vec<&str> = line.split('\t').collect();
        let [name, file, area, score] = cols[..] else {
            problems.push(format!("bad line: {line}"));
            continue;
        };
        let Some((_, bytes)) = FILES.iter().find(|(f, _)| *f == file) else {
            problems.push(format!("{file} is not listed in FILES"));
            continue;
        };
        let nums: Vec<u32> = area
            .split(',')
            .filter_map(|n| n.trim().parse().ok())
            .collect();
        let (Ok(score), &[x1, y1, x2, y2]) = (score.trim().parse::<f32>(), &nums[..]) else {
            problems.push(format!("{name}: bad area or score"));
            continue;
        };
        match Template::from_png(name, bytes, Rect::new(x1, y1, x2, y2), score) {
            Ok(t) => {
                out.insert(name.to_string(), t);
            }
            Err(e) => problems.push(e),
        }
    }
    (out, problems)
}

/// A built-in template by name. Unknown names are a programming error, and
/// the test loads every one.
pub fn template(name: &str) -> &'static Template {
    static ALL: OnceLock<HashMap<String, Template>> = OnceLock::new();
    ALL.get_or_init(|| {
        let (all, problems) = load();
        for p in problems {
            eprintln!("nautilus-mcp: template: {p}");
        }
        all
    })
    .get(name)
    .unwrap_or_else(|| panic!("no template named {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(bytes: &[u8]) -> RawImage {
        nautilus_core::image::decode_png(bytes).unwrap()
    }

    #[test]
    fn every_template_loads() {
        let (all, problems) = load();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            all.len(),
            FILES.len(),
            "a file is listed but not in templates.tsv"
        );
    }

    macro_rules! cases {
        ($($f:literal),* $(,)?) => { &[$(($f, include_bytes!(concat!("templates/cases/", $f)) as &[u8])),*] };
    }

    /// Crops of real screens, each with the templates it must and must not
    /// show (`cases.tsv`). Searched whole, not in the template's area.
    const CASES: &[(&str, &[u8])] = cases![
        "recall-yes.png",
        "recall-yes-2.png",
        "recall-gone.png",
        "toggle-five.png",
        "toggle-one.png",
        "toggle-none.png",
        "toggle-sand.png",
        "back-daily.png",
        "back-compose.png",
        "back-inventory.png",
        "back-none-marches.png",
        "back-none-select.png",
        "back-none-march-panel.png",
        "gather-panel.png",
        "empty-panel.png",
        "select-card.png",
        "compose-go.png",
        "alliance-mine-gather.png",
        "darkling-attack.png",
        "alliance-join.png",
        "quest-rows.png",
        "panel-title-four.png",
        "panel-title-five.png",
        "panel-title-daily.png",
        "corner-city.png",
        "corner-map.png",
        "corner-map-2.png",
        "corner-daily.png",
        "corner-compose.png",
    ];

    #[test]
    fn templates_find_what_they_should_and_nothing_else() {
        let table = include_str!("templates/cases/cases.tsv");
        let mut failures = Vec::new();
        let mut seen = 0;
        for line in table
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        {
            let cols: Vec<&str> = line.split('\t').collect();
            let [file, name, want] = cols[..] else {
                panic!("bad line: {line}")
            };
            let (_, bytes) = CASES
                .iter()
                .find(|(f, _)| *f == file)
                .unwrap_or_else(|| panic!("{file} not in CASES"));
            let img = image(bytes);
            let t = template(name);
            let whole = Rect::new(0, 0, img.width, img.height);
            let got = t.find_in(&img, Some(whole));
            let best = t.best(&img, Some(whole));
            let ok = match want {
                "yes" => got.is_some(),
                "no" => got.is_none(),
                _ => panic!("want is yes or no: {line}"),
            };
            if !ok {
                failures.push(format!(
                    "{file}: {name} want {want}, got {got:?} (best {best:?})"
                ));
            }
            seen += 1;
        }
        assert!(seen >= CASES.len(), "every case file is used");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn a_template_finds_itself_exactly() {
        for line in TABLE
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        {
            let cols: Vec<&str> = line.split('\t').collect();
            let (name, file) = (cols[0], cols[1]);
            let (_, bytes) = FILES.iter().find(|(f, _)| *f == file).unwrap();
            let img = image(bytes);
            let t = template(name);
            // Pasted onto grey, offset by an odd amount.
            let mut canvas = RawImage {
                width: img.width + 37,
                height: img.height + 23,
                rgba: vec![128; ((img.width + 37) * (img.height + 23) * 4) as usize],
            };
            for y in 0..img.height {
                for x in 0..img.width {
                    let s = ((y * img.width + x) * 4) as usize;
                    let d = (((y + 11) * canvas.width + x + 19) * 4) as usize;
                    if img.rgba[s + 3] >= 128 {
                        canvas.rgba[d..d + 4].copy_from_slice(&img.rgba[s..s + 4]);
                    }
                }
            }
            let whole = Rect::new(0, 0, canvas.width, canvas.height);
            let m = t
                .find_in(&canvas, Some(whole))
                .unwrap_or_else(|| panic!("{file} not found"));
            assert_eq!((m.rect.x1, m.rect.y1), (19, 11), "{file}");
            assert!(m.score > 0.99, "{file}: {}", m.score);
        }
    }
}
