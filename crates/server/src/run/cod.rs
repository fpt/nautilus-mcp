//! Call of Dragons (コール オブ ドラゴンズ, `com.farlightgames.samo.gp.jp`),
//! Japanese client, landscape.
//!
//! Every coordinate here was measured on a Retroid Pocket 3+ (1336x752) and is
//! written in those pixels; see [`super::REF_W`]. Every step a command takes is
//! checked against a fresh screenshot before the next, because in this game a
//! tap that lands somewhere unexpected opens something unexpected: a dismiss
//! tap during development hit an event chest and opened a sale, and the next
//! three taps landed on the sale. A command that cannot confirm where it is
//! stops.
//!
//! Two things are never done, by any command:
//!
//! - **The BACK key.** In this game it opens "quit the game?", not "close".
//! - **A button in a tile panel's first slot.** On an empty tile that is 移転,
//!   which relocates the city. Commands read panels; the only panel button
//!   any of them presses is one it has identified by colour and position.
//!
//! What the game looks like — its templates and its font — is the `cod`
//! content pack (`contentpacks/cod/`), compiled in; this file is what to do
//! with it.

use serde_json::{json, Value};

use super::matcher::Template;
use super::pack;
use super::vision::{
    blobs, fraction, lum, mean_lum, parse_number, parse_xy, sat, Ink, Reader, Rect,
};
use super::{crop, half, png, stack, Command, Failure, Line, Outcome, Result, Session, Shot};

/// The built-in `cod` content pack.
fn cod_pack() -> &'static pack::Pack {
    pack::builtin("cod").expect("the cod content pack is compiled in (contentpacks/cod)")
}

/// A template of the cod pack. A name the pack lacks is a programming error;
/// the pack's tests load every one.
fn template(name: &str) -> &'static Template {
    cod_pack()
        .template(name)
        .unwrap_or_else(|| panic!("no template named {name} in the cod pack"))
}

/// The digit reader, from the cod pack's glyph samples.
fn reader() -> &'static Reader {
    cod_pack()
        .reader()
        .expect("the cod pack has glyphs/labels.tsv")
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "cod.ui_status",
        usage: "cod.ui_status",
        summary: "Where the game is: screen (map, city, a dialog, ...), open panels, the march list — as JSON. Every other command ends with the same, as \"ui\".",
        details: "One screenshot, read by the same detectors the commands use. `screen` is one of map, \
            city, march_panel, march_compose, march_select, alliance_gatherers, promotion, dialog, unknown. \
            On the map: the camera's exact x/y, and `tile_panel` (kind and X/Y) when one is open. \
            In the city: `selected`, the building tapped (its name, or \"unknown\" for one not \
            learned) with the position of its info button, or null. A dialog is named when its \
            title is known: `dialog` (quest, items), `tab` and `title` as drawn. \
            `march_list` is open, closed, or none (no march out — the list is not shown at all). \
            Nothing is tapped. The screenshot is returned too when the screen is not recognised.",
        run: state,
        ui: None,
    },
    Command {
        name: "cod.state",
        usage: "cod.state",
        summary: "The same as cod.ui_status.",
        details: "Kept for callers that learned the earlier name.",
        run: state,
        ui: None,
    },
    Command {
        name: "cod.goto",
        usage: "cod.goto <X> <Y>",
        summary: "Move the camera to an exact map coordinate, through the game's own go-to box.",
        details: "Opens the coordinate box beside the readout, types X and Y on its keypad, \
            checks what it typed before pressing search, and confirms the readout afterwards. \
            No dragging: the camera lands exactly on X/Y, centred on screen, at the game's \
            standard zoom. The target tile is then the centre of the screen (668,376 of \
            1336x752), which cod.inspect taps.",
        run: goto,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.inspect",
        usage: "cod.inspect [<X> <Y>]",
        summary: "What is on a tile: tap it, read its panel (kind, exact X/Y, buttons), close it.",
        details: "With X Y, goes there first; without, inspects the tile at the centre of the \
            screen. Reports kind (empty | resource | darkling | beast | other), the exact \
            coordinates from the panel's footer, the buttons it offers, and a crop of the \
            panel's title and rows for you to read (the level and resource name are \
            Japanese text, e.g. 'Lv.7 金鉱'; 採集者 なし means nobody is gathering there). \
            Nothing in the panel is pressed.",
        run: inspect,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.explore",
        usage: "cod.explore [radius=0] [max=12]",
        summary: "Survey around the camera: every node and creature in view, with exact X/Y and kind.",
        details: "Finds the level badges (the numbered discs under resource nodes, darklings \
            and beasts) on screen, taps each object, reads its panel's footer for the exact \
            coordinates and its buttons for the kind, and closes the panel again. radius=1 \
            also visits the 8 neighbouring views (cod.goto, about 10 tiles apart in X and 6 \
            in Y), radius=2 the 24 around those. max caps how many objects are inspected, \
            nearest first; each takes about 4 seconds. Returns a list sorted by distance from \
            where it started, and one image stacking each object's panel crop in the same \
            order, for reading the names and levels. Objects under the HUD (the top bar, the \
            right-hand column, the chat box) are not inspected.",
        run: explore,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.marches",
        usage: "cod.marches",
        summary: "List your marches: slots used/total, and each march's X/Y and timer.",
        details: "Opens the march panel (部隊管理), reads the slot counter and every row — \
            destination coordinates and the time left — and closes it again. The status \
            word beside the timer (採集中 = gathering, 帰還中 = returning, ...) is in the \
            half-size image of the panel returned with the list.",
        run: marches,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.gather",
        usage: "cod.gather <X> <Y>",
        summary: "Send a new march to gather the resource node at X/Y.",
        details: "Goes to X/Y, taps the node there and checks its panel names that exact tile and is a \
            resource, presses 採集, creates a march (部隊作成) with the game's default heroes and troops, \
            refuses if it has 0 troops, presses 進軍, and confirms a march to X/Y is in the march list. \
            Fails if every march slot is in use. Find nodes with cod.explore.",
        run: gather,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.return",
        usage: "cod.return <row> | <X> <Y> | all",
        summary: "Recall a march home: by its row in cod.marches, by its X/Y, or all of them.",
        details: "Opens the march panel, presses the march's recall button (the game asks no \
            confirmation) and checks the button is gone — the row turns blue (帰還中, returning). \
            Whatever it was gathering stops; what it carries comes home with it. A march already \
            returning has no recall button and is refused.",
        run: recall,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.rally",
        usage: "cod.rally [row=N]",
        summary: "Join an alliance rally on a monster (a darkling fortress) with the default march.",
        details: "Opens 同盟 → 戦争 (the rally list), finds the rallies a march can still join, and joins \
            one: its + → 部隊作成 → 進軍 with the game's default heroes and troops. Confirmed by the \
            joined flag appearing on that row; ends back on the map. With one joinable rally it is \
            chosen; with several, row=N (top to bottom) says which, and without it the list is \
            returned. It joins ONLY rallies whose target it recognises as a monster (闇の城砦, a \
            darkling fortress) — never one on a player or a city — and it never starts a rally. \
            Needs a free march slot (cod.marches).",
        run: rally,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.inventory",
        usage: "cod.inventory [tab=1-6]",
        summary: "Open the item bag (アイテム) and show it. Left open; cod.close shuts it.",
        details: "Taps アイテム in the bottom bar (retrying: it does not always take the first \
            tap), confirms the bag opened, optionally switches to a category tab (1-6, top to \
            bottom along the left edge), and returns a screenshot. Using an item is NOT done \
            here: 使用 in the detail pane spends it.",
        run: inventory,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.daily",
        usage: "cod.daily",
        summary: "Open the daily challenges (デイリー挑戦) and read each row's progress.",
        details: "Opens the quest dialog from the banner under the avatar, switches to the \
            challenge tab, and reads the progress counter of each visible row (e.g. 0/2,000) \
            and whether its button is GO (blue: go and do it) or claim (green: reward ready). \
            Returns the rows and a screenshot for the titles. Left open; cod.close shuts it. \
            Pressing GO or claim is up to you: android_tap at the button's x,y (normalized \
            coordinates are given).",
        run: daily,
        ui: Some(ui_status),
    },
    Command {
        name: "cod.close",
        usage: "cod.close",
        summary: "Back to the plain map: close panels, dialogs and promotions — never with BACK.",
        details: "Repeatedly looks at the screen and closes what it recognises: a tile panel \
            (tap away from it), the march panel, a dialog with a back arrow at the top left, a \
            promotion with an X at the top right, the city view (its map button). Stops when the coordinate readout is visible \
            and no panel is open, or fails with a screenshot of what it could not close. Never \
            sends the BACK key, which in this game asks to quit.",
        run: close,
        ui: Some(ui_status),
    },
];

// ============================================================================
// Where things are (1336x752)
// ============================================================================

/// The coordinate readout, `K:<kingdom> X:<x> Y:<y>`, white over the map.
const READOUT: Rect = Rect::new(300, 6, 520, 38);
/// The magnifier beside the readout: opens the go-to box.
const GOTO_OPEN: (u32, u32) = (286, 21);
/// The go-to box: its fields and its search button.
const BOX_K: Rect = Rect::new(470, 200, 600, 224);
const BOX_X: Rect = Rect::new(645, 200, 738, 224);
const BOX_Y: Rect = Rect::new(762, 200, 848, 224);
const BOX_X_TAP: (u32, u32) = (697, 211);
const BOX_Y_TAP: (u32, u32) = (805, 211);
const BOX_SEARCH: (u32, u32) = (880, 211);
/// The keypad under the X field; the Y field's is the same, 120 px right.
/// Index = digit.
const KEYPAD: [(u32, u32); 10] = [
    (531, 525),
    (490, 309),
    (573, 309),
    (656, 309),
    (490, 381),
    (573, 381),
    (656, 381),
    (490, 453),
    (573, 453),
    (656, 453),
];
const KEY_OK: (u32, u32) = (697, 525);
const KEY_DEL: (u32, u32) = (738, 453);
const KEYPAD_Y_SHIFT: u32 = 120;

