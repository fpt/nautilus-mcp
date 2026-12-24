//! Content packs: what an app looks like, kept apart from the code that
//! looks.
//!
//! The matcher (`matcher.rs`) and the digit reader (`vision.rs`) know nothing
//! about any game. A pack is a directory that does:
//!
//! ```text
//! contentpacks/<name>/
//!   pack.toml        name, title, app package, the reference screen size
//!   templates.tsv    name, file, area, min score, [scales] — one per line
//!   templates/*.png  the pictures, cut from real screenshots (alpha 0 = ignore)
//!   screens.tsv      optional: a screen is the templates found on it
//!   glyphs/          optional: labels.tsv and crops, for the digit reader
//!   cases/           cases.tsv and crops of real screens, with yes/no per template
//! ```
//!
//! Every pack under `contentpacks/` is compiled in (`build.rs`); the `cod.*`
//! commands use the built-in `cod` pack. A pack can also be read from a
//! directory at run time — `$NAUTILUS_PACKS`, else
//! `~/.config/nautilus/contentpacks/`, or a path given to a `pack.*` command —
//! which is how a new pack is built and checked without rebuilding the hub.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use nautilus_core::RawImage;

use super::matcher::Template;
use super::vision::{self, Reader, Rect};
use crate::log::log;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/packs.rs"));
}

type Files = &'static [(&'static str, &'static [u8])];

/// Where a pack's files come from.
pub enum Source {
    Embedded { files: Files, cases: Option<Files> },
    Dir(PathBuf),
}

