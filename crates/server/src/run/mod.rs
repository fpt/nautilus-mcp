//! `nautilus_run`: built-in commands — whole objectives, not primitives.
//!
//! The primitives (`android_tap`, `android_observe`, …) are enough for a
//! model that can plan a twelve-step sequence, check each step against a
//! screenshot and recover when one misfires. On Call of Dragons that was
//! Claude, and not codex or qwen. So the sequences that were rediscovered
//! every session live here, as commands, each of which **checks every step it
//! takes against the screen** and stops with a reason — and a picture of where
//! it stopped — rather than carrying on blind.
//!
//! Commands are not MCP tools: one `nautilus_run` tool takes a command line,
//! so the tool list stays the same size however many commands there are, and
//! `help` is the catalogue. They act only through the same tools a client
//! could call (`android_tap`, `android_observe`), routed through the hub, so
//! they work against the in-process core and the Swift core alike, and the
//! frame store's staleness rules still hold.
//!
//! App knowledge lives in its own module (`cod.rs`), and nothing outside it
//! knows any game exists. What an app *looks like* is a content pack
//! (`pack.rs`, `contentpacks/`): the `pack.*` commands (`pack_cmd.rs`) find
//! any pack's templates on the screen with no app code at all.

mod cod;
pub mod matcher;
pub mod pack;
mod pack_cmd;
pub mod vision;

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use base64::Engine as _;
use nautilus_core::RawImage;
use serde_json::{json, Map, Value};

pub const RUN: &str = "nautilus_run";

/// What a command needs from the hub: a tool call, answered as the MCP
/// result value the tool produced.
pub trait Device {
    fn call_tool(&mut self, name: &str, args: Value) -> Value;
}

/// One command line, split: positional words and `key=value` options.
pub struct Line {
    pub name: String,
    pub pos: Vec<String>,
    pub opts: Map<String, Value>,
}

impl Line {
    pub fn parse(s: &str) -> std::result::Result<Line, String> {
        let mut words = s.split_whitespace();
        let name = words
            .next()
            .ok_or_else(|| "empty command; try `help`".to_string())?
            .to_string();
        let (mut pos, mut opts) = (Vec::new(), Map::new());
        for w in words {
            match w.split_once('=') {
                Some((k, v)) if !k.is_empty() => {
                    opts.insert(k.to_string(), Value::String(v.to_string()));
                }
                _ => pos.push(w.to_string()),
            }
        }
        Ok(Line { name, pos, opts })
    }

    pub fn opt(&self, key: &str) -> Option<&str> {
        self.opts.get(key).and_then(Value::as_str)
    }

    pub fn num<T: std::str::FromStr>(
        &self,
        key: &str,
        default: T,
    ) -> std::result::Result<T, String> {
        match self.opt(key) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|_| format!("{key}={v}: not a valid number")),
        }
    }

    /// Positional argument `i` as a number.
    pub fn arg<T: std::str::FromStr>(
        &self,
        i: usize,
        what: &str,
    ) -> std::result::Result<T, String> {
        let v = self.pos.get(i).ok_or_else(|| format!("missing {what}"))?;
        v.parse()
            .map_err(|_| format!("{what}: {v:?} is not a number"))
    }
}

/// A command's answer.
pub struct Outcome {
    /// The structured result; becomes the JSON text the client reads.
    pub data: Value,
    /// Pictures worth sending: a screenshot of what was opened, crops of
    /// what was found. Base64 PNG.
    pub images: Vec<String>,
}

impl Outcome {
    pub fn data(data: Value) -> Self {
        Self {
            data,
            images: vec![],
        }
    }
}