/// The screen centre: where the camera's target tile is drawn.
const CENTRE: (u32, u32) = (668, 376);

/// Where on screen a tap reaches the map rather than the HUD.
const MAP_AREA: Rect = Rect::new(130, 165, 1130, 610);
/// The chat box and the mode switch above it, inside MAP_AREA's bounds.
const CHAT: Rect = Rect::new(0, 600, 570, 752);

/// The recall button's x on each march row.
const MARCH_RECALL_X: u32 = 520;
/// On the march composition screen: 兵力 (troops) "20,952/250,000" and
/// 積載量 (load) "859,032", read past their labels.
const MARCH_TROOPS: Rect = Rect::new(764, 651, 922, 677);
const MARCH_LOAD: Rect = Rect::new(778, 684, 905, 708);

/// Tapping the dimmed map left of the march panel closes it.
const MARCH_CLOSE: (u32, u32) = (200, 380);
const MARCH_SLOTS: Rect = Rect::new(1142, 16, 1185, 46);
const MARCH_ROW0_Y: u32 = 128;
const MARCH_ROW_PITCH: u32 = 127;

const ITEMS_BUTTON: (u32, u32) = (1097, 694);
const ITEM_TABS: [(u32, u32); 6] = [
    (105, 170),
    (105, 265),
    (105, 362),
    (105, 458),
    (105, 555),
    (105, 650),
];

const QUEST_BANNER: (u32, u32) = (40, 145);
const QUEST_TAB_CHALLENGES: (u32, u32) = (108, 318);
const DAILY_ROW0_Y: u32 = 288;
const DAILY_ROW_PITCH: u32 = 134;

/// A dialog's back arrow, top left.
const BACK_ARROW: (u32, u32) = (22, 34);
/// 同盟 in the bottom bar, and 戦争 (war) in the alliance dialog.
const ALLIANCE_BUTTON: (u32, u32) = (998, 700);
const ALLIANCE_WAR: (u32, u32) = (605, 470);

// ============================================================================
// Reading the screen
// ============================================================================

/// The camera's coordinates, if the readout is on screen and legible.
fn readout(s: &Shot) -> Option<(u32, u32)> {
    parse_xy(&reader().text(&s.img, READOUT, Ink::Light))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Colour {
    Blue,
    Red,
    Gold,
}

impl Colour {
    fn name(self) -> &'static str {
        match self {
            Colour::Blue => "blue",
            Colour::Red => "red",
            Colour::Gold => "gold",
        }
    }
}

// Buttons are shaded: measured from (64,199,248) down to (27,117,168) across
// one blue button, and (216,75,51) to (145,37,40) across a red one.
fn is_blue(p: [u8; 3]) -> bool {
    p[2] > 150 && p[2] as i32 > p[0] as i32 + 70 && p[1] > 80
}
fn is_red(p: [u8; 3]) -> bool {
    p[0] > 130 && p[0] as i32 > p[1] as i32 + 70 && p[0] as i32 > p[2] as i32 + 70
}
fn is_gold(p: [u8; 3]) -> bool {
    p[0] > 200 && p[1] > 140 && p[1] < 215 && p[2] < 70
}

#[derive(Debug, Clone)]
struct Button {
    colour: Colour,
    rect: Rect,
}

/// The buttons of a tile panel: flat saturated rectangles of button size.
fn buttons(img: &nautilus_core::RawImage, area: Rect) -> Vec<Button> {
    let mut out = Vec::new();
    for (colour, pred) in [
        (Colour::Blue, is_blue as fn([u8; 3]) -> bool),
        (Colour::Red, is_red),
        (Colour::Gold, is_gold),
    ] {
        for b in blobs(img, area, 4, 0.6, pred) {
            let (w, h) = (b.rect.w(), b.rect.h());
            if (70..=230).contains(&w) && (32..=68).contains(&h) && b.fill() > 0.7 {
                out.push(Button {
                    colour,
                    rect: b.rect,
                });
            }
        }
    }
    out.sort_by_key(|b| b.rect.x1);
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Empty,
    Resource,
    Darkling,
    Beast,
    Other,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Empty => "empty",
            Kind::Resource => "resource",
            Kind::Darkling => "darkling",
            Kind::Beast => "beast",
            Kind::Other => "other",
        }
    }
}

/// A tile panel, found by its button row and the footer under it.
#[derive(Debug, Clone)]
struct Panel {
    kind: Kind,
    x: u32,
    y: u32,
    buttons: Vec<Button>,
    /// Roughly the whole panel.
    rect: Rect,
    /// The title and the rows under it: what the caller reads.
    info: Rect,
}

/// The coordinates in a tile panel's footer, under a button row centred at
/// `cx` ending at `y2`. The text spans about 80 px either side of the centre;
/// a box much wider takes in the map beside the panel, which shifts the
/// contrast the reader thresholds against. A few boxes are tried, and the
/// first that parses completely wins — safe, because a read with any glyph
/// in doubt never parses.
fn footer_xy(img: &nautilus_core::RawImage, cx: u32, y2: u32) -> Option<(u32, u32)> {
    // Tight boxes first: the text sits about 10-30 px under the buttons, and
    // a panel low on the screen has the map right under its footer, which a
    // taller box counts as ink. A darkling's panel has a checkbox row
    // (戦闘後駐屯) between its button and its footer, putting the footer
    // about 46 px down; those boxes come last.
    for (top, bottom) in [
        (9, 31),
        (7, 33),
        (11, 29),
        (6, 36),
        (4, 32),
        (8, 40),
        (35, 57),
        (33, 59),
        (37, 55),
    ] {
        for half_w in [100, 120, 90] {
            let r = Rect::new(
                cx.saturating_sub(half_w),
                y2 + top,
                cx + half_w,
                y2 + bottom,
            );
            if let Some(xy) = parse_xy(&reader().text(img, r, Ink::Dark)) {
                return Some(xy);
            }
        }
    }
    None
}

/// The tile panel on screen, if there is one. Recognised by what every tile
/// panel has — a row of buttons with the coordinate footer just below — so a
/// footer that does not parse means no panel, never a guessed one.
fn panel(s: &Shot) -> Option<Panel> {
    let img = &s.img;
    let all = buttons(img, Rect::new(0, 60, 1300, 752));
    // Group into rows: same height band, side by side.
    let mut rows: Vec<Vec<Button>> = Vec::new();
    for b in all {
        match rows.iter_mut().find(|r| {
            let last = r.last().unwrap();
            (last.rect.cy() as i32 - b.rect.cy() as i32).abs() < 12 && b.rect.x1 < last.rect.x2 + 40
        }) {
            Some(r) => r.push(b),
            None => rows.push(vec![b]),
        }
    }
    for row in rows {
        let x1 = row.iter().map(|b| b.rect.x1).min().unwrap();
        let x2 = row.iter().map(|b| b.rect.x2).max().unwrap();
        let y1 = row.iter().map(|b| b.rect.y1).min().unwrap();
        let y2 = row.iter().map(|b| b.rect.y2).max().unwrap();
        let cx = (x1 + x2) / 2;
        let Some((x, y)) = footer_xy(img, cx, y2) else {
            continue;
        };
        let colours: Vec<Colour> = row.iter().map(|b| b.colour).collect();
        let kind = match colours.as_slice() {
            [Colour::Blue, Colour::Red, Colour::Blue] => Kind::Empty,
            [Colour::Blue] => Kind::Resource,
            [Colour::Red] => Kind::Darkling,
            [Colour::Gold] => Kind::Beast,
            _ => Kind::Other,
        };
        let rect = Rect::new(
            cx.saturating_sub(175),
            y1.saturating_sub(330),
            cx + 175,
            y2 + 36,
        );
        let info = Rect::new(
            cx.saturating_sub(170),
            y1.saturating_sub(190),
            cx + 170,
            y1.saturating_sub(4),
        );
        return Some(Panel {
            kind,
            x,
            y,
            buttons: row,
            rect,
            info,
        });
    }
    None
}

fn panel_json(p: &Panel) -> Value {
    let names: &[&str] = match p.kind {
        Kind::Empty => &[
            "relocate city (移転) — never",
            "march attack (進軍攻撃)",
            "station troops (派遣)",
        ],
        Kind::Resource => &["gather (採集)"],
        Kind::Darkling => &["attack (攻撃)"],
        Kind::Beast => &["capture (捕獲) — spends a capture item"],
        Kind::Other => &[],
    };
    let buttons: Vec<Value> = p
        .buttons
        .iter()
        .enumerate()
        .map(|(i, b)| {
            json!({
                "colour": b.colour.name(),
                "label": names.get(i).copied().unwrap_or("?"),
                "at": norm(b.rect.cx(), b.rect.cy()),
            })
        })
        .collect();
    json!({ "kind": p.kind.name(), "x": p.x, "y": p.y, "buttons": buttons })
}

/// Normalized [x, y], for a caller that wants to android_tap something itself.
fn norm(x: u32, y: u32) -> [f64; 2] {
    let r = |v: f64| (v * 1000.0).round() / 1000.0;
    [
        r(x as f64 / super::REF_W as f64),
        r(y as f64 / super::REF_H as f64),
    ]
}

