//! `pack.*`: any content pack's templates, on the screen, with no app code.
//!
//! A pack built from a test play is usable at once: `pack.screen` says which
//! of its screens is showing, `pack.find` where its templates are, and
//! `pack.tap` presses one it has found and checks what came of it. These are
//! generic on purpose — anything that needs to know what a button *does*
//! belongs in an app's own module, as `cod.rs` is for Call of Dragons.

use std::time::Duration;

use serde_json::{json, Value};

use super::matcher::Match;
use super::pack::{self, Named, Pack};
use super::{half, Command, Line, Outcome, Result, Session, Shot};

pub const COMMANDS: &[Command] = &[
    Command {
        name: "pack.list",
        usage: "pack.list",
        summary: "the content packs: built in, and found in the pack directories",
        details: "Built-in packs are compiled from contentpacks/ in the source tree. At run time \
                  packs are also read from $NAUTILUS_PACKS (a path list), else \
                  ~/.config/nautilus/contentpacks/; a built-in name wins over a directory of the \
                  same name. Any pack.* command also takes a directory path in place of a name.",
        run: list,
        ui: None,
    },
    Command {
        name: "pack.check",
        usage: "pack.check <pack|dir>",
        summary: "check a pack offline: it loads, each template finds itself, every case comes out as cases.tsv says",
        details: "Needs no device. Reports failures (the pack is not fit to use until they are \
                  gone), templates with no case that should find them or none that should not, \
                  and for glyph samples how many digits are read with each sample's own \
                  templates left out. Give a directory path to check a pack being built; a \
                  built-in pack's cases are compiled into the tests only (cargo test).",
        run: check,
        ui: None,
    },
    Command {
        name: "pack.find",
        usage: "pack.find <pack> [template|prefix*]... [misses=1] [many=1] [shot=1]",
        summary: "where a pack's templates are on the screen now (all of them, or those named)",
        details: "Each hit: rect and centre in the pack's reference pixels, tap (normalized, for \
                  android_tap), score and the runner-up elsewhere in its area. A template is \
                  found only when it reaches its score and beats every other place by 0.1. \
                  misses=1 lists the rest with their best score; many=1 reports every place \
                  reaching the score (rows of one thing); shot=1 adds a half-size screenshot.",
        run: find,
        ui: None,
    },
    Command {
        name: "pack.screen",
        usage: "pack.screen <pack> [shot=1]",
        summary: "which of the pack's screens (screens.tsv) is showing, and the templates seen",
        details: "Screens are tried in the order screens.tsv lists them; the first whose \
                  templates are all found (and none of its excluded ones) is the answer, else \
                  null.",
        run: screen,
        ui: None,
    },
    Command {
        name: "pack.tap",
        usage: "pack.tap <pack> <template> [expect=<template>] [wait=5]",
        summary: "tap a template found on the screen, then check what came of it",
        details: "Refuses when the template is not found, or is in the pack's no_tap list. With \
                  expect=, waits up to wait= seconds for that template to appear and fails if \
                  it does not; without, reports whether the tapped one is still there and the \
                  screen after.",
        run: tap,
        ui: None,
    },
];

fn pack_arg(line: &Line) -> std::result::Result<Named, String> {
    let name = line
        .pos
        .first()
        .ok_or("missing the pack: a name from pack.list, or a directory")?;
    pack::resolve(name)
}

fn describe(p: &Pack) -> Value {
    json!({
        "name": p.name,
        "title": p.title,
        "app": p.app,
        "description": p.description,
        "source": p.source.origin(),
        "reference": [p.reference.0, p.reference.1],
        "templates": p.templates().count(),
        "screens": p.screens.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        "glyphs": p.reader().is_some(),
        "problems": p.problems,
    })
}

fn list(_: &mut Session, _: &Line) -> Result<Outcome> {
    let mut packs: Vec<Value> = pack::builtin_names()
        .into_iter()
        .filter_map(pack::builtin)
        .map(describe)
        .collect();
    let mut shadowed = Vec::new();
    for (name, dir) in pack::found() {
        if pack::builtin(&name).is_some() {
            shadowed.push(json!({"name": name, "dir": dir.display().to_string(),
                "note": "a built-in pack has this name; give the directory path to use this one"}));
            continue;
        }
        match pack::Pack::load(pack::Source::Dir(dir.clone())) {
            Ok(p) => packs.push(describe(&p)),
            Err(e) => {
                packs.push(json!({"name": name, "source": dir.display().to_string(), "error": e}))
            }
        }
    }
    let dirs: Vec<String> = pack::dirs()
        .iter()
        .map(|d| d.display().to_string())
        .collect();
    Ok(Outcome::data(json!({
        "packs": packs,
        "shadowed": shadowed,
        "searched": dirs,
    })))
}

fn check(_: &mut Session, line: &Line) -> Result<Outcome> {
    let p = pack_arg(line)?;
    let mut data = p.check().json();
    data["pack"] = describe(&p);
    Ok(Outcome::data(data))
}

fn hit(p: &Pack, name: &str, m: &Match) -> Value {
    let (w, h) = (p.reference.0 as f64, p.reference.1 as f64);
    let r = m.rect;
    let round = |v: f64| (v * 10000.0).round() / 10000.0;
    let mut v = json!({
        "template": name,
        "rect": [r.x1, r.y1, r.x2, r.y2],
        "at": [r.cx(), r.cy()],
        "tap": [round(r.cx() as f64 / w), round(r.cy() as f64 / h)],
        "score": (m.score * 100.0).round() / 100.0,
    });
    if m.runner_up > -1.0 {
        v["runner_up"] = json!((m.runner_up * 100.0).round() / 100.0);
    }
    v
}