impl Source {
    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        match self {
            Source::Embedded { files, cases } => files
                .iter()
                .chain(cases.unwrap_or(&[]).iter())
                .find(|(f, _)| *f == rel)
                .map(|(_, b)| b.to_vec()),
            Source::Dir(d) => {
                // A pack's own files only: no absolute paths, no `..`.
                let p = Path::new(rel);
                if p.is_absolute() || p.components().any(|c| c.as_os_str() == "..") {
                    return None;
                }
                std::fs::read(d.join(p)).ok()
            }
        }
    }

    fn text(&self, rel: &str) -> Option<String> {
        self.read(rel).and_then(|b| String::from_utf8(b).ok())
    }

    pub fn origin(&self) -> String {
        match self {
            Source::Embedded { .. } => "built in".into(),
            Source::Dir(d) => d.display().to_string(),
        }
    }

    /// Whether the crops in `cases/` can be read: always from a directory,
    /// and for a built-in pack only in the tests.
    fn has_cases(&self) -> bool {
        match self {
            Source::Embedded { cases, .. } => cases.is_some(),
            Source::Dir(_) => true,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    title: Option<String>,
    app: Option<String>,
    reference: Option<[u32; 2]>,
    description: Option<String>,
    #[serde(default)]
    no_tap: Vec<String>,
}

/// A screen, as `screens.tsv` defines it.
pub struct Screen {
    pub name: String,
    pub all: Vec<String>,
    pub none: Vec<String>,
}

pub struct Pack {
    pub name: String,
    pub title: String,
    pub app: Option<String>,
    pub description: Option<String>,
    /// The screen size every area in the pack is measured on.
    pub reference: (u32, u32),
    /// Templates in the order `templates.tsv` lists them.
    templates: Vec<(String, Template)>,
    /// The template table as written, for checks: (name, file).
    files: Vec<(String, String)>,
    reader: Option<Reader>,
    pub screens: Vec<Screen>,
    /// Templates `pack.tap` refuses to press: whatever costs something or
    /// cannot be undone (attack, buy, relocate).
    pub no_tap: Vec<String>,
    /// What could not be loaded. A pack with problems still loads the rest;
    /// `pack.check` and the tests refuse it.
    pub problems: Vec<String>,
    pub source: Source,
}

fn lines(s: &str) -> impl Iterator<Item = &str> {
    s.lines()
        .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl Pack {
    pub fn load(source: Source) -> Result<Pack, String> {
        let manifest = source
            .text("pack.toml")
            .ok_or_else(|| format!("{}: no pack.toml", source.origin()))?;
        let m: Manifest = toml::from_str(&manifest)
            .map_err(|e| format!("{}: pack.toml: {e}", source.origin()))?;
        let mut problems = Vec::new();
        if !valid_name(&m.name) {
            problems.push(format!(
                "pack name {:?}: use up to 32 of a-z, 0-9, - and _",
                m.name
            ));
        }
        if let Source::Dir(d) = &source {
            if d.file_name().map(|f| f.to_string_lossy() != m.name) == Some(true) {
                problems.push(format!(
                    "pack.toml names the pack {:?}, its directory is {:?}",
                    m.name,
                    d.file_name().unwrap_or_default()
                ));
            }
        }
        let reference = m
            .reference
            .map(|[w, h]| (w, h))
            .unwrap_or((super::REF_W, super::REF_H));

        let mut templates: Vec<(String, Template)> = Vec::new();
        let mut files = Vec::new();
        let table = source.text("templates.tsv").unwrap_or_else(|| {
            problems.push("no templates.tsv".into());
            String::new()
        });
        for line in lines(&table) {
            match template_line(&source, line, reference) {
                Ok((name, file, t)) => {
                    if templates.iter().any(|(n, _)| *n == name) {
                        problems.push(format!("{name}: listed twice"));
                        continue;
                    }
                    files.push((name.clone(), file));
                    templates.push((name, t));
                }
                Err(e) => problems.push(e),
            }
        }

        let reader = source.text("glyphs/labels.tsv").map(|labels| {
            let (r, p) = Reader::from_samples(&labels, &|f| source.read(&format!("glyphs/{f}")));
            problems.extend(p.into_iter().map(|p| format!("glyphs: {p}")));
            r
        });

        let mut screens = Vec::new();
        if let Some(table) = source.text("screens.tsv") {
            for line in lines(&table) {
                let cols: Vec<&str> = line.split('\t').collect();
                let list = |s: &str| -> Vec<String> {
                    s.split(',')
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .map(String::from)
                        .collect()
                };
                let (name, all, none) = match cols[..] {
                    [n, a] => (n, list(a), vec![]),
                    [n, a, x] => (n, list(a), list(x)),
                    _ => {
                        problems.push(format!("screens.tsv: bad line: {line}"));
                        continue;
                    }
                };
                for t in all.iter().chain(&none) {
                    if !templates.iter().any(|(n, _)| n == t) {
                        problems.push(format!("screens.tsv: {name}: no template {t}"));
                    }
                }
                if all.is_empty() {
                    problems.push(format!("screens.tsv: {name}: names no template to find"));
                }
                screens.push(Screen {
                    name: name.to_string(),
                    all,
                    none,
                });
            }
        }

        for t in &m.no_tap {
            if !templates.iter().any(|(n, _)| n == t) {
                problems.push(format!("pack.toml: no_tap names no template {t}"));
            }
        }

        Ok(Pack {
            no_tap: m.no_tap,
            title: m.title.unwrap_or_else(|| m.name.clone()),
            name: m.name,
            app: m.app,
            description: m.description,
            reference,
            templates,
            files,
            reader,
            screens,
            problems,
            source,
        })
    }

    pub fn template(&self, name: &str) -> Option<&Template> {
        self.templates
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t)
    }

    pub fn templates(&self) -> impl Iterator<Item = (&str, &Template)> {
        self.templates.iter().map(|(n, t)| (n.as_str(), t))
    }

    /// The digit reader built from the pack's `glyphs/`, if it has them.
    pub fn reader(&self) -> Option<&Reader> {
        self.reader.as_ref()
    }

    /// The first screen in `screens.tsv` that `found` satisfies.
    pub fn screen<'a>(&'a self, found: &dyn Fn(&str) -> bool) -> Option<&'a Screen> {
        self.screens
            .iter()
            .find(|s| s.all.iter().all(|t| found(t)) && !s.none.iter().any(|t| found(t)))
    }

    /// Everything the tests check, for any pack: it loads cleanly, each
    /// template finds itself, each case crop shows exactly the templates
    /// `cases.tsv` says, and the glyph samples read back.
    pub fn check(&self) -> Check {
        let mut c = Check {
            failures: self.problems.clone(),
            ..Check::default()
        };
        for (name, file) in &self.files {
            let (Some(t), Some(bytes)) = (
                self.template(name),
                self.source.read(&format!("templates/{file}")),
            ) else {
                continue;
            };
            match self_find(t, &bytes) {
                Ok(()) => c.templates += 1,
                Err(e) => c.failures.push(format!("{name}: {e}")),
            }
        }

        if !self.source.has_cases() {
            c.notes.push(
                "cases are compiled into the tests only; check the pack's directory to run them"
                    .into(),
            );
        } else if let Some(table) = self.source.text("cases/cases.tsv") {
            let mut covered: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
            for line in lines(&table) {
                let cols: Vec<&str> = line.split('\t').collect();
                let [file, name, want] = cols[..] else {
                    c.failures.push(format!("cases.tsv: bad line: {line}"));
                    continue;
                };
                let Some(t) = self.template(name) else {
                    c.failures
                        .push(format!("cases.tsv: {file}: no template {name}"));
                    continue;
                };
                let Some(img) = self
                    .source
                    .read(&format!("cases/{file}"))
                    .and_then(|b| nautilus_core::image::decode_png(&b).ok())
                else {
                    c.failures
                        .push(format!("cases.tsv: {file}: missing or not a PNG"));
                    continue;
                };
                let whole = Rect::new(0, 0, img.width, img.height);
                let got = t.find_in(&img, Some(whole));
                let ok = match want {
                    "yes" => got.is_some(),
                    "no" => got.is_none(),
                    _ => {
                        c.failures
                            .push(format!("cases.tsv: want is yes or no: {line}"));
                        continue;
                    }
                };
                let e = covered.entry(name).or_default();
                if want == "yes" {
                    e.0 += 1;
                } else {
                    e.1 += 1;
                }
                if ok {
                    c.cases += 1;
                } else {
                    let best = t.best(&img, Some(whole));
                    c.failures.push(format!(
                        "case {file}: {name} want {want}, got {} (best {})",
                        got.map(|m| format!(
                            "{:.2} at {},{} next {:.2}",
                            m.score, m.rect.x1, m.rect.y1, m.runner_up
                        ))
                        .unwrap_or_else(|| "nothing".into()),
                        best.map(|b| format!("{:.2} at {},{}", b.1, b.0.x1, b.0.y1))
                            .unwrap_or_else(|| "none".into()),
                    ));
                }
            }
            for (name, _) in &self.files {
                match covered.get(name.as_str()) {
                    None => c.untested.push(format!("{name}: no case")),
                    Some((0, _)) => c.untested.push(format!("{name}: no yes case")),
                    Some((_, 0)) => c.untested.push(format!("{name}: no no case")),
                    _ => {}
                }
            }
        } else {
            c.notes
                .push("no cases/cases.tsv: nothing says what each template must not match".into());
        }

        if let Some(labels) = self.source.text("glyphs/labels.tsv") {
            let s = vision::check_samples(&labels, &|f| self.source.read(&format!("glyphs/{f}")));
            // The reader's own load problems are already in `problems`.
            c.failures.extend(
                s.failures
                    .into_iter()
                    .filter(|f| !self.problems.iter().any(|p| p.ends_with(f.as_str()))),
            );
            c.glyphs = Some((s.read, s.refused));
        }
        c.failures.dedup();
        c
    }
}