/// The level badges on screen: the numbered discs under nodes and creatures.
/// Translucent, so tinted by whatever is behind (grey to pink), but always
/// unsaturated against the sand, round, about 28 px, with black digits inside.
fn badges(s: &Shot) -> Vec<(u32, u32)> {
    let img = &s.img;
    let pale = |p: [u8; 3]| lum(p) > 150.0 && sat(p) < 62;
    let mut out = Vec::new();
    for b in blobs(img, MAP_AREA, 3, 0.55, pale) {
        let (w, h) = (b.rect.w(), b.rect.h());
        if !(18..=42).contains(&w) || !(18..=42).contains(&h) {
            continue;
        }
        let aspect = w as f32 / h as f32;
        if !(0.7..=1.45).contains(&aspect) || b.fill() < 0.5 {
            continue;
        }
        // Digits: a few near-black pixels in the middle of the disc.
        let inner = Rect::new(
            b.rect.x1 + w / 5,
            b.rect.y1 + h / 5,
            b.rect.x2 - w / 5,
            b.rect.y2 - h / 5,
        );
        let dark = fraction(img, inner, |p| lum(p) < 70.0);
        if !(0.04..=0.5).contains(&dark) {
            continue;
        }
        let (cx, cy) = (b.rect.cx(), b.rect.cy());
        if CHAT.contains(cx, cy) {
            continue;
        }
        out.push((cx, cy));
    }
    out
}

// ============================================================================
// Steps shared by commands
// ============================================================================

/// Observe until the readout is legible (the camera may still be settling),
/// or give up.
fn wait_for_map(sess: &mut Session, tries: u32) -> Result<(Shot, (u32, u32))> {
    for i in 0..tries {
        let s = sess.observe()?;
        if let Some(xy) = readout(&s) {
            return Ok((s, xy));
        }
        if i + 1 < tries {
            sess.sleep(0.7);
        }
    }
    Err(sess.fail(
        "not on the world map: the coordinate readout at the top left is not visible. \
         Something covers it (a dialog, a promotion, the city view). Try cod.close.",
    ))
}

fn keypad_open(s: &Shot, shift: u32) -> bool {
    let (x, y) = KEYPAD[1];
    let key = Rect::new(x + shift - 20, y - 15, x + shift + 20, y + 15);
    fraction(&s.img, key, |p| lum(p) > 185.0 && sat(p) < 30) > 0.6
}

fn box_open(s: &Shot) -> bool {
    // The box is a dark bar holding three darker fields; the K field is
    // always filled in with the kingdom number.
    mean_lum(&s.img, BOX_X) < 110.0
        && mean_lum(&s.img, BOX_Y) < 110.0
        && reader()
            .text(&s.img, BOX_K, Ink::Light)
            .chars()
            .filter(|c| c.is_ascii_digit())
            .count()
            >= 3
}

fn field_value(s: &Shot, field: Rect) -> String {
    reader().text(&s.img, field, Ink::Light)
}

/// Type `value` into one go-to field and confirm that the field shows it.
fn fill_field(
    sess: &mut Session,
    value: u32,
    tap: (u32, u32),
    field: Rect,
    shift: u32,
    which: &str,
) -> Result<()> {
    let mut opened = None;
    for _ in 0..2 {
        sess.tap(tap.0, tap.1, &format!("{which} field"))?;
        sess.sleep(0.5);
        let s = sess.observe()?;
        if keypad_open(&s, shift) {
            opened = Some(s);
            break;
        }
    }
    let Some(s) = opened else {
        return Err(sess.fail(format!("the keypad for {which} did not open")));
    };
    // Whatever the field already holds is deleted first.
    let existing = field_value(&s, field)
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '?')
        .count();
    for _ in 0..existing {
        sess.tap(KEY_DEL.0 + shift, KEY_DEL.1, "delete")?;
    }
    for d in value.to_string().chars() {
        let (x, y) = KEYPAD[d.to_digit(10).unwrap() as usize];
        sess.tap(x + shift, y, &format!("key {d}"))?;
    }
    sess.tap(KEY_OK.0 + shift, KEY_OK.1, "keypad confirm")?;
    sess.sleep(0.4);
    let s = sess.observe()?;
    if keypad_open(&s, shift) {
        return Err(sess.fail(format!("the {which} keypad did not close after confirming")));
    }
    let shown = field_value(&s, field);
    match parse_number(&shown) {
        Some(v) if v == value as u64 => Ok(()),
        _ => Err(sess.fail(format!(
            "the {which} field reads {shown:?} after typing {value}; not searching with it"
        ))),
    }
}

fn goto_xy(sess: &mut Session, x: u32, y: u32) -> Result<()> {
    let (_, here) = wait_for_map(sess, 2)?;
    if here == (x, y) {
        sess.step(format!("already at X:{x} Y:{y}"));
        return Ok(());
    }
    let mut last = here;
    for attempt in 0..2 {
        if attempt > 0 {
            sess.step("retrying the go-to box from the start");
        }
        let mut opened = false;
        for _ in 0..2 {
            sess.tap(GOTO_OPEN.0, GOTO_OPEN.1, "go-to magnifier")?;
            sess.sleep(0.7);
            if box_open(&sess.observe()?) {
                opened = true;
                break;
            }
        }
        if !opened {
            return Err(sess.fail("the go-to box did not open"));
        }
        fill_field(sess, x, BOX_X_TAP, BOX_X, 0, "X")?;
        fill_field(sess, y, BOX_Y_TAP, BOX_Y, KEYPAD_Y_SHIFT, "Y")?;
        sess.tap(BOX_SEARCH.0, BOX_SEARCH.1, "search")?;
        sess.sleep(1.2);
        let (_, got) = wait_for_map(sess, 4)?;
        if got == (x, y) {
            sess.step(format!("readout confirms X:{x} Y:{y}"));
            return Ok(());
        }
        last = got;
    }
    Err(sess.fail(format!(
        "after searching, the readout says X:{} Y:{}, not X:{x} Y:{y} — the coordinate may be \
         outside the map or blocked",
        last.0, last.1
    )))
}

/// Close a tile panel by tapping a map point outside it, and confirm it went.
fn dismiss_panel(sess: &mut Session, p: &Panel, near: (u32, u32)) -> Result<()> {
    let margin =
        |r: &Rect, x: u32, y: u32| x + 25 < r.x1 || x > r.x2 + 25 || y + 25 < r.y1 || y > r.y2 + 25;
    let candidates = [
        near,
        (MAP_AREA.x1 + 40, 430),
        (MAP_AREA.x2 - 40, 430),
        (668, 590),
    ];
    let Some(&(x, y)) = candidates.iter().find(|(x, y)| {
        margin(&p.rect, *x, *y) && MAP_AREA.contains(*x, *y) && !CHAT.contains(*x, *y)
    }) else {
        return Err(sess.fail("no safe place to tap to close the tile panel"));
    };
    for _ in 0..2 {
        sess.tap(x, y, "away from the panel, to close it")?;
        sess.sleep(0.6);
        if panel(&sess.observe()?).is_none() {
            return Ok(());
        }
    }
    Err(sess.fail("the tile panel did not close"))
}

/// Tap a map point and read the panel it opens. Requires that no panel is
/// open before (a tap would then only dismiss it, or worse, press a button).
fn tap_and_read(sess: &mut Session, at: (u32, u32)) -> Result<Option<(Panel, Shot)>> {
    sess.tap(at.0, at.1, "object")?;
    sess.sleep(0.9);
    for i in 0..2 {
        let s = sess.observe()?;
        if let Some(p) = panel(&s) {
            sess.step(format!("panel: {} at X:{} Y:{}", p.kind.name(), p.x, p.y));
            return Ok(Some((p, s)));
        }
        if readout(&s).is_none() {
            return Err(sess.fail(
                "tapping the map opened something that is not a tile panel; stopped (cod.close may clear it)",
            ));
        }
        if i == 0 {
            sess.sleep(0.6);
        }
    }
    sess.step("no panel opened");
    Ok(None)
}

// ============================================================================
// Commands
// ============================================================================

fn state(sess: &mut Session, _: &Line) -> Result<Outcome> {
    let s = sess.observe()?;
    let ui = ui_status(&s);
    let images = if ui["screen"] == "unknown" {
        vec![half(&s.img)]
    } else {
        vec![]
    };
    Ok(Outcome { data: ui, images })
}

/// The UI state, read off one screenshot. Overlays are tested first: a
/// dialog can leave the corner button or the toggle visible, dimmed, behind
/// it.
pub fn ui_status(s: &Shot) -> Value {
    let mut ui = if promo_close(s).is_some() {
        json!({ "screen": "promotion", "close_with": "cod.close" })
    } else if march_panel_open(s) {
        json!({ "screen": "march_panel" })
    } else if march_go(s).is_some() && back_arrow(s) {
        json!({ "screen": "march_compose" })
    } else if back_arrow(s) && template("label-join").find(&s.img).is_some() {
        json!({ "screen": "alliance_gatherers" })
    } else if create_march_button(s).is_some() {
        json!({ "screen": "march_select" })
    } else if back_arrow(s) {
        let mut v = json!({ "screen": "dialog", "dialog": null, "close_with": "cod.close" });
        if let Some((dialog, tab, title)) = dialog_name(s) {
            v["dialog"] = json!(dialog);
            v["title"] = json!(title);
            if let Some(tab) = tab {
                v["tab"] = json!(tab);
            }
        }
        v
    } else if template("btn-to-city").find(&s.img).is_some() || readout(s).is_some() {
        let mut v = json!({ "screen": "map" });
        if let Some((x, y)) = readout(s) {
            v["x"] = json!(x);
            v["y"] = json!(y);
        }
        v["tile_panel"] = panel(s)
            .map(|p| json!({ "kind": p.kind.name(), "x": p.x, "y": p.y }))
            .unwrap_or(Value::Null);
        v
    } else if template("btn-to-map").find(&s.img).is_some() {
        json!({ "screen": "city", "selected": selected_building(s) })
    } else {
        json!({ "screen": "unknown" })
    };
    let screen = ui["screen"].as_str().unwrap_or("").to_string();
    ui["march_list"] = json!(match screen.as_str() {
        "march_panel" => "open",
        "map" | "city" if march_toggle(s).is_some() => "closed",
        "map" | "city" => "none",
        _ => "unknown",
    });
    ui
}