/// Why a command stopped. `shot` is the screen at that moment, so the caller
/// can see where it stopped rather than guess.
pub struct Failure {
    pub message: String,
    pub shot: Option<String>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            message,
            shot: None,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Failure::from(message.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Failure>;

pub struct Command {
    pub name: &'static str,
    pub usage: &'static str,
    /// One line, for the tool description and `help`.
    pub summary: &'static str,
    /// The rest, for `help <command>`.
    pub details: &'static str,
    pub run: fn(&mut Session, &Line) -> Result<Outcome>,
    /// Reads the app's UI state off a screenshot. When present, every result
    /// of the command — success or failure — ends with it as `"ui"`, so the
    /// caller always knows where the command left the screen.
    pub ui: Option<fn(&Shot) -> Value>,
}

fn commands() -> Vec<&'static Command> {
    cod::COMMANDS.iter().chain(pack_cmd::COMMANDS).collect()
}

/// A screenshot, decoded, in the coordinate space commands are written in.
pub struct Shot {
    pub img: RawImage,
    /// The PNG as the device sent it, for handing back to the caller.
    pub png: String,
}

/// The reference screen every coordinate in a command is written against: the
/// Retroid Pocket 3+ in landscape, where every command was measured. Taps are
/// sent normalized, so they land in the same place on another screen of the
/// same shape; screenshots of another size are resampled to this one before
/// anything reads them.
pub const REF_W: u32 = 1336;
pub const REF_H: u32 = 752;

pub struct Session<'a> {
    dev: &'a mut dyn Device,
    device: Option<String>,
    /// Each step taken, in order: returned with the result, and above all
    /// with a failure, so a caller can tell which step stopped it.
    pub steps: Vec<String>,
    started: Instant,
    /// Size of the last screenshot, as the device sent it.
    pub native: Option<(u32, u32)>,
    /// Commands give up rather than run past this; a client's own tool-call
    /// timeout would otherwise end it with nothing reported at all.
    pub budget: Duration,
    /// The last screenshot, while no action has happened since: the final
    /// UI state is read from it instead of taking another.
    fresh: Option<Shot>,
}

impl<'a> Session<'a> {
    pub fn new(dev: &'a mut dyn Device, device: Option<String>) -> Self {
        Self {
            dev,
            device,
            steps: vec![],
            started: Instant::now(),
            native: None,
            budget: Duration::from_secs(150),
            fresh: None,
        }
    }

    pub fn step(&mut self, s: impl Into<String>) {
        let t = self.started.elapsed().as_secs_f32();
        self.steps.push(format!("{t:5.1}s {}", s.into()));
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn over_budget(&self) -> bool {
        self.started.elapsed() > self.budget
    }

    fn with_device(&self, mut args: Value) -> Value {
        if let (Some(d), Some(o)) = (&self.device, args.as_object_mut()) {
            o.insert("device".into(), Value::String(d.clone()));
        }
        args
    }

    /// Call a tool; a tool error becomes a command failure.
    pub fn tool(&mut self, name: &str, args: Value) -> Result<Value> {
        let args = self.with_device(args);
        let v = self.dev.call_tool(name, args);
        if v.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(Failure::from(format!("{name}: {}", result_text(&v))));
        }
        Ok(v)
    }

    pub fn observe(&mut self) -> Result<Shot> {
        self.observe_at(REF_W, REF_H)
    }

    /// A screenshot resampled to `w` x `h`: a content pack's reference
    /// screen, which need not be this module's.
    pub fn observe_at(&mut self, w: u32, h: u32) -> Result<Shot> {
        let v = self.tool("android_observe", json!({}))?;
        let png = v["content"]
            .as_array()
            .and_then(|c| c.iter().find(|i| i["type"] == "image"))
            .and_then(|i| i["data"].as_str())
            .ok_or_else(|| Failure::from("android_observe returned no image"))?
            .to_string();
        let img = nautilus_core::image::decode_png_base64(&png)
            .map_err(|e| Failure::from(format!("screenshot: {e}")))?;
        self.native = Some((img.width, img.height));
        let img = if (img.width, img.height) == (w, h) {
            img
        } else {
            resample(&img, w, h)
        };
        self.fresh = Some(Shot {
            img: RawImage {
                width: img.width,
                height: img.height,
                rgba: img.rgba.clone(),
            },
            png: String::new(),
        });
        Ok(Shot { img, png })
    }

    /// Tap at a point in reference pixels.
    pub fn tap(&mut self, x: u32, y: u32, what: &str) -> Result<()> {
        self.tap_on(x, y, (REF_W, REF_H), what)
    }

    /// Tap at a point in the pixels of a `screen`-sized reference.
    pub fn tap_on(&mut self, x: u32, y: u32, screen: (u32, u32), what: &str) -> Result<()> {
        self.step(format!("tap {what} ({x},{y})"));
        self.fresh = None;
        let (nx, ny) = (x as f64 / screen.0 as f64, y as f64 / screen.1 as f64);
        self.tool("android_tap", json!({ "x": nx, "y": ny }))?;
        Ok(())
    }

    pub fn sleep(&mut self, secs: f32) {
        self.fresh = None;
        std::thread::sleep(Duration::from_secs_f32(secs));
    }

    /// A failure carrying the current screen, downscaled by half: what the
    /// caller needs to see is the layout, not the pixels.
    /// The UI state now, for the end of a command: from the last screenshot
    /// if nothing has happened since, else from a new one.
    pub fn final_ui(&mut self, read: fn(&Shot) -> Value) -> Value {
        let shot = match self.fresh.take() {
            Some(s) => Ok(s),
            None => self.observe(),
        };
        match shot {
            Ok(s) => read(&s),
            Err(f) => json!({ "screen": "unknown", "error": f.message }),
        }
    }