#[derive(Default, Debug)]
pub struct Check {
    /// Anything wrong: the pack is not fit to use until these are gone.
    pub failures: Vec<String>,
    /// Templates with no case that should find them, or none that should not.
    pub untested: Vec<String>,
    pub notes: Vec<String>,
    /// Templates that found themselves; cases that came out as stated.
    pub templates: usize,
    pub cases: usize,
    /// Leave-one-out over the glyph samples: digits read, digits refused.
    pub glyphs: Option<(usize, usize)>,
}

impl Check {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": self.failures.is_empty(),
            "failures": self.failures,
            "untested": self.untested,
            "notes": self.notes,
            "templates_found_themselves": self.templates,
            "cases_passed": self.cases,
            "glyphs_leave_one_out": self.glyphs.map(|(r, x)| serde_json::json!({"read": r, "refused": x})),
        })
    }
}

/// One `templates.tsv` line: name, file, area, min score, and optionally the
/// scales to look at ("0.9,1,1.1"; without it the template's own size only).
fn template_line(
    source: &Source,
    line: &str,
    reference: (u32, u32),
) -> Result<(String, String, Template), String> {
    let cols: Vec<&str> = line.split('\t').collect();
    let (name, file, area, score, scales) = match cols[..] {
        [n, f, a, s] => (n, f, a, s, "1"),
        [n, f, a, s, k] => (n, f, a, s, k),
        _ => {
            return Err(format!(
                "templates.tsv: bad line (want 4 or 5 tab-separated columns): {line}"
            ))
        }
    };
    if !valid_name(name) {
        return Err(format!("{name:?}: use a-z, 0-9, - and _"));
    }
    let scales = scales
        .split(',')
        .map(|k| k.trim().parse::<f32>())
        .collect::<Result<Vec<_>, _>>()
        .ok()
        .filter(|s| !s.is_empty() && s.iter().all(|&k| (0.25..=4.0).contains(&k)))
        .ok_or(format!("{name}: bad scales {scales:?}"))?;
    let bytes = source
        .read(&format!("templates/{file}"))
        .ok_or(format!("{name}: no file templates/{file}"))?;
    let nums: Vec<u32> = area
        .split(',')
        .filter_map(|n| n.trim().parse().ok())
        .collect();
    let (Ok(score), &[x1, y1, x2, y2]) = (score.trim().parse::<f32>(), &nums[..]) else {
        return Err(format!("{name}: bad area or score"));
    };
    if x1 >= x2 || y1 >= y2 || x2 > reference.0 || y2 > reference.1 {
        return Err(format!(
            "{name}: area {x1},{y1},{x2},{y2} is empty or off the {}x{} screen",
            reference.0, reference.1
        ));
    }
    if !(0.0..=1.0).contains(&score) {
        return Err(format!("{name}: min score {score} is not in 0..1"));
    }
    let t = Template::from_png(name, &bytes, Rect::new(x1, y1, x2, y2), score, &scales)?;
    let fits = t.size();
    if fits.0 > x2 - x1 || fits.1 > y2 - y1 {
        return Err(format!(
            "{name}: the picture ({}x{}) is bigger than its area",
            fits.0, fits.1
        ));
    }
    Ok((name.to_string(), file.to_string(), t))
}