/// Dialogs named by their title (the white text after the back arrow):
/// template, dialog, tab, the title as drawn. The item bag's title is the
/// name of the tab showing.
const DIALOGS: &[(&str, &str, Option<&str>, &str)] = &[
    ("title-quest", "quest", Some("quests"), "クエスト"),
    (
        "title-titans-legacy",
        "quest",
        Some("challenges"),
        "タイタンの遺産",
    ),
    ("title-items-artifacts", "items", Some("artifacts"), "宝具"),
    ("title-items-resources", "items", Some("resources"), "資源"),
    ("title-items-speedups", "items", Some("speedups"), "加速"),
    ("title-items-buffs", "items", Some("buffs"), "バフ"),
    ("title-items-other", "items", Some("other"), "その他"),
    ("title-items-pets", "items", Some("pet_bag"), "ペットバッグ"),
    ("title-alliance", "alliance", None, "同盟"),
    ("title-war", "alliance_war", Some("rallies"), "戦争"),
];

fn dialog_name(s: &Shot) -> Option<(&'static str, Option<&'static str>, &'static str)> {
    DIALOGS
        .iter()
        .filter_map(|(t, d, tab, title)| {
            Some((template(t).find(&s.img)?.score, (*d, *tab, *title)))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, v)| v)
}

/// City buildings, by the name the game draws over a selected one.
const BUILDINGS: &[(&str, &str)] = &[
    ("bld-hall-of-order", "hall_of_order"),
    ("bld-infantry-barracks", "infantry_barracks"),
    ("bld-cavalry-barracks", "cavalry_barracks"),
    ("bld-monastery", "monastery"),
    ("bld-siege-workshop", "siege_workshop"),
    ("bld-alliance-center", "alliance_center"),
    ("bld-market", "market"),
    ("bld-hospital", "hospital"),
];

/// The building selected in the city, if one is: tapping one rings it with
/// buttons, the info button (a blue scroll) always first on the left, and
/// its name above, between the buttons. The ring is looked for at a few
/// sizes, because it pops in with a bounce and the city's zoom is the
/// player's; the name is drawn at one size, and is looked for at that size
/// only — text does not survive a 3% misfit. A ring whose name is not
/// learned, or caught mid-bounce, is `{"building": "unknown"}`: something is
/// selected, and it is not guessed.
fn selected_building(s: &Shot) -> Value {
    let Some(ring) = template("ring-info").find(&s.img) else {
        return Value::Null;
    };
    let r = ring.rect;
    let (cx, cy) = ((r.x1 + r.x2) / 2, (r.y1 + r.y2) / 2);
    // The name sits right of the info button, its top 33-35 px above the
    // button's centre on every ring measured; a narrow band keeps this fast.
    let area = Rect::new(
        r.x1,
        cy.saturating_sub(44),
        (r.x2 + 360).min(super::REF_W),
        cy.saturating_sub(4),
    );
    let name = BUILDINGS
        .iter()
        .filter_map(|(t, n)| Some((template(t).find_in(&s.img, Some(area))?.score, *n)))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, n)| n);
    json!({ "building": name.unwrap_or("unknown"), "info_at": norm(cx, cy) })
}

/// Rally targets this command will join: monsters, never players.
const RALLY_TARGETS: &[(&str, &str)] = &[("rally-target-dark-fortress", "darkling_fortress")];

/// One row of the alliance's rally list (同盟 → 戦争 → 集結).
struct Rally {
    /// The row's line: the + button's centre, or where it would be.
    y: u32,
    /// The green + that joins; absent once joined (or when not joinable).
    join: Option<Rect>,
    /// The green flag at the row's left: this account has a march in it.
    joined: bool,
    /// The target, when it is one of `RALLY_TARGETS`.
    target: Option<&'static str>,
}

impl Rally {
    fn json(&self, row: usize) -> Value {
        json!({
            "row": row,
            "target": self.target.unwrap_or("unknown (not a known monster)"),
            "joined": self.joined,
            "joinable": self.join.is_some(),
        })
    }
}

/// The rows of the rally list on screen, top to bottom. A row is anchored
/// by its + (joinable) or its joined flag, which sits 69 px above the +
/// line at the row's left; the target's name is right of the +.
fn rallies(s: &Shot) -> Vec<Rally> {
    let mut rows: Vec<Rally> = template("rally-join")
        .find_all(&s.img, None)
        .into_iter()
        .map(|m| Rally {
            y: m.rect.cy(),
            join: Some(m.rect),
            joined: false,
            target: None,
        })
        .collect();
    for f in template("rally-joined").find_all(&s.img, None) {
        let y = f.rect.cy() + 69;
        match rows.iter_mut().find(|r| r.y.abs_diff(y) < 30) {
            Some(r) => r.joined = true,
            None => rows.push(Rally {
                y,
                join: None,
                joined: true,
                target: None,
            }),
        }
    }
    rows.sort_by_key(|r| r.y);
    for r in &mut rows {
        let band = Rect::new(980, r.y.saturating_sub(15), 1270, r.y + 40);
        r.target = RALLY_TARGETS
            .iter()
            .find(|(t, _)| template(t).find_in(&s.img, Some(band)).is_some())
            .map(|(_, n)| *n);
    }
    rows
}

/// From the map to the rally list: 同盟, then 戦争, each confirmed by the
/// dialog's title and retried — a tap does not always take.
fn open_rallies(sess: &mut Session) -> Result<Shot> {
    let (s, _) = wait_for_map(sess, 2)?;
    if let Some(p) = panel(&s) {
        dismiss_panel(sess, &p, CENTRE)?;
    }
    let mut steps = [
        (ALLIANCE_BUTTON, "同盟 (alliance)", "title-alliance"),
        (ALLIANCE_WAR, "戦争 (war)", "title-war"),
    ]
    .into_iter();
    let mut last = None;
    for (at, what, title) in &mut steps {
        let mut open = None;
        for _ in 0..3 {
            sess.tap(at.0, at.1, what)?;
            sess.sleep(1.5);
            let s = sess.observe()?;
            if template(title).find(&s.img).is_some() {
                open = Some(s);
                break;
            }
        }
        match open {
            Some(s) => last = Some(s),
            None => {
                back_to_map(sess)?;
                return Err(sess.fail(format!("{what} did not open after three taps")));
            }
        }
    }
    Ok(last.expect("two steps"))
}

/// Back arrows until the map shows (at most three dialogs deep).
fn back_to_map(sess: &mut Session) -> Result<()> {
    for _ in 0..3 {
        let s = sess.observe()?;
        if readout(&s).is_some() || !back_arrow(&s) {
            break;
        }
        sess.tap(BACK_ARROW.0, BACK_ARROW.1, "back arrow")?;
        sess.sleep(1.2);
    }
    Ok(())
}

fn rally(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let row: Option<usize> = match line.opt("row") {
        None => None,
        Some(_) => Some(line.num("row", 1)?),
    };
    let s = open_rallies(sess)?;
    let list = half(&s.img);
    let rows = rallies(&s);
    let listed: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| r.json(i + 1))
        .collect();
    let refuse = |sess: &mut Session, message: String| -> Result<Outcome> {
        back_to_map(sess)?;
        Err(Failure {
            message,
            shot: Some(list.clone()),
        })
    };
    if rows.is_empty() {
        return refuse(
            sess,
            "the alliance has no rally to join (同盟 → 戦争 → 集結 is empty); a rally must be started first".into(),
        );
    }
    let i = match row {
        Some(n) if n == 0 || n > rows.len() => {
            return refuse(
                sess,
                format!(
                    "row is 1 to {}; the list: {}",
                    rows.len(),
                    Value::from(listed.clone())
                ),
            );
        }
        Some(n) => n - 1,
        None => {
            let open: Vec<usize> = (0..rows.len())
                .filter(|&i| rows[i].join.is_some() && rows[i].target.is_some())
                .collect();
            match open[..] {
                [i] => i,
                [] if rows.iter().all(|r| r.joined) => {
                    back_to_map(sess)?;
                    return Ok(Outcome {
                        data: json!({ "joined": false, "already_joined": true, "rallies": listed,
                            "note": "This account already has a march in every rally listed; nothing was sent." }),
                        images: vec![list],
                    });
                }
                [] => {
                    return refuse(sess, format!(
                        "no rally here can be joined by this command — each is already joined, full, or not on a \
                         known monster (it joins only rallies on one): {}",
                        Value::from(listed.clone())
                    ));
                }
                _ => {
                    return refuse(
                        sess,
                        format!(
                            "{} rallies can be joined; say which with row=N (top to bottom): {}",
                            open.len(),
                            Value::from(listed.clone())
                        ),
                    );
                }
            }
        }
    };
    let r = &rows[i];
    if r.joined {
        back_to_map(sess)?;
        return Ok(Outcome {
            data: json!({ "joined": false, "already_joined": true, "rally": r.json(i + 1),
                "note": "This account already has a march in that rally; nothing was sent." }),
            images: vec![list],
        });
    }
    let Some(target) = r.target else {
        return refuse(sess, format!(
            "row {} is a rally on something this command does not recognise as a monster — it never joins \
             a rally on a player or a city; nothing was pressed",
            i + 1
        ));
    };
    let Some(plus) = r.join else {
        return refuse(
            sess,
            format!("row {} has no join button (full, or leaving)", i + 1),
        );
    };
    let line_y = r.y;
    sess.tap(plus.cx(), plus.cy(), "+ (join the rally)")?;
    let s = reach_compose(sess, "the rally's +")?;
    let (troops, _, composition) = send_default_march(sess, &s)?;
    // Confirm from the list: the row now carries the joined flag.
    let s = open_rallies(sess)?;
    let after = rallies(&s);
    let confirmed = after.iter().any(|a| a.joined && a.y.abs_diff(line_y) < 30);
    let after_img = half(&s.img);
    back_to_map(sess)?;
    if !confirmed {
        return Err(Failure {
            message: "進軍 was pressed but the rally's row does not show the joined flag; check cod.marches".into(),
            shot: Some(after_img),
        });
    }
    Ok(Outcome {
        data: json!({
            "joined": true,
            "row": i + 1,
            "target": target,
            "troops": troops,
            "note": "Joined with the game's default march (its heroes and troops). The first image is the \
                     rally list before, the second the march as composed, the third the list after. The \
                     march waits at the rally's starter until it sets off; it cannot be recalled from here.",
        }),
        images: vec![list, composition, after_img],
    })
}