/// Template names matching the words given: exact, or `prefix*`.
fn selected<'a>(p: &'a Pack, words: &[String]) -> std::result::Result<Vec<&'a str>, String> {
    if words.is_empty() {
        return Ok(p.templates().map(|(n, _)| n).collect());
    }
    let mut out = Vec::new();
    for w in words {
        let before = out.len();
        for (n, _) in p.templates() {
            let ok = match w.strip_suffix('*') {
                Some(prefix) => n.starts_with(prefix),
                None => n == w,
            };
            if ok && !out.contains(&n) {
                out.push(n);
            }
        }
        if out.len() == before {
            return Err(format!("{}: no template matches {w:?}", p.name));
        }
    }
    Ok(out)
}

fn shoot(sess: &mut Session, p: &Pack) -> Result<Shot> {
    sess.observe_at(p.reference.0, p.reference.1)
}

fn find(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let p = pack_arg(line)?;
    let names = selected(&p, &line.pos[1..])?;
    let s = shoot(sess, &p)?;
    let many = line.opt("many") == Some("1");
    let (mut found, mut misses) = (Vec::new(), Vec::new());
    for name in names {
        let t = p.template(name).unwrap();
        let hits: Vec<Match> = if many {
            t.find_all(&s.img, None)
        } else {
            t.find(&s.img).into_iter().collect()
        };
        if hits.is_empty() {
            if line.opt("misses") == Some("1") {
                let best = t.best(&s.img, None);
                misses.push(json!({
                    "template": name,
                    "best": best.map(|b| (b.1 * 100.0).round() / 100.0),
                    "best_at": best.map(|b| [b.0.cx(), b.0.cy()]),
                    "needs": t.min_score,
                }));
            } else {
                misses.push(json!(name));
            }
        }
        found.extend(hits.iter().map(|m| hit(&p, name, m)));
    }
    let mut out = Outcome::data(json!({ "pack": p.name, "found": found, "not_found": misses }));
    if line.opt("shot") == Some("1") {
        out.images.push(half(&s.img));
    }
    Ok(out)
}

/// The first matching screen, and every template the screens mention that
/// is visible.
fn read_screen(p: &Pack, s: &Shot) -> (Option<String>, Vec<String>) {
    let mut names: Vec<&str> = Vec::new();
    for sc in &p.screens {
        for t in sc.all.iter().chain(&sc.none) {
            if !names.contains(&t.as_str()) {
                names.push(t);
            }
        }
    }
    let visible: Vec<String> = names
        .into_iter()
        .filter(|n| p.template(n).and_then(|t| t.find(&s.img)).is_some())
        .map(String::from)
        .collect();
    let screen = p
        .screen(&|t| visible.iter().any(|v| v == t))
        .map(|s| s.name.clone());
    (screen, visible)
}

fn screen(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let p = pack_arg(line)?;
    if p.screens.is_empty() {
        return Err(format!(
            "{} has no screens.tsv; pack.find lists what is visible",
            p.name
        )
        .into());
    }
    let s = shoot(sess, &p)?;
    let (screen, visible) = read_screen(&p, &s);
    let mut out = Outcome::data(json!({ "pack": p.name, "screen": screen, "visible": visible }));
    if line.opt("shot") == Some("1") {
        out.images.push(half(&s.img));
    }
    Ok(out)
}

fn tap(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let p = pack_arg(line)?;
    let name = line
        .pos
        .get(1)
        .ok_or("missing the template to tap")?
        .as_str();
    let t = p
        .template(name)
        .ok_or_else(|| format!("{}: no template {name}", p.name))?;
    if p.no_tap.iter().any(|n| n == name) {
        return Err(format!(
            "{}: {name} is in the pack's no_tap list; it is not pressed",
            p.name
        )
        .into());
    }
    let expect = match line.opt("expect") {
        Some(e) => Some((
            e,
            p.template(e)
                .ok_or_else(|| format!("{}: no template {e}", p.name))?,
        )),
        None => None,
    };
    let wait: f32 = line.num("wait", 5.0)?;
    let s = shoot(sess, &p)?;
    let Some(m) = t.find(&s.img) else {
        let best = t.best(&s.img, None).map(|b| b.1).unwrap_or(-1.0);
        return Err(sess.fail(format!(
            "{name} is not on the screen (best {best:.2}, needs {:.2}); nothing was tapped",
            t.min_score
        )));
    };
    let before = hit(&p, name, &m);
    sess.tap_on(m.rect.cx(), m.rect.cy(), p.reference, name)?;

    let mut data = json!({ "pack": p.name, "tapped": before });
    if let Some((e, et)) = expect {
        let started = sess.elapsed();
        loop {
            sess.sleep(0.8);
            let s = shoot(sess, &p)?;
            if let Some(m) = et.find(&s.img) {
                data["expected"] = hit(&p, e, &m);
                break;
            }
            if sess.elapsed() - started > Duration::from_secs_f32(wait) {
                return Err(sess.fail(format!(
                    "tapped {name}, and {e} did not appear within {wait} s"
                )));
            }
        }
    } else {
        sess.sleep(1.5);
        let s = shoot(sess, &p)?;
        data["still_visible"] = json!(t.find(&s.img).is_some());
        if !p.screens.is_empty() {
            data["screen"] = json!(read_screen(&p, &s).0);
        }
    }
    Ok(Outcome::data(data))
}