/// The template pasted onto grey at an odd offset must be found there, and
/// nearly perfectly.
fn self_find(t: &Template, bytes: &[u8]) -> Result<(), String> {
    let img = nautilus_core::image::decode_png(bytes).map_err(|e| e.to_string())?;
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
        .ok_or("does not find itself pasted onto grey")?;
    if (m.rect.x1, m.rect.y1) != (19, 11) || m.score <= 0.99 {
        return Err(format!(
            "finds itself at {},{} scoring {:.3}, not at 19,11 near 1",
            m.rect.x1, m.rect.y1, m.score
        ));
    }
    Ok(())
}

fn embedded_source(name: &str) -> Option<Source> {
    let files = embedded::PACKS.iter().find(|(n, _)| *n == name)?.1;
    #[cfg(test)]
    let cases = embedded::PACK_CASES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c);
    #[cfg(not(test))]
    let cases = None;
    Some(Source::Embedded { files, cases })
}

/// The built-in packs, loaded once.
fn builtins() -> &'static Vec<Pack> {
    static ALL: OnceLock<Vec<Pack>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut out = Vec::new();
        for (name, _) in embedded::PACKS {
            match Pack::load(embedded_source(name).unwrap()) {
                Ok(p) => {
                    for problem in &p.problems {
                        log(&format!("content pack {name}: {problem}"));
                    }
                    out.push(p);
                }
                Err(e) => log(&format!("content pack {name}: {e}")),
            }
        }
        out
    })
}

pub fn builtin(name: &str) -> Option<&'static Pack> {
    builtins().iter().find(|p| p.name == name)
}

pub fn builtin_names() -> Vec<&'static str> {
    builtins().iter().map(|p| p.name.as_str()).collect()
}

/// Where packs are looked for at run time.
pub fn dirs() -> Vec<PathBuf> {
    match std::env::var("NAUTILUS_PACKS") {
        Ok(v) if !v.is_empty() => std::env::split_paths(&v).collect(),
        _ => std::env::var_os("HOME")
            .map(|h| vec![PathBuf::from(h).join(".config/nautilus/contentpacks")])
            .unwrap_or_default(),
    }
}

/// Packs found in the run-time directories: (name, directory).
pub fn found() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for d in dirs() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut here: Vec<_> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.join("pack.toml").is_file())
            .collect();
        here.sort();
        for p in here {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, p));
            }
        }
    }
    out
}