fn goto(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let x: u32 = line.arg(0, "X")?;
    let y: u32 = line.arg(1, "Y")?;
    if x > 9999 || y > 9999 {
        return Err(Failure::from("coordinates have at most 4 digits"));
    }
    goto_xy(sess, x, y)?;
    Ok(Outcome::data(
        json!({ "x": x, "y": y, "screen_centre": norm(CENTRE.0, CENTRE.1) }),
    ))
}

/// Taps the object on tile `want` — the camera is assumed to be on or near
/// it — and returns its panel, left open. An object's sprite is drawn about
/// 70 px above its tile, so badges near the centre are tried first (their
/// footer must name `want`), then the bare centre.
fn find_panel(
    sess: &mut Session,
    s: &Shot,
    want: (u32, u32),
    need: Option<Kind>,
) -> Result<(Panel, Shot)> {
    let mut tries: Vec<(u32, u32)> = badges(s)
        .into_iter()
        .filter(|(x, y)| {
            let dx = *x as i64 - CENTRE.0 as i64;
            let dy = *y as i64 - CENTRE.1 as i64;
            dx.abs() < 160 && dy.abs() < 140
        })
        .map(|(x, y)| (x, y.saturating_sub(40)))
        .collect();
    tries.sort_by_key(|(x, y)| {
        let dx = *x as i64 - CENTRE.0 as i64;
        let dy = *y as i64 - (CENTRE.1 as i64 - 70);
        dx * dx + dy * dy
    });
    // Then the ground around the centre: where a sprite stands over its
    // tile, the tile itself, and either side — large buildings (an alliance
    // mine) carry a name banner instead of a badge and sit off-centre.
    for at in [
        (CENTRE.0, CENTRE.1 - 70),
        CENTRE,
        (CENTRE.0 + 55, CENTRE.1 - 10),
        (CENTRE.0 - 55, CENTRE.1 - 10),
    ] {
        if !tries
            .iter()
            .any(|t| t.0.abs_diff(at.0) < 30 && t.1.abs_diff(at.1) < 30)
        {
            tries.push(at);
        }
    }
    // The bare ground of a building's own tile reports the same X/Y as the
    // building, so an empty panel is only the answer when nothing else is.
    let mut seen = Vec::new();
    let mut ground = None;
    for at in tries {
        let Some((p, shot)) = tap_and_read(sess, at)? else {
            continue;
        };
        let here = (p.x, p.y) == want;
        if here && p.kind != Kind::Empty && need.is_none_or(|k| k == p.kind) {
            return Ok((p, shot));
        }
        if here && p.kind == Kind::Empty && ground.is_none() {
            ground = Some(at);
        }
        seen.push(format!("{} at X:{} Y:{}", p.kind.name(), p.x, p.y));
        dismiss_panel(sess, &p, (CENTRE.0, CENTRE.1 + 200))?;
    }
    if let (Some(at), None) = (ground, need) {
        if let Some((p, shot)) = tap_and_read(sess, at)? {
            if (p.x, p.y) == want {
                return Ok((p, shot));
            }
            dismiss_panel(sess, &p, (CENTRE.0, CENTRE.1 + 200))?;
        }
    }
    Err(sess.fail(format!(
        "nothing on screen reported {}X:{} Y:{} (tapped: {})",
        need.map(|k| format!("a {} at ", k.name()))
            .unwrap_or_default(),
        want.0,
        want.1,
        if seen.is_empty() {
            "no panel opened".to_string()
        } else {
            seen.join(", ")
        }
    )))
}

fn inspect(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let target = if line.pos.len() >= 2 {
        let x: u32 = line.arg(0, "X")?;
        let y: u32 = line.arg(1, "Y")?;
        goto_xy(sess, x, y)?;
        Some((x, y))
    } else {
        None
    };
    let (s, here) = wait_for_map(sess, 2)?;
    let s = match panel(&s) {
        Some(p) => {
            dismiss_panel(sess, &p, CENTRE)?;
            wait_for_map(sess, 2)?.0
        }
        None => s,
    };
    let (p, shot) = find_panel(sess, &s, target.unwrap_or(here), None)?;
    let info = png(&crop(&shot.img, p.info));
    dismiss_panel(sess, &p, (CENTRE.0, CENTRE.1 + 200))?;
    Ok(Outcome {
        data: panel_json(&p),
        images: vec![info],
    })
}

/// Whether a button found by colour says what it should: the label template
/// searched inside the button only. Labels are short dark words, and across a
/// whole screen any dark word scores close to one (0.81-0.88 measured); inside
/// the right button the real one scores 0.98-1.0.
fn says(s: &Shot, button: Rect, label: &str) -> bool {
    let area = Rect::new(
        button.x1.saturating_sub(8),
        button.y1.saturating_sub(8),
        button.x2 + 8,
        button.y2 + 8,
    );
    template(label).find_in(&s.img, Some(area)).is_some()
}

/// The yellow 進軍 (march) button on the march composition screen.
fn march_go(s: &Shot) -> Option<Rect> {
    let gold =
        |p: [u8; 3]| p[0] > 185 && (110..236).contains(&p[1]) && p[2] < 70 && p[0] - p[2] > 140;
    blobs(&s.img, Rect::new(940, 590, 1280, 730), 4, 0.6, gold)
        .into_iter()
        .map(|b| b.rect)
        .find(|r| {
            (170..=270).contains(&r.w())
                && (45..=100).contains(&r.h())
                && says(s, *r, "label-march")
        })
}

/// The march-select view after 採集: the map zoomed out, with a card
/// offering 部隊作成 (create a march) at the top right.
fn create_march_button(s: &Shot) -> Option<Rect> {
    buttons(&s.img, Rect::new(930, 90, 1200, 220))
        .into_iter()
        .find(|b| {
            b.colour == Colour::Blue && b.rect.w() >= 140 && says(s, b.rect, "label-create-march")
        })
        .map(|b| b.rect)
}

/// `cod.gather X Y`: send a new march to gather the resource node on that tile.
/// After a button that starts a march (採集, a rally's +): through the
/// march-select view (its 部隊作成 card) — or an alliance building's
/// gatherer list — to the composition screen, which is returned.
fn reach_compose(sess: &mut Session, after: &str) -> Result<Shot> {
    for _ in 0..4 {
        sess.sleep(1.0);
        let s = sess.observe()?;
        if march_go(&s).is_some() && back_arrow(&s) {
            return Ok(s);
        }
        // An alliance building first lists its gatherers, with a row to join.
        if back_arrow(&s) {
            if let Some(m) = template("label-join").find(&s.img) {
                sess.tap(
                    m.rect.cx(),
                    m.rect.cy(),
                    "タップして加入 (join the alliance building's gatherers)",
                )?;
                continue;
            }
        }
        if let Some(c) = create_march_button(&s) {
            sess.tap(c.cx(), c.cy(), "部隊作成 (create a march)")?;
            for _ in 0..3 {
                sess.sleep(1.5);
                let s = sess.observe()?;
                if march_go(&s).is_some() && back_arrow(&s) {
                    return Ok(s);
                }
            }
            break;
        }
    }
    Err(sess.fail(format!(
        "after {after}, neither the march-select view (部隊作成) nor the march composition screen appeared — \
         all slots may be in use (cod.marches), or a march is idle outside the city"
    )))
}

/// On the composition screen: send what the game composed (its default
/// heroes and troops), refusing an empty march, and wait for the map.
/// Returns the troops, the load, and a half-size image of the composition.
fn send_default_march(sess: &mut Session, s: &Shot) -> Result<(Option<u64>, Option<u64>, String)> {
    let reader = reader();
    let troops = reader
        .text(&s.img, MARCH_TROOPS, Ink::Dark)
        .split_once('/')
        .and_then(|(a, _)| parse_number(a));
    let load = parse_number(&reader.text(&s.img, MARCH_LOAD, Ink::Dark));
    if troops == Some(0) {
        sess.tap(BACK_ARROW.0, BACK_ARROW.1, "back arrow: no troops to send")?;
        return Err(sess.fail("the march composition has 0 troops; nothing was sent"));
    }
    let go = march_go(s).ok_or_else(|| sess.fail("the 進軍 button is gone"))?;
    let composition = half(&s.img);
    sess.tap(go.cx(), go.cy(), "進軍 (march)")?;
    sess.sleep(1.5);
    wait_for_map(sess, 3)?;
    Ok((troops, load, composition))
}

