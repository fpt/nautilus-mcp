---
name: new-contentpack
description: Build a nautilus-mcp content pack for a game (or add templates to one) from real gameplay on the attached Android device. Test-play to reach each screen, take screenshots, cut templates and test crops, then check the pack with pack.check and use it live. Use when the user asks for a content pack for a new game, wants an existing pack (e.g. cod) to recognise more screens, buttons or dialogs, or needs templates fixed after a game update.
argument-hint: "<game or pack name> [what it should recognise]"
---

# Build a content pack from gameplay

A content pack is the part of nautilus-mcp that knows what an app **looks
like**. It holds pictures cut from real screenshots, where on the screen each
one appears, and crops that prove each one matches and doesn't misfire. The
matcher and the `pack.*` commands are game-neutral. See `contentpacks/README.md`
for the format.

```
contentpacks/<name>/
  pack.toml          name, title, app package, reference size, no_tap
  templates.tsv      name  file  area x1,y1,x2,y2  min-score  [scales]
  templates/*.png    alpha 0 = ignored
  screens.tsv        screen  templates-all-found  [templates-none-found]
  cases/cases.tsv    case.png  template  yes|no
  cases/*.png        crops of real screens
  glyphs/            optional: digit samples (labels.tsv), see cod
```

The tool for cutting and bookkeeping sits beside this file:
`T=.claude/skills/new-contentpack/packtool.py` (run it directly; `uv` fetches
Pillow). Run `$T -h` for its subcommands.

## Rules for the test play

Agree on these with the user before the first tap, and keep to them:

- **Only navigate.** Open and close screens, tabs and menus. Don't buy,
  spend, attack, recruit, relocate, accept trades or send anything to other
  players. If you're unsure whether a button costs something, don't press
  it. Ask.
- **Never press BACK or Esc in a game** unless the user says that game
  handles it safely. Many games treat BACK as "quit?". Close things with
  their own close or back buttons.
- **One step at a time.** Observe, tap, observe. Never chain blind taps.
  Before tapping, check the screen is the one you expect.
- **Privacy.** Committed crops must not show player names, avatars, chat,
  guild names or account IDs. Cut templates from UI chrome only, and paint
  such things out of cases with `case --blank`.
- For Call of Dragons, the standing rules in CLAUDE.md and memory still
  apply: no attacks, no 移転, no items or gems, and joining a rally only
  when the user asks.
- Commit, push or open a PR only when asked.

## Steps

### 1. Scope

Ask (or take from the arguments) which game, which screens and which
elements the pack should recognise. Typical first targets are the main
screen, each dialog's title, the close/back control, and the buttons a
later command will press.

Find the package: `adb shell dumpsys window | grep mCurrentFocus`.

For a new pack, put it in the repo so it gets compiled in and tested:

```bash
$T init contentpacks/<name> --title "Game title" --app <package>
```

The reference size is the device's landscape screenshot size. It is
1336x752 on the Retroid. Pass `--ref WxH` for another device. Every area
in the pack is measured in these pixels.

### 2. Play and shoot