    pub fn fail(&mut self, message: impl Into<String>) -> Failure {
        let shot = self.observe().ok().map(|s| half(&s.img));
        Failure {
            message: message.into(),
            shot,
        }
    }
}

fn result_text(v: &Value) -> String {
    v["content"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|i| i["text"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

/// Nearest-neighbour resampling, for a screen that is not the reference size.
pub fn resample(img: &RawImage, w: u32, h: u32) -> RawImage {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let sy = (y as u64 * img.height as u64 / h as u64) as u32;
        for x in 0..w {
            let sx = (x as u64 * img.width as u64 / w as u64) as u32;
            let s = ((sy * img.width + sx) * 4) as usize;
            let d = ((y * w + x) * 4) as usize;
            rgba[d..d + 4].copy_from_slice(&img.rgba[s..s + 4]);
        }
    }
    RawImage {
        width: w,
        height: h,
        rgba,
    }
}

/// A region of an image as its own image.
pub fn crop(img: &RawImage, r: vision::Rect) -> RawImage {
    let r = r.clip(img);
    let mut rgba = Vec::with_capacity((r.w() * r.h() * 4) as usize);
    for y in r.y1..r.y2 {
        let s = ((y * img.width + r.x1) * 4) as usize;
        rgba.extend_from_slice(&img.rgba[s..s + (r.w() * 4) as usize]);
    }
    RawImage {
        width: r.w(),
        height: r.h(),
        rgba,
    }
}

/// Images stacked top to bottom, left-aligned, on white.
pub fn stack(parts: &[RawImage]) -> RawImage {
    let w = parts.iter().map(|p| p.width).max().unwrap_or(1);
    let h: u32 = parts.iter().map(|p| p.height + 4).sum::<u32>().max(1);
    let mut rgba = vec![255u8; (w * h * 4) as usize];
    let mut y0 = 0;
    for p in parts {
        for y in 0..p.height {
            let s = (y * p.width * 4) as usize;
            let d = (((y0 + y) * w) * 4) as usize;
            rgba[d..d + (p.width * 4) as usize]
                .copy_from_slice(&p.rgba[s..s + (p.width * 4) as usize]);
        }
        y0 += p.height + 4;
    }
    RawImage {
        width: w,
        height: h,
        rgba,
    }
}

pub fn png(img: &RawImage) -> String {
    nautilus_core::image::encode_png(img)
        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
        .unwrap_or_default()
}

/// Half size, box-filtered, as base64 PNG.
pub fn half(img: &RawImage) -> String {
    let (w, h) = (img.width / 2, img.height / 2);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            for c in 0..4 {
                let mut s = 0u32;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    s +=
                        img.rgba[(((2 * y + dy) * img.width + 2 * x + dx) * 4 + c) as usize] as u32;
                }
                rgba[((y * w + x) * 4 + c) as usize] = (s / 4) as u8;
            }
        }
    }
    png(&RawImage {
        width: w,
        height: h,
        rgba,
    })
}

// ============================================================================
// The tool
// ============================================================================

pub fn definition() -> Value {
    let mut list = String::new();
    for c in commands() {
        let _ = writeln!(list, "- {}: {}", c.usage, c.summary);
    }
    json!({
        "name": RUN,
        "description": format!(
            "Run a built-in command: a whole objective (go to a map coordinate, list your \
             marches, survey what is around) carried out through the android_ tools, \
             checking every step against the screen. Prefer a command to doing the same \
             thing by hand with android_tap. A command that cannot finish stops and says \
             which step failed, with a screenshot of where it stopped.\n\n\
             Commands (`help <command>` for details):\n{list}\
             - help [command]: this list, or one command in full\n\n\
             Options are key=value after the arguments; device=<serial|model> picks a \
             device when several are bound; verbose=1 adds every step taken."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": { "type": "string",
                    "description": "The command line, e.g. \"cod.goto 1140 810\" or \"help\"" },
            },
            "required": ["command"],
        },
    })
}