fn gather(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let x: u32 = line.arg(0, "X")?;
    let y: u32 = line.arg(1, "Y")?;
    goto_xy(sess, x, y)?;
    let (s, _) = wait_for_map(sess, 2)?;
    let (p, shot) = find_panel(sess, &s, (x, y), Some(Kind::Resource))?;
    let info = png(&crop(&shot.img, p.info));
    if p.kind != Kind::Resource {
        dismiss_panel(sess, &p, (CENTRE.0, CENTRE.1 + 200))?;
        return Err(Failure {
            message: format!("X:{x} Y:{y} is {}, not a resource node", p.kind.name()),
            shot: Some(info),
        });
    }
    let b = p.buttons[0].rect;
    if !says(&shot, b, "label-gather") {
        dismiss_panel(sess, &p, (CENTRE.0, CENTRE.1 + 200))?;
        return Err(Failure {
            message: format!("the button on X:{x} Y:{y}'s panel does not read 採集 (gather); nothing was pressed"),
            shot: Some(info),
        });
    }
    sess.tap(b.cx(), b.cy(), "採集 (gather)")?;
    let s = reach_compose(sess, "採集")?;
    let (troops, load, composition) = send_default_march(sess, &s)?;
    // Confirm from the march list.
    let mut confirmed = false;
    let mut rows = Vec::new();
    if let Some(s) = open_march_panel(sess)? {
        let r = march_rows(&s);
        confirmed = r.iter().any(|m| m.xy == Some((x, y)));
        rows = r.iter().map(MarchRow::json).collect();
        close_march_panel(sess)?;
    }
    if !confirmed {
        return Err(Failure {
            message: format!(
                "進軍 was pressed but no march to X:{x} Y:{y} is in the list: {}",
                serde_json::to_string(&rows).unwrap_or_default()
            ),
            shot: Some(composition),
        });
    }
    Ok(Outcome {
        data: json!({
            "sent_to": { "x": x, "y": y },
            "troops": troops,
            "load": load,
            "marches": rows,
            "note": "The first image is the node's panel (level, kind, reserve); the second the march as composed \
                     (the game's default: its heroes and troops). Load is how much the march can carry; \
                     compare the node's reserve.",
        }),
        images: vec![info, composition],
    })
}

/// Views of a survey, nearest first: the start, then rings around it.
fn survey_points(cx: u32, cy: u32, radius: u32) -> Vec<(u32, u32)> {
    const DX: i64 = 10;
    const DY: i64 = 6;
    let mut pts = Vec::new();
    let r = radius as i64;
    for j in -r..=r {
        for i in -r..=r {
            let x = cx as i64 + i * DX;
            let y = cy as i64 + j * DY;
            if x >= 0 && y >= 0 {
                pts.push((
                    (x as u32, y as u32),
                    i.abs().max(j.abs()) * 100 + i.abs() + j.abs(),
                ));
            }
        }
    }
    pts.sort_by_key(|(_, k)| *k);
    pts.into_iter().map(|(p, _)| p).collect()
}

fn explore(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let radius: u32 = line.num("radius", 0)?;
    let max: usize = line.num("max", 12)?;
    if radius > 2 {
        return Err(Failure::from(
            "radius is 0, 1 or 2 (25 views already take minutes)",
        ));
    }
    let (s, start) = wait_for_map(sess, 2)?;
    if let Some(p) = panel(&s) {
        dismiss_panel(sess, &p, CENTRE)?;
    }
    let mut found: Vec<(Panel, nautilus_core::RawImage)> = Vec::new();
    let mut skipped_views = Vec::new();
    let mut truncated = false;
    'views: for (vx, vy) in survey_points(start.0, start.1, radius) {
        if found.len() >= max {
            truncated = true;
            break;
        }
        if sess.over_budget() {
            truncated = true;
            break;
        }
        if (vx, vy) != start || radius > 0 {
            if let Err(f) = goto_xy(sess, vx, vy) {
                skipped_views.push(format!("X:{vx} Y:{vy}: {}", f.message));
                continue;
            }
        }
        let s = sess.observe()?;
        let mut targets = badges(&s);
        // Nearest the centre first: those are the ones a later goto lands on.
        targets.sort_by_key(|(x, y)| {
            let dx = *x as i64 - CENTRE.0 as i64;
            let dy = *y as i64 - CENTRE.1 as i64;
            dx * dx + dy * dy
        });
        sess.step(format!("view X:{vx} Y:{vy}: {} badge(s)", targets.len()));
        for (bx, by) in targets {
            if found.len() >= max || sess.over_budget() {
                truncated = true;
                break 'views;
            }
            // The sprite sits above its badge; tapping the badge misses.
            let at = (bx, by.saturating_sub(40));
            if !MAP_AREA.contains(at.0, at.1) {
                continue;
            }
            if let Some((p, shot)) = tap_and_read(sess, at)? {
                let info = crop(&shot.img, p.info);
                dismiss_panel(sess, &p, at)?;
                let new = !found.iter().any(|(q, _)| (q.x, q.y) == (p.x, p.y));
                if p.kind != Kind::Empty && new {
                    found.push((p, info));
                }
            }
        }
    }
    let dist = |p: &Panel| {
        let dx = p.x as f64 - start.0 as f64;
        let dy = p.y as f64 - start.1 as f64;
        (dx * dx + dy * dy).sqrt()
    };
    found.sort_by(|a, b| dist(&a.0).partial_cmp(&dist(&b.0)).unwrap());
    let list: Vec<Value> = found
        .iter()
        .enumerate()
        .map(|(i, (p, _))| {
            let mut v = panel_json(p);
            v["n"] = json!(i + 1);
            v["distance"] = json!((dist(p) * 10.0).round() / 10.0);
            v
        })
        .collect();
    let mut images = Vec::new();
    if !found.is_empty() {
        let crops: Vec<nautilus_core::RawImage> =
            found.iter().map(|(_, c)| c.clone_image()).collect();
        images.push(png(&stack(&crops)));
    }
    Ok(Outcome {
        data: json!({
            "from": { "x": start.0, "y": start.1 },
            "found": list,
            "truncated": truncated,
            "skipped_views": skipped_views,
            "note": "The image stacks each object's panel (title and rows) in list order: the \
                     level and name are there, e.g. 'Lv.7 金鉱'. The camera is left on the last \
                     view visited; cod.goto returns it.",
        }),
        images,
    })
}

trait CloneImage {
    fn clone_image(&self) -> nautilus_core::RawImage;
}
impl CloneImage for nautilus_core::RawImage {
    fn clone_image(&self) -> nautilus_core::RawImage {
        nautilus_core::RawImage {
            width: self.width,
            height: self.height,
            rgba: self.rgba.clone(),
        }
    }
}

fn march_panel_open(s: &Shot) -> bool {
    // By its title (a template). The slot counter beside it is faint grey,
    // and "4/5" reads as two glyphs, not three — too weak to say the panel
    // is there.
    template("title-march-panel").find(&s.img).is_some()
}

