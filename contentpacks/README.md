# Content packs

A content pack is what nautilus-mcp knows about an app's **looks**. It holds
pictures cut from real screenshots, where on the screen each one appears,
and test crops proving each one is found where it should be and nowhere
else. The template matcher and the digit reader are game-neutral; each pack
supplies the game-specific part.

| pack | app | used by |
|---|---|---|
| [`cod`](cod/) | Call of Dragons, Japanese client | the `cod.*` commands |

Every directory here with a `pack.toml` is compiled into the hub. Packs can
also be read at run time:

- from `$NAUTILUS_PACKS` (a path list), else
  `~/.config/nautilus/contentpacks/`;
- or from a directory path given to any `pack.*` command.

A run-time pack is re-read on every command, so a pack being built is
usable straight away, without rebuilding the hub.

To build one from gameplay, use the `new-contentpack` skill
([`.claude/skills/new-contentpack/`](../.claude/skills/new-contentpack/SKILL.md)).
Its `packtool.py` takes screenshots, cuts and masks templates, crops cases
and keeps the tables.

## Layout

```
<name>/
  pack.toml
  templates.tsv
  templates/*.png
  screens.tsv          optional
  glyphs/              optional
  cases/cases.tsv
  cases/*.png
```

### `pack.toml`

```toml
name = "cod"                       # = the directory name; a-z 0-9 - _
title = "Call of Dragons (…)"
app = "com.farlightgames.samo.gp.jp"
reference = [1336, 752]            # the screen every area is measured on
no_tap = []                        # templates pack.tap must never press
```

Screenshots of another size are resampled to `reference`, nearest-neighbour,
before anything is matched. `packtool.py shot` does the same, so templates
are cut from the same pixels the matcher sees.

### `templates.tsv`

Tab-separated, one template per line, `#` for comments:

```
# name	file	area x1,y1,x2,y2	min score	[scales]
back-arrow	back-arrow.png	0,4,52,66	0.8
title-quest	title-quest.png	60,8,340,56	0.94
ring-info	ring-info.png	0,60,1250,700	0.8	0.85,0.92,1,1.08,1.16
```

The columns:

- **area:** where the template may appear, in reference pixels, x2/y2
  exclusive. It is only searched there.
- **min score:** normalised cross-correlation over RGB. A match must reach
  it, and also beat the best place elsewhere in the area by 0.1.
  - 0.94 for masked text: any short word scores about 0.85 against other
    text.
  - 0.8 for icons.
- **scales:** optional. Use it only for things drawn at varying size, such
  as a bouncing popup or a zoomable scene. Fixed-size UI must not have it.

Template PNGs are compared on their **opaque** pixels only (alpha ≥ 128).
Mask text to the glyphs plus a 2 px rim, round icons to their circle, and
icons touching the scene without their border.

### `screens.tsv`

```
# screen	all of these found	[none of these]
march_panel	title-march-panel
dialog	back-arrow
map	btn-to-city
```

Rows are tried in order and the first that holds wins, so put overlays
before what they cover. It is used by `pack.screen` and by `pack.tap`'s
report. The `cod.*` commands read their screens in code (`cod.ui_status`).

### `glyphs/`

`labels.tsv` (`file`, `light|dark`, the text) plus crops of short lines of
digits in the game's font, for the digit reader. Each crop holds exactly the
labelled glyphs, left to right; `_` marks a glyph that is there but not
learned. See `cod/glyphs/`.

### `cases/`

`cases.tsv` (`case.png`, `template`, `yes|no`) plus crops of real screens.
The template is searched across the whole crop.

Every template needs a **yes** from a shot it wasn't cut from, and a **no**
from a look-alike: the same region on another screen, or a similar button.
Case crops are compiled into the tests only.

## Checking

Run these in order:

1. **Offline, any directory:** `nautilus_run "pack.check /path/to/pack"`.
   - `failures` must be empty.
   - `untested` lists templates with no yes or no case.
2. **On the device:** `pack.screen`, `pack.find … misses=1`, and
   `pack.tap … expect=…`.
3. **Built-in packs:** `cargo test` runs the same check on every pack here,
   cases included.

## Privacy

Committed crops are public. Don't include player names, avatars, chat,
guild names or account IDs. Cut templates from UI chrome only, and paint
such things out of cases (`packtool.py case --blank`).