pub fn run(dev: &mut dyn Device, args: &Map<String, Value>) -> Value {
    let Some(text) = args.get("command").and_then(Value::as_str) else {
        return error(
            "missing string `command`; try {\"command\": \"help\"}",
            None,
            &[],
        );
    };
    let line = match Line::parse(text) {
        Ok(l) => l,
        Err(e) => return error(&e, None, &[]),
    };
    if line.name == "help" {
        return help(line.pos.first().map(String::as_str));
    }
    let Some(cmd) = commands().into_iter().find(|c| c.name == line.name) else {
        let names: Vec<&str> = commands().iter().map(|c| c.name).collect();
        return error(
            &format!(
                "unknown command {:?}. Commands: {}, help",
                line.name,
                names.join(", ")
            ),
            None,
            &[],
        );
    };
    let device = line.opt("device").map(String::from);
    let mut session = Session::new(dev, device);
    let result = (cmd.run)(&mut session, &line);
    let ui = cmd.ui.map(|read| session.final_ui(read));
    match result {
        Ok(out) => {
            let mut data = out.data;
            if let Some(o) = data.as_object_mut() {
                if let Some(ui) = ui {
                    o.entry("ui").or_insert(ui);
                }
                o.insert("command".into(), Value::String(text.to_string()));
                let took = (session.elapsed().as_secs_f64() * 10.0).round() / 10.0;
                o.insert("took_s".into(), json!(took));
                if line.opt("verbose") == Some("1") {
                    o.insert("steps".into(), json!(session.steps));
                }
            }
            let mut content = vec![json!({ "type": "text",
                "text": serde_json::to_string_pretty(&data).unwrap_or_default() })];
            for i in out.images {
                content.push(json!({ "type": "image", "data": i, "mimeType": "image/png" }));
            }
            json!({ "content": content, "isError": false })
        }
        Err(f) => {
            let mut message = format!("{} failed: {}", line.name, f.message);
            if let Some(ui) = ui {
                message.push_str(&format!("\n\nui: {ui}"));
            }
            error(&message, f.shot, &session.steps)
        }
    }
}

fn error(message: &str, shot: Option<String>, steps: &[String]) -> Value {
    let mut text = message.to_string();
    if !steps.is_empty() {
        text.push_str("\n\nSteps taken:\n");
        for s in steps {
            text.push_str(s);
            text.push('\n');
        }
    }
    let mut content = vec![json!({ "type": "text", "text": text })];
    if let Some(s) = shot {
        content.push(json!({ "type": "text", "text": "The screen when it stopped (half size):" }));
        content.push(json!({ "type": "image", "data": s, "mimeType": "image/png" }));
    }
    json!({ "content": content, "isError": true })
}

fn help(which: Option<&str>) -> Value {
    let text = match which {
        None => {
            let mut s = String::from("Commands:\n");
            for c in commands() {
                let _ = writeln!(s, "  {:<28} {}", c.usage, c.summary);
            }
            s.push_str("\n`help <command>` for one in full. Options are key=value; device=<serial|model> picks a device.");
            s
        }
        Some(name) => match commands().into_iter().find(|c| c.name == name) {
            Some(c) => format!("{}\n\n{}\n\n{}", c.usage, c.summary, c.details),
            None => {
                return error(
                    &format!("no command {name:?}; `help` lists them"),
                    None,
                    &[],
                )
            }
        },
    };
    json!({ "content": [{ "type": "text", "text": text }], "isError": false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_splits_into_words_and_options() {
        let l = Line::parse("cod.goto 1140  810 device=Retroid").unwrap();
        assert_eq!(l.name, "cod.goto");
        assert_eq!(l.pos, vec!["1140", "810"]);
        assert_eq!(l.opt("device"), Some("Retroid"));
        assert_eq!(l.arg::<u32>(0, "x").unwrap(), 1140);
        assert!(l.arg::<u32>(2, "z").is_err());
        assert!(Line::parse("   ").is_err());
    }

    struct NoDevice;
    impl Device for NoDevice {
        fn call_tool(&mut self, name: &str, _: Value) -> Value {
            json!({ "content": [{ "type": "text", "text": format!("Unknown tool: {name}") }], "isError": true })
        }
    }

    #[test]
    fn help_lists_every_command_and_unknown_ones_are_refused() {
        let r = run(
            &mut NoDevice,
            json!({"command": "help"}).as_object().unwrap(),
        );
        let text = r["content"][0]["text"].as_str().unwrap();
        for c in commands() {
            assert!(text.contains(c.name), "{} missing from help", c.name);
        }
        let r = run(
            &mut NoDevice,
            json!({"command": "cod.nope"}).as_object().unwrap(),
        );
        assert_eq!(r["isError"], true);
    }

    #[test]
    fn without_a_device_a_command_fails_and_says_why() {
        let r = run(
            &mut NoDevice,
            json!({"command": "cod.state"}).as_object().unwrap(),
        );
        assert_eq!(r["isError"], true);
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("android_observe"), "{text}");
    }
}