fn parse_slots(s: &Shot) -> Option<(u32, u32)> {
    let t = reader().text(&s.img, MARCH_SLOTS, Ink::Dark);
    let (a, b) = t.split_once('/')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// The march panel's toggle on the right edge (a template). Only drawn
/// while a march is out — with every march home, the hero column and the
/// toggle disappear — and it moves with the number of marches (y 312 with
/// five out, 335 with one). Returns where to tap.
fn march_toggle(s: &Shot) -> Option<(u32, u32)> {
    template("march-toggle")
        .find(&s.img)
        .map(|m| (m.rect.cx(), m.rect.cy()))
}

/// One row of the march panel.
struct MarchRow {
    row: u32,
    /// Where the march is headed or working; a returning march shows its
    /// destination, your city.
    xy: Option<(u32, u32)>,
    time_left: Option<String>,
    /// From the row's tint and button: gathering (green), marching (blue,
    /// recallable), returning (blue, not).
    state: &'static str,
    /// The gold recall button at the row's left end; absent once recalled.
    recallable: bool,
    y: u32,
}

impl MarchRow {
    fn json(&self) -> Value {
        let mut row =
            json!({ "row": self.row, "state": self.state, "recallable": self.recallable });
        if let Some((x, y)) = self.xy {
            row["x"] = json!(x);
            row["y"] = json!(y);
        }
        if let Some(t) = &self.time_left {
            row["time_left"] = json!(t);
        }
        row
    }
}

/// Opens the march panel from the map. `None` when no march is out (the
/// toggle is only drawn while one is).
fn open_march_panel(sess: &mut Session) -> Result<Option<Shot>> {
    let (mut s, _) = wait_for_map(sess, 2)?;
    if let Some(p) = panel(&s) {
        dismiss_panel(sess, &p, CENTRE)?;
        s = wait_for_map(sess, 2)?.0;
    }
    let Some(toggle) = march_toggle(&s) else {
        return Ok(None);
    };
    for _ in 0..2 {
        sess.tap(toggle.0, toggle.1, "march panel toggle")?;
        sess.sleep(0.9);
        let s = sess.observe()?;
        if march_panel_open(&s) {
            return Ok(Some(s));
        }
    }
    Err(sess.fail("the march panel (部隊管理) did not open"))
}

fn close_march_panel(sess: &mut Session) -> Result<bool> {
    sess.tap(
        MARCH_CLOSE.0,
        MARCH_CLOSE.1,
        "dimmed map, to close the march panel",
    )?;
    sess.sleep(0.8);
    Ok(readout(&sess.observe()?).is_some())
}

fn march_rows(s: &Shot) -> Vec<MarchRow> {
    let reader = reader();
    let mut rows = Vec::new();
    // Up to five rows show without scrolling, whatever the counter says.
    for i in 0..5 {
        let y = MARCH_ROW0_Y + i * MARCH_ROW_PITCH;
        let xy = parse_xy(&reader.text(&s.img, Rect::new(592, y + 32, 696, y + 50), Ink::Dark));
        // White on the green bar while gathering; dark on the row while marching.
        let time_left =
            parse_timer(&reader.text(&s.img, Rect::new(856, y + 19, 945, y + 36), Ink::Light))
                .or_else(|| {
                    parse_timer(&reader.text(
                        &s.img,
                        Rect::new(850, y + 19, 945, y + 38),
                        Ink::Dark,
                    ))
                });
        let tint = Rect::new(1000, y - 40, 1060, y - 20);
        let green = fraction(&s.img, tint, |p| {
            p[1] as i32 > p[0] as i32 + 30 && p[1] as i32 > p[2] as i32 + 40
        });
        let blue = fraction(&s.img, tint, |p| p[2] as i32 > p[0] as i32 + 40);
        let recallable = template("recall")
            .find_in(&s.img, Some(Rect::new(470, y - 40, 580, y + 40)))
            .is_some();
        // Green while working a node; blue while moving — out (still
        // recallable) or home (the recall button gone).
        let state = if green > 0.5 {
            "gathering"
        } else if blue > 0.5 && recallable {
            "marching"
        } else if blue > 0.5 {
            "returning"
        } else {
            "other (see the image)"
        };
        if xy.is_none() && time_left.is_none() && !recallable && state.starts_with("other") {
            continue;
        }
        rows.push(MarchRow {
            row: i + 1,
            xy,
            time_left,
            state,
            recallable,
            y,
        });
    }
    rows
}

const MARCH_NOTE: &str = "The image is the march panel: the word beside each timer is 採集中 \
    (gathering), 採集進軍中 (marching to gather), 帰還中 (returning), 駐屯中 (stationed). \
    More than 5 slots would need the list scrolled; only the first 5 are read.";

fn marches(sess: &mut Session, _: &Line) -> Result<Outcome> {
    let Some(s) = open_march_panel(sess)? else {
        return Ok(Outcome::data(json!({
            "used": 0,
            "marches": [],
            "note": "No march is out: the march list (and its toggle on the right edge) is only shown while one is.",
        })));
    };
    let rows: Vec<Value> = march_rows(&s).iter().map(MarchRow::json).collect();
    // The counter when it reads; otherwise the rows are the marches out, and
    // the total is unknown.
    let (used, total) = match parse_slots(&s) {
        Some((u, t)) => (u, Some(t)),
        None => (rows.len() as u32, None),
    };
    let image = half(&s.img);
    let closed = close_march_panel(sess)?;
    Ok(Outcome {
        data: json!({
            "used": used, "total": total, "free": total.map(|t| t.saturating_sub(used)),
            "marches": rows,
            "panel_closed": closed,
            "note": MARCH_NOTE,
        }),
        images: vec![image],
    })
}

/// `cod.return`: recall marches from the march panel.
fn recall(sess: &mut Session, line: &Line) -> Result<Outcome> {
    enum Which {
        Row(u32),
        At(u32, u32),
        All,
    }
    let which = match line.pos.as_slice() {
        [a] if a == "all" => Which::All,
        [_] => Which::Row(line.arg(0, "row")?),
        [_, _] => Which::At(line.arg(0, "X")?, line.arg(1, "Y")?),
        _ => {
            return Err("say which march: a row number (from cod.marches), its X Y, or all".into())
        }
    };
    let Some(mut s) = open_march_panel(sess)? else {
        return Err("no march is out — nothing to recall".into());
    };
    let before: Vec<Value> = march_rows(&s).iter().map(MarchRow::json).collect();
    let mut recalled = Vec::new();
    for _ in 0..5 {
        let rows = march_rows(&s);
        let target = match which {
            Which::All => rows.iter().find(|r| r.recallable),
            Which::Row(n) => rows.iter().find(|r| r.row == n),
            Which::At(x, y) => rows.iter().find(|r| r.xy == Some((x, y))),
        };
        let Some(t) = target else {
            if recalled.is_empty() && !matches!(which, Which::All) {
                close_march_panel(sess)?;
                return Err(sess.fail(format!(
                    "no such march in the list: {}",
                    serde_json::to_string(&before).unwrap_or_default()
                )));
            }
            break;
        };
        if !t.recallable {
            if matches!(which, Which::All) {
                break;
            }
            close_march_panel(sess)?;
            return Err(format!(
                "row {} has no recall button (it is {}) — already returning, or not recallable",
                t.row, t.state
            )
            .into());
        }
        let (row, xy, ry) = (t.row, t.xy, t.y);
        let recallable_before = rows.iter().filter(|r| r.recallable).count();
        sess.tap(MARCH_RECALL_X, ry, &format!("recall row {row}"))?;
        sess.sleep(0.8);
        s = sess.observe()?;
        if !march_panel_open(&s) {
            return Err(
                sess.fail("the march panel closed after the recall tap; nothing is confirmed")
            );
        }
        let after = march_rows(&s);
        if after.iter().filter(|r| r.recallable).count() >= recallable_before {
            close_march_panel(sess)?;
            return Err(sess.fail(format!(
                "row {row} was tapped but still shows its recall button"
            )));
        }
        let mut done = json!({ "row": row });
        if let Some((x, y)) = xy {
            done["from_x"] = json!(x);
            done["from_y"] = json!(y);
        }
        recalled.push(done);
        if !matches!(which, Which::All) {
            break;
        }
    }
    let rows: Vec<Value> = march_rows(&s).iter().map(MarchRow::json).collect();
    let image = half(&s.img);
    let closed = close_march_panel(sess)?;
    if recalled.is_empty() {
        return Err(Failure {
            message: format!(
                "nothing to recall: no march has a recall button (already returning?): {}",
                serde_json::to_string(&rows).unwrap_or_default()
            ),
            shot: Some(image),
        });
    }
    Ok(Outcome {
        data: json!({
            "recalled": recalled,
            "marches": rows,
            "panel_closed": closed,
            "note": "A recalled march heads home at once (no confirmation); its row turns blue (帰還中) and \
                     its X/Y becomes your city's. It frees its slot when it arrives.",
        }),
        images: vec![image],
    })
}

/// `hh:mm:ss` at the end of what was read (the status word before it is
/// Japanese and comes back as `?`s).
fn parse_timer(s: &str) -> Option<String> {
    let t: String = s
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let b = t.as_bytes();
    if b.len() == 8
        && b[2] == b':'
        && b[5] == b':'
        && [0, 1, 3, 4, 6, 7].iter().all(|&i| b[i].is_ascii_digit())
    {
        Some(t)
    } else {
        None
    }
}

/// A full-screen dialog with the back arrow at the top left (the item bag,
/// the quest dialog, the march composition screen), as a template.
fn back_arrow(s: &Shot) -> bool {
    template("back-arrow").find(&s.img).is_some()
}

fn inventory(sess: &mut Session, line: &Line) -> Result<Outcome> {
    let tab: Option<usize> = match line.opt("tab") {
        None => None,
        Some(_) => {
            let t: usize = line.num("tab", 1)?;
            if !(1..=6).contains(&t) {
                return Err(Failure::from("tab is 1 to 6, top to bottom"));
            }
            Some(t)
        }
    };
    let (s, _) = wait_for_map(sess, 2)?;
    if let Some(p) = panel(&s) {
        dismiss_panel(sess, &p, CENTRE)?;
    }
    let mut open = false;
    for _ in 0..3 {
        sess.tap(ITEMS_BUTTON.0, ITEMS_BUTTON.1, "アイテム")?;
        sess.sleep(1.5);
        let s = sess.observe()?;
        if back_arrow(&s) && readout(&s).is_none() {
            open = true;
            break;
        }
    }
    if !open {
        return Err(sess.fail("the item bag did not open after three taps on アイテム"));
    }
    if let Some(t) = tab {
        let (x, y) = ITEM_TABS[t - 1];
        sess.tap(x, y, &format!("tab {t}"))?;
        sess.sleep(0.8);
    }
    let s = sess.observe()?;
    Ok(Outcome {
        data: json!({
            "open": "item bag",
            "tab": tab,
            "tabs_at": ITEM_TABS.iter().map(|(x, y)| norm(*x, *y)).collect::<Vec<_>>(),
            "note": "Left open. Tapping an item shows it in the right-hand pane; 使用 there USES it. \
                     cod.close returns to the map.",
        }),
        images: vec![s.png],
    })
}

fn daily(sess: &mut Session, _: &Line) -> Result<Outcome> {
    let (s, _) = wait_for_map(sess, 2)?;
    if let Some(p) = panel(&s) {
        dismiss_panel(sess, &p, CENTRE)?;
    }
    let mut open = false;
    for _ in 0..2 {
        sess.tap(QUEST_BANNER.0, QUEST_BANNER.1, "quest banner")?;
        sess.sleep(1.5);
        if back_arrow(&sess.observe()?) {
            open = true;
            break;
        }
    }
    if !open {
        return Err(sess.fail("the quest dialog did not open from the banner under the avatar"));
    }
    sess.tap(
        QUEST_TAB_CHALLENGES.0,
        QUEST_TAB_CHALLENGES.1,
        "challenge tab",
    )?;
    sess.sleep(1.2);
    let s = sess.observe()?;
    // The デイリー挑戦 chip is drawn black when selected.
    if mean_lum(&s.img, Rect::new(400, 200, 560, 230)) > 90.0 {
        return Err(sess.fail("the daily challenge list (デイリー挑戦) is not showing"));
    }
    let reader = reader();
    let mut rows = Vec::new();
    for i in 0..4u32 {
        let y = DAILY_ROW0_Y + i * DAILY_ROW_PITCH;
        let text = reader.text(&s.img, Rect::new(1070, y - 14, 1190, y + 12), Ink::Dark);
        let progress = text
            .split_once('/')
            .and_then(|(a, b)| Some((parse_number(a)?, parse_number(b)?)));
        let button_y = y + 42;
        let btn = Rect::new(1050, button_y - 15, 1200, button_y + 15);
        let colour = if fraction(&s.img, btn, is_blue) > 0.5 {
            "blue (GO)"
        } else if fraction(&s.img, btn, |p| {
            p[1] > 160 && p[1] as i32 > p[0] as i32 + 40 && p[1] as i32 > p[2] as i32 + 40
        }) > 0.5
        {
            "green (claim)"
        } else {
            "none (done, or not a button)"
        };
        let mut row = json!({ "row": i + 1, "button": colour, "button_at": norm(1125, button_y) });
        match progress {
            Some((a, b)) => {
                row["progress"] = json!(format!("{a}/{b}"));
                row["done"] = json!(a >= b);
            }
            None => row["progress"] = json!(null),
        }
        rows.push(row);
    }
    Ok(Outcome {
        data: json!({
            "open": "daily challenges",
            "rows": rows,
            "note": "Rows top to bottom as on screen; the titles are in the image. Only the four \
                     visible rows are read: more are below (scroll with android_swipe inside the \
                     list). Claimable rows sort to the top. GO jumps to the screen that completes \
                     that challenge. cod.close returns to the map.",
        }),
        images: vec![s.png],
    })
}

/// A dark X on a promotion's top right. Its backdrop is the dimmed game, so
/// colour says little; the shape does: an X's dark pixels lie along its two
/// diagonals, which an icon's do not.
fn promo_close(s: &Shot) -> Option<(u32, u32)> {
    let area = Rect::new(1080, 50, 1260, 170);
    for b in blobs(&s.img, area, 2, 0.5, |p| lum(p) < 60.0) {
        let (w, h) = (b.rect.w(), b.rect.h());
        if !((22..=50).contains(&w) && (22..=50).contains(&h) && (0.2..0.6).contains(&b.fill())) {
            continue;
        }
        if diagonal_share(s, b.rect) > 0.8 {
            return Some((b.rect.cx(), b.rect.cy()));
        }
    }
    None
}

/// Of the dark pixels in `r`, the share lying near one of its diagonals.
fn diagonal_share(s: &Shot, r: Rect) -> f32 {
    let (w, h) = (r.w() as f32, r.h() as f32);
    let (mut near, mut all) = (0u32, 0u32);
    for y in r.y1..r.y2 {
        for x in r.x1..r.x2 {
            if lum(super::vision::rgb(&s.img, x, y)) >= 60.0 {
                continue;
            }
            all += 1;
            let u = (x - r.x1) as f32 / w;
            let v = (y - r.y1) as f32 / h;
            if (u - v).abs() < 0.2 || (u + v - 1.0).abs() < 0.2 {
                near += 1;
            }
        }
    }
    if all == 0 {
        0.0
    } else {
        near as f32 / all as f32
    }
}

fn close(sess: &mut Session, _: &Line) -> Result<Outcome> {
    let mut closed = Vec::new();
    for _ in 0..6 {
        let s = sess.observe()?;
        // A panel first: a darkling's portrait covers the readout.
        if let Some(p) = panel(&s) {
            dismiss_panel(sess, &p, CENTRE)?;
            closed.push("tile panel");
            continue;
        }
        if let Some((x, y)) = readout(&s) {
            return Ok(Outcome::data(
                json!({ "screen": "map", "x": x, "y": y, "closed": closed }),
            ));
        }
        if march_panel_open(&s) {
            sess.tap(
                MARCH_CLOSE.0,
                MARCH_CLOSE.1,
                "dimmed map, to close the march panel",
            )?;
            closed.push("march panel");
        } else if back_arrow(&s) {
            sess.tap(BACK_ARROW.0, BACK_ARROW.1, "back arrow")?;
            closed.push("dialog (back arrow)");
        } else if let Some((x, y)) = promo_close(&s) {
            sess.tap(x, y, "promotion's X")?;
            closed.push("promotion (X)");
        } else if let Some(m) = template("btn-to-map").find(&s.img) {
            // The city: its lower-left button goes out to the map.
            sess.tap(m.rect.cx(), m.rect.cy(), "the map button (lower left)")?;
            closed.push("city view");
            sess.sleep(1.5);
        } else {
            return Err(sess.fail(
                "the map is covered by something cod.close does not recognise; look at the \
                 screenshot and close it with android_tap (never BACK: it asks to quit)",
            ));
        }
        sess.sleep(1.2);
    }
    Err(sess.fail("still not back on the map after six attempts"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_survey_starts_where_it_is_and_rings_outward() {
        let p = survey_points(100, 100, 1);
        assert_eq!(p.len(), 9);
        assert_eq!(p[0], (100, 100));
        assert!(
            p[1..5].iter().all(|(x, y)| (*x == 100) ^ (*y == 100)),
            "{p:?}"
        );
        assert_eq!(survey_points(5, 3, 1).len(), 4, "nothing below zero");
    }

    #[test]
    fn timers_are_read_off_the_end() {
        assert_eq!(parse_timer("???01:49:25").as_deref(), Some("01:49:25"));
        assert_eq!(parse_timer("??01:4?:25"), None);
        assert_eq!(parse_timer("1:49:25"), None);
    }

    /// Against real screenshots, when they are available:
    /// `NAUTILUS_COD_SHOTS=/path/to/dir cargo test cod_screens -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn cod_screens() {
        let dir = std::env::var("NAUTILUS_COD_SHOTS").expect("NAUTILUS_COD_SHOTS");
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "png").unwrap_or(false))
            .collect();
        names.sort();
        for path in names {
            let Ok(img) = nautilus_core::image::decode_png(&std::fs::read(&path).unwrap()) else {
                continue;
            };
            if (img.width, img.height) != (1336, 752) {
                continue;
            }
            let s = Shot {
                img,
                png: String::new(),
            };
            if std::env::var("COD_UI").is_ok() {
                let t0 = std::time::Instant::now();
                let ui = ui_status(&s);
                println!(
                    "U {} {} ({} ms)",
                    path.file_name().unwrap().to_string_lossy(),
                    ui,
                    t0.elapsed().as_millis()
                );
                continue;
            }
            if std::env::var("COD_TEMPLATES").is_ok() {
                let t0 = std::time::Instant::now();
                let mut out = Vec::new();
                let names = std::env::var("COD_TEMPLATES").unwrap_or_default();
                let names: Vec<&str> = if names.len() > 1 {
                    names.split(',').collect()
                } else {
                    vec![
                        "recall",
                        "march-toggle",
                        "back-arrow",
                        "label-gather",
                        "label-create-march",
                        "label-march",
                    ]
                };
                for name in names {
                    let t = template(name);
                    let best = t.best(&s.img, None).map(|b| b.1).unwrap_or(-1.0);
                    let hit = t.find(&s.img).map(|m| {
                        format!("@{},{}/2nd {:.2}", m.rect.cx(), m.rect.cy(), m.runner_up)
                    });
                    out.push(format!("{name}={best:.2}{}", hit.unwrap_or_default()));
                }
                println!(
                    "T {} | {} ({} ms)",
                    path.file_name().unwrap().to_string_lossy(),
                    out.join(" "),
                    t0.elapsed().as_millis()
                );
                continue;
            }
            let p = panel(&s).map(|p| {
                format!(
                    "{} X:{} Y:{} {:?}",
                    p.kind.name(),
                    p.x,
                    p.y,
                    p.buttons
                        .iter()
                        .map(|b| (b.colour.name(), b.rect.cx(), b.rect.cy()))
                        .collect::<Vec<_>>()
                )
            });
            if std::env::var("COD_BUTTONS").is_ok() {
                let raw: Vec<_> = buttons(&s.img, Rect::new(0, 60, 1300, 752))
                    .iter()
                    .map(|b| (b.colour.name(), b.rect))
                    .collect();
                let all: Vec<_> = blobs(&s.img, Rect::new(0, 60, 1140, 752), 4, 0.6, is_blue)
                    .iter()
                    .filter(|b| b.rect.w() > 40)
                    .map(|b| (b.rect, b.fill()))
                    .collect();
                println!("  buttons {raw:?}\n  blue blobs {all:?}");
            }
            println!(
                "{}: readout {:?} panel {:?} badges {:?} march {:?} toggle {} back {} promo {:?} go {:?} create {:?} rows {:?}",
                path.file_name().unwrap().to_string_lossy(),
                readout(&s),
                p,
                badges(&s),
                if march_panel_open(&s) {
                    parse_slots(&s)
                } else {
                    None
                },
                march_toggle(&s).is_some(),
                back_arrow(&s),
                promo_close(&s),
                march_go(&s),
                create_march_button(&s),
                if march_panel_open(&s) {
                    march_rows(&s).iter().map(|r| r.json().to_string()).collect::<Vec<_>>()
                } else {
                    vec![]
                },
            );
        }
    }
}