/// A pack as a command names it: a path (anything with a `/`), else a
/// built-in name, else one in the run-time directories. A run-time pack is
/// read afresh each time, so edits show at the next command.
pub enum Named {
    Builtin(&'static Pack),
    Loaded(Box<Pack>),
}

impl std::ops::Deref for Named {
    type Target = Pack;
    fn deref(&self) -> &Pack {
        match self {
            Named::Builtin(p) => p,
            Named::Loaded(p) => p,
        }
    }
}

pub fn resolve(arg: &str) -> Result<Named, String> {
    if arg.contains('/') {
        let dir = PathBuf::from(arg);
        let dir = dir.canonicalize().map_err(|e| format!("{arg}: {e}"))?;
        return Pack::load(Source::Dir(dir)).map(|p| Named::Loaded(Box::new(p)));
    }
    if let Some(p) = builtin(arg) {
        return Ok(Named::Builtin(p));
    }
    if let Some((_, dir)) = found().into_iter().find(|(n, _)| n == arg) {
        return Pack::load(Source::Dir(dir)).map(|p| Named::Loaded(Box::new(p)));
    }
    let mut names: Vec<String> = builtin_names().into_iter().map(String::from).collect();
    names.extend(found().into_iter().map(|(n, _)| n));
    Err(format!(
        "no content pack {arg:?}; packs: {} (`pack.list`), or give a directory path",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_pack_passes_its_own_check() {
        assert!(!builtin_names().is_empty());
        for name in builtin_names() {
            let p = builtin(name).unwrap();
            let c = p.check();
            assert!(c.failures.is_empty(), "{name}:\n{}", c.failures.join("\n"));
            assert!(c.cases > 0, "{name}: no cases ran");
            if let Some((read, refused)) = c.glyphs {
                // Most digits must still be read, or the check passes by
                // refusing everything.
                assert!(read > refused * 5, "{name}: read {read}, refused {refused}");
            }
        }
    }

    #[test]
    fn every_case_file_is_used() {
        for (name, cases) in embedded::PACK_CASES {
            let table = cases
                .iter()
                .find(|(f, _)| *f == "cases/cases.tsv")
                .map(|(_, b)| std::str::from_utf8(b).unwrap())
                .unwrap_or("");
            for (f, _) in cases.iter().filter(|(f, _)| f.ends_with(".png")) {
                let f = f.trim_start_matches("cases/");
                assert!(
                    lines(table).any(|l| l.split('\t').next() == Some(f)),
                    "{name}: {f} is in cases/ and not in cases.tsv"
                );
            }
        }
    }

    #[test]
    fn every_template_file_is_listed() {
        for (name, files) in embedded::PACKS {
            let p = builtin(name).unwrap();
            for (f, _) in files.iter().filter(|(f, _)| f.starts_with("templates/")) {
                let f = f.trim_start_matches("templates/");
                assert!(
                    p.files.iter().any(|(_, file)| file == f),
                    "{name}: templates/{f} is in no line of templates.tsv"
                );
            }
        }
    }

    #[test]
    fn a_pack_directory_loads_and_reports_its_mistakes() {
        let dir = std::env::temp_dir().join(format!("nautilus-pack-{}", std::process::id()));
        let pack = dir.join("demo");
        std::fs::create_dir_all(pack.join("templates")).unwrap();
        let cod = builtin("cod").unwrap();
        let bytes = cod.source.read("templates/back-arrow.png").unwrap();
        std::fs::write(pack.join("templates/back.png"), bytes).unwrap();
        std::fs::write(pack.join("pack.toml"), "name = \"demo\"\n").unwrap();
        std::fs::write(
            pack.join("templates.tsv"),
            "back\tback.png\t0,0,200,200\t0.8\nghost\tghost.png\t0,0,10,10\t0.8\n",
        )
        .unwrap();
        std::fs::write(pack.join("screens.tsv"), "dialog\tback\nnowhere\tphantom\n").unwrap();
        let p = resolve(pack.to_str().unwrap()).unwrap();
        assert_eq!(p.name, "demo");
        assert_eq!(p.reference, (super::super::REF_W, super::super::REF_H));
        assert!(p.template("back").is_some());
        let c = p.check();
        let all = c.failures.join("\n");
        assert!(all.contains("ghost"), "{all}");
        assert!(all.contains("phantom"), "{all}");
        assert!(c.notes.iter().any(|n| n.contains("cases")), "{:?}", c.notes);
        // Nothing outside the pack is read.
        assert!(p.source.read("../demo/pack.toml").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