Reach each target screen with `android_observe` / `android_tap` (or the
pack's own `pack.tap` once it has templates). Save every screen you'll cut
from or test against:

```bash
$T shot shots/<screen>-<n>.png        # resampled to the reference, as the hub does
```

Keep `shots/` outside the repo (the scratchpad). Take **several shots of
each screen**: different moments, backgrounds, counts and notification
badges. A template cut from one shot must be tested on others.

Also shoot the **look-alikes**: the same spot on other screens, and similar
buttons elsewhere. Negative cases come from these.

### 3. Choose what to cut

Good templates are fixed UI that only appears in one state:

- a dialog's title text
- an icon button (close, back, map/home)
- a button's label
- a tab's selected look

Avoid anything that changes: numbers, timers, names, portraits, avatars,
level badges, animated or glowing art, the 3D scene behind the UI, and
notification dots. If a control has two looks (selected and unselected,
enabled and dimmed), cut each as its own template.

Read the coordinates off a zoomed grid, never by guessing:

```bash
$T grid shots/x.png /tmp/z.png --rect 0,0,400,120 --scale 3   # then Read /tmp/z.png
$T runs shots/x.png 60,8,340,56 --ink light                   # tight bounds of text
```

### 4. Cut

```bash
# Text (titles, labels): the text plus a 2 px rim; the background is ignored.
$T cut shots/x.png 72,14,198,48 contentpacks/<name>/templates/title-shop.png --mask light
# Dark text on a light button:
$T cut ... --mask dark
# A round icon over a changing background:
$T cut ... --mask circle
# An icon whose edge touches the scene: drop a border.
$T cut ... --mask border:3
```

Check the output line. It must not say `TOO FLAT`, and the opaque count
must look right. Read the PNG to see what survived the mask. If the text
came out broken or swallowed the background, adjust `--level`. The
defaults are 180 for light text and 90 for dark.

Then register the template with an **area**: everywhere it can appear, with
some slack, and nowhere else. Small areas are faster and safer.

```bash
$T add contentpacks/<name> title-shop title-shop.png 60,8,340,56 0.94
```

Use these scores:

- **0.94** for masked text. Any short word scores about 0.85 against other
  text.
- **0.8** for icons.
- Add a scales column (`0.9,1,1.1`) only for something the game draws at
  varying size, such as a zoomable scene or a bouncing popup. UI text is
  fixed-size, and scales make it slower and looser.

### 5. Cases: prove it, both ways

For every template, add at least one **yes** case from a shot it wasn't cut
from, and at least one **no** case. The best no cases are the same region
on a different screen, or a similar button.

A case is a plain crop. The template is searched across the whole crop, so
the crop must contain the element with some margin.

```bash
$T case shots/shop-2.png 40,0,400,80 contentpacks/<name>/cases/title-shop-2.png
$T expect contentpacks/<name> title-shop-2.png title-shop yes
$T case shots/bag-1.png 40,0,400,80 contentpacks/<name>/cases/title-bag-1.png --blank 300,10,380,40
$T expect contentpacks/<name> title-bag-1.png title-shop no
```

A case crop can serve several templates: add one `expect` line per template.

### 6. Screens

In `screens.tsv`, name each screen by the templates that prove it. Put
overlays first (a dialog before the map behind it), and use the third
column to exclude:

```
shop	title-shop
map	btn-home	back-arrow
```

### 7. Check, then use it live

```bash
# offline, no rebuild needed: the directory is read as it is now
nautilus_run "pack.check /abs/path/contentpacks/<name>"
```

`failures` must be empty. Treat `untested` as a to-do list: each entry is a
template with no yes case or no no case.

If a case fails:

- **A "no" case that matched:** the template is too generic. Cut it
  tighter, mask more, or raise its score.
- **A "yes" case that missed:** the best score is shown. Re-cut from a
  cleaner shot, loosen the mask, or widen the area.

Don't lower a score below what the "no" cases need just to make a "yes"
case pass.

Then on the device, on each screen you covered:

```
nautilus_run "pack.screen /abs/path/contentpacks/<name>"
nautilus_run "pack.find /abs/path/contentpacks/<name> misses=1"
nautilus_run "pack.tap /abs/path/contentpacks/<name> <safe-button> expect=<what-it-opens>"
```

A screen that comes back wrong is a missing template or a missing case. Go
back to step 3 with a shot of that screen.

Finally, since the pack is in `contentpacks/`, the build compiles it in and
`cargo test` checks it like `cod`:

```bash
cd crates && cargo test -p nautilus-mcp-server pack
```

### 8. Report

Tell the user:

- which screens and templates the pack recognises;
- what is still `untested`;
- anything you saw but deliberately didn't cut, and why (dynamic, or
  private);
- any button you avoided because it might cost something. Suggest adding
  such templates to `no_tap` in `pack.toml` if they're ever cut.

## Extending an existing pack (cod)

The steps are the same, inside `contentpacks/cod/`. Run `pack.check` on that
directory. If a template is used by `cod.rs`, also run `cargo test`: the
`cod` tests load every template by name. To see every template's best score
over a folder of shots:

```bash
cd crates && COD_TEMPLATES=<name,...> NAUTILUS_COD_SHOTS=<dir> cargo test cod_screens -- --ignored --nocapture
```

$ARGUMENTS
