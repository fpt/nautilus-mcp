# nautilus-mcp — Developer Guide

## Overview

A **headless MCP server**. It exposes macOS perception (screen capture, OCR,
object detection, speech, the on-device model) and Android device control (over
`adb`) to any MCP client, over stdio — and it is the **one server a client
registers**: other MCP servers sit behind it, as `<server>__<tool>`, restarted
when they are rebuilt (the go-mcpproxy functionality, merged in).

It runs **no inference of its own** beyond Apple's on-device model, and drives no
agent. The client decides what to do; nautilus-mcp only says what the machine can
do and does it.

- **Platform**: macOS 26+ for the Swift perception tools; Linux (or anywhere)
  for the hub and the portable tools — see **The hub**
- **Swift**: swift-tools-version 6.1, `.swiftLanguageMode(.v5)` on all targets
- **Rust**: workspace in `crates/`, two members — the `nautilus_core` cdylib, and
  `crates/server`, the `nautilus-mcp` hub binary

## Architecture

```
MCP client ──stdio──> nautilus-mcp (Rust hub, crates/server)
                        │  core, unprefixed ─────────┬─ Linux: in-process portable tools
                        │                            └─ macOS: nautilus-mcp-macos ↓ (stdio, supervised)
                        │  [servers.*] → <name>__<tool>   stdio, streamable HTTP, SSE (+ OAuth)
                        │  [wrapper.*] → <name>           one fixed shell command each
                        ├  nautilus_status / _refresh / _restart / _search_tools / _call_tool
                        └  nautilus_run "<command>"     built-in commands (run/), through the tools above

nautilus-mcp-macos ──stdio, line-delimited JSON-RPC 2.0──>  NautilusMcp (main.swift)
                                                          │
                                                     NautilusKit
                                          ┌───────────────┼───────────────┐
                                   macOS tools         say / model      AndroidTool
                                   ScreenCapture       TTS / FMK             │
                                   (AppKit, Vision)                     UniFFI
                                                                             │
                                                                    nautilus_core (Rust)
                                                                             │
                                                                         adb → device
```

**The hub owns the client.** On macOS the Swift server is still a complete MCP
server — `swift/.build/release/nautilus-mcp` works on its own — but `make
install` puts it beside the hub as `nautilus-mcp-macos`, and the hub runs it as
its *core*: tools unprefixed, so a model sees exactly the names it always did,
and restarted when it is rebuilt like any other upstream.

**Inside the Swift server, Swift owns the main loop.** `WindowManager` is
`@MainActor` (ScreenCaptureKit and AppKit need it), so the server loop runs
there and stdin is read off-thread. Rust contributes the Android controls
through UniFFI and nothing else.

> This is the reverse of voice-agent, where Rust owned the tool registry and
> proxied each macOS tool back to Swift over a polled channel bridge. Inverting
> it **deleted** that bridge — no channels, no polling, no per-tool result
> routing — because Swift now calls its own frameworks directly.

### Rust crate (`crates/lib`, `nautilus_core`)

| File | Purpose |
|------|---------|
| `lib.rs` | UniFFI exports: `AndroidController` (bind devices, list tools, call one by name, say which device a call targets), `ToolSpec`/`ToolOutput`, `NautilusError`. |
| `android/device.rs` | adb transport: rotation-aware geometry, normalized→pixel, timeouts. |
| `android/set.rs` | `DeviceSet`: the bound devices, and which one a call's `device` argument names. |
| `android/tools.rs` | The `android_*` primitives as `ToolHandler`s, plus `android_devices`. |
| `tool.rs` | `ToolHandler` / `ToolResult`. |
| `image.rs` | `ImageContent`, plus the PNG codec Swift borrows — see **ImageIO is unusable** below. |
| `config.rs` | TOML, parsed here and handed to Swift as JSON — Swift has no parser and this project has no Swift dependencies. |
| `nautilus.udl` | UniFFI interface definition. |

The FFI surface is **generic on purpose**: `tools()` + `call(name, args_json)`.
Adding an Android primitive needs no `.udl` change and no regenerated bindings.

### Swift targets (`swift/Sources/`)

| Target | Purpose |
|---|---|
| `NautilusMcp` | Executable. Argument parsing and the stdio loop — nothing else. |
| `NautilusKit` | MCP protocol (`MCPServer`), the tool protocol, the `FrameStore`, and every tool implementation. Where the work is, and what the tests cover. |
| `BrowserAX` | Reading a browser window through Accessibility. Read-only: it drives nothing, and there is no `BrowserCDP` beside it any more. |
| `ScreenCapture` | WindowManager / OCR / ObjectDetector, plus `ScreenPerception`. macOS only. |
| `TTS` | AVSpeechSynthesizer wrapper behind the `say` tool, plus the per-sentence language detection it needs — see **Configuration**. |
| `FoundationModelsKit` | Apple's on-device model, in-process, behind `ask_local_model`. |
| `AgentCore` | Protocols `FoundationModelsKit` and `ScreenPerception` are written against (`EnvironmentPerception`, `AgentBackend`). Kept for them; nothing else uses it. |
| `Util` | Just the logger now. |
| `NautilusBridge(FFI)` | Generated UniFFI bindings. The Rust cdylib dependency stops here. |

## Invariants worth knowing

### stdout is the transport

Anything printed to stdout corrupts the MCP stream. This is not hypothetical:
the TTS logger announced its chosen voice at startup and put a non-JSON line in
the middle of the protocol.

Two defences, because auditing every `print` in every dependency does not scale:

1. `Util.Logger` writes **every** level to stderr.
2. `claimTransport()` in `main.swift` takes a private `dup` of fd 1 for the
   protocol, then points fd 1 at stderr — so stray output is harmless by
   construction.

Diagnostics go to stderr. `--help` prints before the swap; `--list-tools` writes
through the transport handle, because that output really is stdout.

**stderr may be gone before we are.** mcp-go closes it on every shutdown and only
then waits for the process, and `eprintln!` panics when it cannot write: exit
code 101. So the hub logs through `log::log`, which ignores the failure, and
`tests/closed_stderr.rs` holds it to that. `eprintln!` is for the subcommands.

### A tool that is present is a tool that works

`MCPServer.init(optionalTools:)` takes `[MCPTool?]` and drops the absent ones. A
Mac without Apple Intelligence does not advertise `ask_local_model`; with no
device attached there are no `android_` tools. Advertising a tool that always
fails is worse than omitting it — a model reads the list as what the machine can
do and will keep choosing it.

**`macos_permissions` is the deliberate exception**, and is always present. The
rule above has a blind spot: a tool that removed itself is indistinguishable,
from the far side of the protocol, from one that never existed. The reason is
logged — to **stderr**, which no MCP client displays and no model can read — so
"why can I not capture the screen?" had no answer available to the thing asking.
This tool exists precisely so absence can be explained, and it works whether or
not anything is granted.

```
macos_permissions → {
  "permissions": {
    "accessibility":    {"granted": false, "affects": ["browser_observe"],
                         "effect": "tools_removed_from_list",
                         "what_happens": "…kAXErrorAPIDisabled (-25211)…",
                         "how_to_grant": "System Settings → … add Terminal, then restart it."},
    "screen_recording": {"granted": true,  "affects": ["macos_capture_window", …]}
  },
  "grant_belongs_to": {"application": "Terminal", "bundle_id": "com.apple.Terminal", …},
  "startup": ["browser tools available (1): browser_observe over ax (Safari, Edge)…", …]
}
```

**The two grants do not behave the same way, and the report says which applies.**
This is easy to get wrong, and was: a first version claimed uniformly that
tools needing a grant are absent from `tools/list`.

| | without the grant |
|---|---|
| Accessibility | `browser_observe` is **removed** — `makeBrowserTools` returns nothing |
| Screen Recording | the `macos_` tools are **still listed and fail when called** — they are built unconditionally |

The Accessibility row used to carry a wrinkle, and no longer does: there were
once two browser tool groups gated differently, the recorder going
unconditionally while the control tools survived on a CDP endpoint. Both groups
are gone. Accessibility now gates exactly one tool, and gates it by removal —
which is a simpler thing to report and a simpler thing to get right.

**It names the application the grant belongs to**, which is the single most
useful thing in the reply. The grant is not `nautilus-mcp`'s; it belongs to
whatever launched it. Telling someone to add `nautilus-mcp` to the Accessibility
list sends them looking for a row that will never appear. The launcher is found
by walking up the process tree to the first real application — an approximation
of what TCC calls the responsible process, close enough to name the right row,
and reported as a best guess rather than asserted.

**`startup` carries the reasons the server recorded as it assembled itself** —
which browser backends came up, why a device is missing, whether the on-device
model exists — rather than re-deriving guesses at call time.

`request` shows the system prompt and `open_settings` opens the pane; both are
visible to the user, so both are opt-in. macOS shows the Screen Recording prompt
**once per application, ever** — if it was declined before, nothing appears and
Settings is the only route, which is why the reply always names the pane too.
Accessibility takes effect live; Screen Recording needs a restart.

### Protocol version is negotiated, not asserted

`initialize` echoes back the revision the client asked for when it is one we
speak (2025-06-18, 2025-03-26, 2024-11-05), and offers ours otherwise. The
server implements `initialize`, `tools/list` and `tools/call`, which are
compatible across all three, so agreeing is honest rather than optimistic.

Answering with a fixed version regardless of the request is legal but
unfriendly, and a client may simply give up — codex asks for 2025-06-18.

### Tool failure vs. protocol error

MCP draws a line, and so do we:

| | |
|---|---|
| a tool ran and failed | `{content, isError: true}` — the model reads it and tries something else |
| the request was never valid | JSON-RPC error: unknown tool `-32602`, unknown method `-32601`, bad JSON `-32700` |

`ToolFailure` and `ProtocolFailure` are separate types so this cannot be got
wrong by accident.

### More than one device, and never a guess

`--android auto` binds **every** attached device that is ready; a serial, or
several separated by commas, binds those. It used to refuse two devices
outright, which turned the Android tools off the moment a second phone was
plugged in for something else.

With one device bound, nothing changes for the caller: `device` is accepted
and optional. With several, every device-bound tool takes a **required**
`device` argument — a serial, a model as adb reports it (`Xperia_SP`), or any
part of either that matches exactly one — and `android_devices` lists them.
Leaving `device` out is an error that lists the choices, **not** a default: a
tap always reports success, so one that went to the wrong phone would never
say so. `android_wait` takes no device; it is time passing for all of them.

Devices attached but not usable (`unauthorized`) are not bound, and the status,
`android_devices` and "no match" errors name them, so a missing phone has a
stated reason. That holds for a serial named explicitly too: one adb lists as
`unauthorized` is skipped and reported, not bound to fail on every call. A
serial adb does not list at all is still bound as given.

A model is a shortcut only when it names one device: two phones of the same
model make `Xperia_SP` ambiguous, and the error asks for the serial.

`AndroidController(serial:)` takes the same spec, and the schemas and the
routing are inside `tools()` and `call()`. The `.udl` gained `summary()` (the
startup note) and `target_serial(name, args_json)`, which Swift uses to record
which device a frame came from.

**Frames remember their device**, in both cores. The hub tags each capture
`android:<serial>`, and an action ages only that source's frames, so tapping
the handheld leaves the phone's screenshot readable. A wait, a refresh, or an
action with no single target ages everything. The Swift core records
`Frame.device` (crops inherit it) but keeps one epoch for everything —
stricter, never wrong. In both, `image_diff` refuses two frames from different
devices.

`android_tap_region` taps **the device its frame came from**, so it needs no
`device`; naming a different one is refused. Without that, a region read off
the handheld's screen was tapped on the phone, and reported success. The other
Swift-only tools (`android_read_text`, `android_look_for`) pass `device`
through, and copy `required: device` from the Rust schema so the two sides
cannot disagree.

### Requests are handled one at a time

MCP permits pipelining. Every tool here ultimately touches a single shared
resource — one screen, one device, one speaker — so serializing is the honest
behaviour, not a limitation to work around.

## The hub (`crates/server`)

`nautilus-mcp` is a Rust binary in front of everything. It began as the Linux
build — Swift on Linux has Foundation and none of the frameworks this server
perceives with — and then absorbed **go-mcpproxy**, so a client registers one
server and reaches the device, the Mac, the servers being developed, and the
project's own commands through it.

| module | |
|---|---|
| `main.rs` | `serve` (the default) and the event loop; picks the core |
| `cli.rs` | `add`, `wrap`, `rm`, `ls`, `tools`, `call`, `auth`, `logout` |
| `log.rs` | the one way to log while serving; never `eprintln!` — see **stdout is the transport** |
| `mcp.rs` | the protocol: negotiation, the error split, `tools/list_changed` |
| `frames.rs`, `tools.rs` | the in-process core: Android, frames, crop/diff |
| `proxy/hub.rs` | everything `tools/list` shows and `tools/call` reaches; the built-ins |
| `proxy/upstream.rs` | one supervised upstream: rebuild detection, restart, validation |
| `proxy/conn.rs`, `proxy/http.rs` | stdio, streamable HTTP and SSE transports |
| `proxy/auth.rs` | credentials and the OAuth flow |
| `proxy/config.rs` | `[servers.*]` / `[wrapper.*]`, loading and comment-preserving edits |
| `proxy/search.rs`, `proxy/wrapper.rs` | tool search; wrapper tools |
| `run/mod.rs` | `nautilus_run`: command lines, the session (tap, observe, steps, budget), help |
| `run/vision.rs` | pixel helpers, and the digit reader (its labelled samples are a pack's `glyphs/`) |
| `run/matcher.rs` | template matching: known pictures (icons, button labels) in a stated area |
| `run/pack.rs`, `build.rs` | content packs: loading, the built-in ones (`contentpacks/`, compiled in), and the check their tests run |
| `run/pack_cmd.rs` | `pack.*`: any pack's templates on the screen, with no app code |
| `run/cod.rs` | the Call of Dragons commands — the only file that knows the game |

### One config, and it is nautilus's

`[servers.*]` and `[wrapper.*]` live in **the same file as `[tts]`** —
`--config`, else `$NAUTILUS_CONFIG`, else `~/.config/nautilus/config.toml`.
go-mcpproxy's own file and `$MCPPROXY_CONFIG` are **not read**; that config is
obsolete. OAuth credentials sit next to the file, in `credentials/`.

The Swift server reads only `[tts]`, so the shared file is safe for it. Inside
`[servers.*]` and `[wrapper.*]` an unknown key is an **error** — `comand` must
not silently disable a server — while unknown top-level tables are left alone.

`add`, `wrap` and `rm` edit through `toml_edit`, so comments and `[tts]` survive
— go-mcpproxy rewrote the whole file and dropped them. Writes are atomic, mode
0600, because headers can hold credentials.

**The config is the allowlist.** Nothing is launched, contacted or run unless it
is listed there, and the file is in the user's home, outside any project, so a
project's MCP configuration cannot widen it.

### The core

| | core |
|---|---|
| Linux | in-process: `android_*`, `image_crop`, `image_diff` — no OCR, see below |
| macOS | `nautilus-mcp-macos`, found next to the hub (or `--core <path>`), supervised |

**The device is detected at startup, and again on `nautilus_refresh`.** Plugging
one in mid-session used to mean restarting the client's session. The refresh
rebuilds the in-process tools from what the machine offers now — a device
attached or removed — reports what was added and removed, and the client is sent `tools/list_changed`. The frame store is kept across the
rebuild with its epoch bumped, so ids never repeat and a frame from before is
refused as stale rather than read against a different device. On macOS the
refresh restarts the Swift core, which binds its device at startup.

It is a tool rather than a poll because `adb devices` once a second, forever,
to catch an event that happens a few times a session is the wrong trade — and
because a tool that vanishes when a cable wiggles would be worse than one the
caller asks for.

**There is no OCR on Linux, on purpose.** The in-process core once offered
`image_ocr` and `android_read_text` through the `tesseract` CLI. Measured on
Call of Dragons (Retroid Pocket 3+, eng+jpn data, a local vision model as the
client), it misread nearly everything: ヌヴォラ地区 came back as `Ra SH`,
自分の都市 as nothing, the K/X/Y coordinate line as `ae`. Of about ten calls only
the UTC clock was right. The client's own vision model read the same text
correctly every time from the screenshot or an `image_crop` zoom. A tool that
returns plausible wrong text is worse than no tool, so it is gone: on Linux, read
text by looking at a crop. The macOS core keeps Vision OCR, which is a different
engine and was not part of that measurement.

`--core off` forces the in-process tools. The hub forwards `--android`,
`--config` (when given), `--voice` and `--prototypes` to a Swift core. A Swift
core owns Android and the frame store, so the in-process tools are not started
beside it: two frame stores would hand out colliding `frame_id`s.

The core is named `nautilus-macos` in the status and for `nautilus_restart`.
The name starts with the reserved prefix, so no configured server can take it.

### Names

| | example |
|---|---|
| core | `android_tap`, `macos_capture_window` |
| proxied | `godev__search_godoc` |
| wrapper | `test` |
| built-in | `nautilus_status`, `nautilus_refresh`, `nautilus_restart`, `nautilus_search_tools`, `nautilus_call_tool`, `nautilus_run` |

Server and wrapper names: up to 32 of `[A-Za-z0-9_-]`, no `__`, not starting
with `nautilus`. A wrapper whose name a core tool already has is **not listed** —
the core tool is what that name has always meant — and the status says why.

### Restart on rebuild

Each command server's executable (unresolved, so a retargeted symlink counts)
and its `watch` files are fingerprinted by size and mtime. They are checked on
every call to that server and on every `--poll` tick. A change waits for the
files to be still for `--settle` (giving up after 30 s), then the new build is
started, initialized and listed *before* the old one is stopped.

| | |
|---|---|
| new build fails to start | old process stopped, **last tools stay listed**, calls return the start error plus the last 4 KB of stderr; the next call or rebuild retries |
| crash during a call | the error carries recent stderr; the next call restarts it |
| tools changed | `notifications/tools/list_changed` to the client |

### Validation against the running build

A call is validated against the input schema of **the build running now**. A
call shaped for an old build fails fast, and the message carries the current
schema. On an unknown tool or a validation failure the list is re-fetched
**once** before rejecting — a remote server that reloaded without saying so
keeps working.

The error split stays as it was: a tool that ran and failed is
`isError: true`; a name that could never be valid is `-32602`. For proxied
names that line falls at the server: `ghost__x` (no server `ghost`) is `-32602`,
while `godev__old` (server exists, tool gone) is a tool error listing what
`godev` offers now, because a rebuild may simply have renamed it.

### Remote servers

Streamable HTTP (one POST per message, session id echoed back, answers as JSON or
an SSE stream) and legacy SSE (a standing GET whose first event names the POST
URL). That GET is the one request not made through ureq: ureq never
hands out the socket under a response, so a quiet stream could only be ended
by the server, and every reconnect leaked a stream and its reader thread.
`proxy/stream.rs` owns the socket and shuts it down on close or drop. Header values expand `${NAME}` at connect time, so secrets stay in the
environment.

`nautilus-mcp auth <name>`: probe without credentials → protected resource
metadata (RFC 9728, from the 401's `WWW-Authenticate` or the well-known path) →
authorization server metadata (RFC 8414, then OpenID, then the spec's default
paths) → reuse, `--client-id`, or dynamic registration (RFC 7591) → browser,
PKCE S256 and the `resource` indicator (RFC 8707) → loopback callback on
`127.0.0.1` → token. Tokens are refreshed when about to expire, or once after a
401; credentials are reloaded on every reconnect, so `auth` run while serving
takes effect on the next call. An auth failure drops the connection and tells
the agent to ask the user to run `nautilus-mcp auth <name>`.

### Wrapper tools

`[wrapper.<name>]` runs one fixed command with `/bin/sh -c`, stdin empty, in the
hub's working directory (the project, when a client launches it) unless `dir`
says otherwise. The result has `exit_code`, `stdout`, `stderr` — each stream
tail-truncated to `max_output` — as structured content with an output schema;
non-zero is `isError`. On timeout the **process group** is killed, so a compiler
started by `make` does not outlive it.

This is the one place nautilus-mcp runs a shell command, and it is bounded the
same way the browser rule is: the agent picks *which* configured command, never
*what* it says.

### One event at a time

The main thread owns everything — the in-process tools are `Rc`, and requests
stay serialized as they always were. Background threads only read: stdin, a
ticker, each upstream's stdout and stderr. They wake the main loop through one
channel. A restart blocks requests while it runs; that is the serial rule, not
a regression. Startup starts servers in parallel.

Ticks that pile up behind a slow call are coalesced — and **anything else
drained while coalescing is kept**. The first version discarded it, which lost a
`tools/list` that arrived during a restart and hung the client.

### What was verified, and how

No device on the Linux dev box, so against fixtures:

- a fake `adb`: observe → crop → tap → stale refusal → observe → diff;
- a stdio fixture server, driven through `serve`: rebuild → `list_changed` →
  new tool; crash with stderr; broken build keeping its tools; config edited
  live, then broken and fixed; search, call_tool, restart; no orphan processes;
- an OAuth-protected HTTP fixture that checks PKCE and the resource indicator:
  401 hint, `auth`, refresh of an expired token, streamable HTTP with an SSE
  answer, legacy SSE, `logout`;
- the Swift core role, played by the stdio fixture via `--core`;
- legacy SSE reconnects: five `nautilus_restart`s left 6 open streams and 9
  threads before the GET moved onto its own socket (`proxy/stream.rs`), and 1
  and 4 after; TLS on that path checked against a public host;
- `nautilus_refresh` against the real Retroid Pocket 3+, behind an `adb` wrapper
  that hides it until "plugged in": tools added, `list_changed` sent once,
  `android_info` and `android_read_text` answered, tools removed on "unplug".

- multiple devices: the real Retroid Pocket 3+ behind an `adb` wrapper that also
  lists it under a second, fake serial (model `Xperia_SP`) plus an
  `unauthorized` one: schemas require `device`, an unnamed call is refused
  with the list, names resolve by serial, model and part, observe and actions
  report their device, a cross-device `image_diff` is refused, and an action on
  one device leaves the other's frame fresh while its own goes stale.

On macOS, with the real Swift server as the core and the same Retroid (single
and behind the two-device wrapper): `android_read_text`/`android_look_for`
require `device` only when several are bound; a cross-device `image_diff` is
refused; `android_tap_region` on a crop taps the frame's own device and refuses
another; an explicitly requested `unauthorized` serial is reported, not bound;
the startup note names what was and was not bound.

Not verified: a real two-phone session.

## Configuration

Optional, and TOML. Read from `--config <path>`, else `$NAUTILUS_CONFIG`, else
`~/.config/nautilus/config.toml` if it is there. `config.example.toml` in the
repo is a copyable starting point.

```toml
[tts]
rate = 0.5              # defaults, for any language
volume = 1.0

[tts.en]
voice = "com.apple.voice.enhanced.en-US.Ava"

[tts.ja]
voice = "com.apple.voice.enhanced.ja-JP.Kyoko"
rate = 0.45             # Kyoko reads a little fast at the shared default
```

Sections under `[tts]` are keyed by **bare language code**, which is what
detection returns. Everything is optional and inherits from `[tts]`; `--voice`
still works and beats the file, because a flag typed just now should win over a
file written last month.

**An explicit path that is missing or malformed refuses to start**, while a
missing default path is simply the normal case. Naming a path and silently being
given defaults because of a typo is the failure that wastes an afternoon. The
parser's own message comes through, line and column included:

```
nautilus-mcp: …/bad.toml: TOML parse error at line 1, column 5
  |
1 | [tts
  |     ^
invalid table header
```

An empty `NAUTILUS_CONFIG` means unset, not "a file named nothing" — that is how
a shell says "ignore it". Unknown keys are ignored rather than rejected, so a
config written for a later version still starts this one. What was loaded is
logged at startup, because a config that is quietly not in effect is the thing
worth preventing.

**TOML is parsed by the Rust core and handed over as JSON.** Swift has no TOML
parser and this project carries no Swift package dependencies; a hand-rolled
subset parser would quietly reject valid TOML the day somebody writes an array.
Same reasoning as the PNG codec, for a milder reason — there Swift's own library
is broken, here it simply does not have one.

### `say` picks a voice per sentence, because the wrong one is silent

`AVSpeechSynthesizer` does not fall back when the voice and the text disagree.
It returns normally, reports the utterance as finished, and plays **nothing**.
Measured by synthesizing to a buffer rather than to the speakers:

| | frames | peak amplitude |
|---|---|---|
| Japanese text, en-US voice | 256 | **0.0000** |
| Japanese text, ja-JP voice | 54,465 | 0.7649 |
| English text, en-US voice | 35,244 | 0.6831 |

A tool answering `Spoke 44 character(s).` while the room stays quiet is the same
class of failure as a stale frame: plausible output, no sign anything is wrong.
So the voice is chosen from the text, per sentence:

```
"Mixed sentence test. 設定ファイルは TOML です。Back to English now."
  → en-US:"Mixed sentence test." | ja-JP:"設定ファイルは TOML です。" | en-US:"Back to English now."
```

Sentences are the unit because that is where a voice change is inaudible; a
passage broken mid-clause would sound like a fault. Consecutive sentences in one
language are rejoined, so ordinary prose is still spoken as prose, and the caller
is not told the speech finished until the **last** utterance has — completing on
the first is how a bilingual sentence comes back half-said.

Detection is **script first, statistics second**. Kana settle Japanese outright,
where `NLLanguageRecognizer` asked about a short kanji-only phrase will happily
answer Chinese — the scripts genuinely overlap, and guessing wrong costs the
whole utterance. Han is deliberately left to the recogniser for that reason. A
sentence too short to identify inherits the previous one's language rather than
dropping to a default mid-paragraph.

**Nothing has to be configured.** With no file at all, the best *installed* voice
for the detected language is used — asking for the highest-quality `ja` voice
finds Kyoko (Enhanced) with nobody naming it, and with no hardcoded table of
language to locale. The config exists to pin a particular voice or slow one down.
A configured voice that is not installed is warned about at startup, rather than
failing silently at the first utterance.

## Perception: frames, regions, coordinates

`android_observe` and `macos_capture_window` both mint a **`frame_id`** and keep
the pixels in a [`FrameStore`] — a ring buffer of the last 8. The image tools
then address a frame by id (omit it for the most recent), so a loop like

```
observe → regions → crop → ocr → tap → observe → diff
```

pushes the picture across the protocol only when a caller actually needs to look
at it. A game screenshot is over a megabyte of base64; sending it four times for
one decision is the thing the cache exists to stop.

| tool | |
|---|---|
| `image_ocr` | text + boxes; narrow with `region`/`region_id` for speed and accuracy |
| `image_crop` | cut a region out as a **new frame**, and show it |
| `image_regions` | candidate areas: `text_like`, `rectangle`, `salient` |
| `image_diff` | what changed between two frames |
| `android_tap_region` | tap a region's centre — sugar over `android_tap` |
| `visual_learn` | remember how an element looks, as an edge sketch + feature print |
| `visual_find` | find a learned element again, without OCR |
| `visual_list` | what has been learned so far |
| `android_read_text` | capture **and** OCR in one call — cannot be stale |
| `android_look_for` | capture **and** locate a learned element — cannot be stale |

They are source-agnostic: the same four work on an Android screenshot and a
macOS window.

### Every box is in root-frame coordinates

This is the invariant the whole design rests on. A crop is itself a `Frame` that
remembers, in `originRect`, where it sits in the root frame — so a hit found
inside a crop of a crop still reports **where it is on the screen**, never where
it is in the crop.

Get this wrong and nothing downstream can interpret a box: OCR a crop of the
bottom-right corner, return `[0.3, 0.2, 0.7, 0.8]`, and no caller can say whether
that is crop space or screen space. Because Android input is normalized against
the same frame, `ocr → bbox → tap` composes with **no conversion step at all**.

Verified against the live game: a 147x48 crop at root `x 0.890-1.0,
y 0.052-0.116`, OCRed, returned boxes at `x 0.910-0.988, y 0.076-0.094` — root
coordinates. Crop-local ones would have read about `0.17, 0.38`.

### Visual recognition — OCR discovers, appearance recognises

`image_ocr` is for working out what something *is*, once. After that,
`visual_learn` remembers how it looks and `visual_find` finds it again, with no
dependence on font, language, or the scene behind it.

That matters here: OCR of this game's stylized Japanese read ペット as ミツ at
0.3 confidence, while the learned icon matches to within a few pixels.

```
first sighting :  observe -> image_ocr -> "this is 進軍" -> visual_learn
afterwards     :  observe -> visual_find -> tap -> verify
uncertain      :  fall back to image_ocr, then visual_learn the new look
```

**What is stored.** Under `resources/<set>/<name>/`: the crop it was taught
from, a **64x64 monochrome edge sketch**, and `prototype.json`. Edges rather
than pixels, because a game button sits on a 3D scene that differs every frame,
its fill animates, badges overlap it, and it rescales with resolution — the
outline survives all of that. The PNGs are written so a human can look at what
the matcher believes; matching itself reads only the JSON.

**How a match is found**, in two stages:

| | |
|---|---|
| propose, cheaply | slide a window of the prototype's aspect over one luminance buffer, scoring by normalized cross-correlation — array arithmetic after a single CoreGraphics draw. 24 survive, because the sweep lands on a grid and a real match once sat seventh, below a shortlist of six |
| align, locally | nudge each survivor by a few pixels and scales. The refined box is offered **alongside** the coarse one rather than replacing it: refinement maximizes *shape* while the verdict is mostly *feature print*, and deciding on a proxy cost a known-good match 0.470 → 0.388 |
| confirm, expensively | compare the finalists with `VNGenerateImageFeaturePrintRequest`, which is what distinguishes this button from its neighbour |

Hard negatives are subtracted at the end, because a game's icons resemble each
other and "similar enough" is not "the right one".

**`VNClassifyImageRequest` is the wrong API** for this and was tried: asked
about a UI button it answers `blue_sky 0.30` — it classifies natural images
into a fixed taxonomy and knows nothing of an application's widgets. The
feature print is the right one: the same button rescaled scores 0.19, two
different buttons about 1.0.

**A prototype records the size it was learned at**, relative to the frame, and a
search sweeps around that. Guessing the size from the search region's own width
fails as soon as that region is an odd shape — a wide, short strip made every
candidate window larger than the icon being looked for, and nothing matched.

**Read the margin, not the score.** Scores are relative. Measured on the game's
six-icon menu row, the taught icon scored 0.383 and every other icon
0.082-0.159, so a good match is ~0.3-0.5 and the default floor is 0.25. A high
floor throws away real hits: 0.35 rejected a match that had localised to within
three thousandths of the right spot.

**A control can change appearance with its own state.** The lower-right menu
emblem scored 0.436 with its menu open and 0.11 with it closed — the same
button, a different picture. Learn both looks into one prototype.

### Observations have a lifetime

A frame captured before an action describes a world that no longer exists.
Reading it afterwards returns numbers that look entirely plausible and are
simply wrong, which is exactly how it misleads — it was got wrong three times in
one session by the author of the tools.

The fix is not to remember harder. `FrameStore` keeps an **interaction epoch**:
every device action bumps it, every frame records the value it was captured at,
and reading an older frame is refused with a machine-readable explanation.

```json
{"error": "stale_frame", "frame_id": "f12",
 "captured_epoch": 31, "current_epoch": 32, "actions_since": 1,
 "recovery": "…capture again with android_observe, or use a tool that captures for you…"}
```

Three details decide whether this actually helps:

- **Anything that is not `android_observe` or `android_info` advances the
  epoch.** Defaulting to "changes the world" means a primitive added to the Rust
  side later is stale-safe without anyone remembering to list it.
- **`android_wait` advances it too.** Animations play and creatures walk while
  nothing is being pressed.
- **`image_diff` is exempt**, because comparing before against after is its
  whole purpose. It asks for `allowStale`; nothing else does.

### An omitted `frame_id` means the screen, not the last thing you made

`latestCapture` skips crops. Resolving to the most recent *frame* would redirect
`observe → crop → crop → ocr` onto the second crop, which reads as a tool
inexplicably failing to see something plainly on screen. `latest` still exists
and is almost never what a caller wants.

### Acting is a primitive; perceiving is an atomic query

`android_read_text` and `android_look_for` capture first and then answer. They
are not per-app composites — nothing in them knows what a march or a resource
node is — they are the same perception the primitives offer with the capture
folded in, so that "what does the screen say?" stops being bookkeeping.

The primitives remain for when a caller wants several readings of one frame, or
wants to diff two.

### `image_regions` says where, never what

It reports `text_like` / `rectangle` / `salient` and stops there. Vision
proposes; OCR and the caller's own eyes decide. A server that answered
"barracks" would be guessing about an application it knows nothing about, and
would stop the caller looking for itself. The division is:

```
Vision Framework = proposal generator
OCR              = symbolic reader
the caller       = semantic classifier
```

Composite, app-aware tools (`find_and_click_text`, `train_archer`) belong
**above** this server, not in it. That boundary is what lets the same server
drive a different application unchanged.

The one exception is deliberate and fenced off: `nautilus_run` commands (see
**Commands**), which are app-aware by design, live in `run/`, act only through
the same tools a client could call, and add nothing to the tool list.

### ImageIO is unusable — PNG coding goes through Rust

`ImageCoding` (Swift) delegates PNG encode and decode to the Rust core's `png`
crate. Swift has ImageIO and **cannot use it here**: its codecs fault with

```
SIGBUS  EXC_ARM_DA_ALIGN at 0x0bad4007   <- the top frame IS that address
  ImageIO  PNGWritePlugin::writePrologue / PNGReadPlugin::InitializePluginData
```

in any ordinary compiled binary — encode *and* decode, PNG *and* TIFF — while
working inside Apple-signed hosts. Established by elimination: it survives a
reboot, is not the data (a 64x64 image we generate ourselves faults on encode),
is not the Rust dylib (a bare `swiftc` binary faults identically), and is not
fixed by re-signing with a hardened runtime or `disable-library-validation`.

Two consequences worth remembering:

- **No test can catch a regression here**, because `xctest` is Apple-signed and
  ImageIO works inside it. The failure mode is a process crash, not an
  exception, so it takes the MCP session with it. Verify image paths by running
  the built binary, never by trusting a green suite.
- Everything else is fine: `CGImage` built from raw bytes is pure CoreGraphics,
  and Vision reads it happily. Only the file codec is broken, so only the file
  codec moved.

If ImageIO is ever healthy on a target machine, `ImageCoding` is the single
place to revisit — nothing else touches image files.

## Browser reading — semantics, not pixels, and read-only

| tool | |
|---|---|
| `browser_observe` | the page as roles, names and ids |

That is the whole browser surface. The Android side must learn what a button
*looks like*, because a game draws its own widgets and publishes nothing about
them. A web page is the opposite: it already declares its roles and names, and
macOS surfaces them through Accessibility. So this speaks in
`button named "Sign in"`, and what it reads survives a site restyling its markup
as long as the accessible semantics hold. No per-site icon learning at all.

### The browser is read and never driven

There were four control tools here — `browser_activate`, `browser_set_value`,
`browser_scroll`, `browser_back` — plus a demonstration recorder
(`browser_record_*`, `browser_events_*`) and a Chrome backend over the DevTools
protocol. All of it is gone, deliberately, and not as a gap waiting to be
filled.

The reason is the same thing that made this browser worth reading in the first
place. Unlike a container-launched Chromium, the window this server can reach is
the **user's own**: their cookies, their sessions, their screen, and their
attention on it. That is exactly what makes a read valuable — nothing else can
answer what is behind their login — and exactly what makes a write the wrong
trade. An agent driving it is moving the pointer in the window a person is
looking at, on whatever an id happened to resolve to this time round. A misread
page costs a retry. A mis-click opens a link that cannot be un-opened.

So the rule is now blunt enough that nothing has to weigh it per call: **this
server does not click, type, scroll or navigate in a browser.** Anything that
must act on one belongs above this server, in a client where a person can see it
coming and stop it. The `say` tool is still here to ask them to do it.

What went with that decision, so it is not rediscovered as a bug:

| | |
|---|---|
| `BrowserBackend` | the protocol existed to hide *which* backend answered. With one reader left there is nothing to hide; `BrowserObserveTool` holds a `BrowserAXSession` directly |
| `page_epoch` / `stale_element` | an epoch existed so an id minted before a click could be refused afterwards. Nothing takes an id back now, so there is nothing to refuse — `id` is a label for saying which element you mean within one listing, and the payload no longer carries an epoch |
| the `logging` capability | declared only so the recorder could push events as they happened. With no producer left, `initialize` advertises `tools` alone and `logging/setLevel` answers `-32601`. Declaring a capability that can never emit is the same lie as advertising a tool that always fails |
| the `CGEventTap` | the recorder's half that saw clicks and scrolls. This process no longer installs a system-wide input tap at all |

`BrowserAXSession.source` still reports `"ax"` on every element. It is kept
because a reply that says where it got its facts stays readable if a second
reader is ever added beside this one.

### Chrome publishes nothing, and that is now simply a limit

Setting `AXManualAccessibility` — the documented way to ask Chromium to build
its web tree for an assistive client — returns `kAXErrorAttributeUnsupported`
(-25205) on Chrome 153. The attribute is not merely ignored; it is no longer
settable. The symptom is not an error but a plausible-looking answer:

```
browser_observe → 43 elements, every one of them toolbar or tab strip,
                  no AXWebArea, and url: null
```

That is the whole page missing while the tool looks like it worked — the same
class of failure as a stale frame. It used to be covered by CDP, which asks the
renderer directly and cannot be shut out that way; CDP went with the control
tools, because reading was never the reason it was there. **So Chrome pages are
unreadable, Safari and Edge answer properly, and both the startup summary and
the empty-result note say so out loud** rather than letting a toolbar-only reply
pass for a page.

The cost of the old arrangement is worth remembering if it is ever revisited:
Chrome since 136 refuses to open a debugging port for the default profile, so
the debugged Chrome was **not** the one holding your everyday logins unless
`--user-data-dir` pointed at a profile that did — which undercut the one
advantage this server has over a container.

### Accessibility, and what the grant does and does not buy

`browser_observe` needs Accessibility, granted to the application that
*launches* the server — the terminal or MCP client, not the browser, and not
`nautilus-mcp` itself — in System Settings → Privacy & Security → Accessibility.
The symptom when it is missing is `kAXErrorAPIDisabled` (-25211) on every read,
and the tool is left out of `tools/list` rather than advertised.

Worth saying plainly in the permissions report, and it is: the grant now buys
**reading only**. There is no tool here that a grant would let touch someone's
window. Accessibility takes effect live, so granting it and restarting the
server is enough — no logout.

### The web tree is built lazily

The first read after attaching returned 26 nodes — Safari's own toolbar and
nothing else — where a moment later the same window held 397 including 143
links. A thin result with no `AXWebArea` is therefore retried once rather than
reported as an empty page. (`AXManualAccessibility` is unsupported on Safari and
not required there.)

### The element list is the whole page

Scrolling does not change what `browser_observe` returns — measured, 78 elements
at the top of a page and the same 78 at the bottom. Accessibility publishes the
whole document, so **a long page needs no scrolling to read**, which is the
reason losing `browser_scroll` costs a reader nothing.

It does cost one thing, and it is worth being honest about it: scrolling used to
provoke lazily-loaded content, and measured, scrolling a GitHub page two
viewports took the count from 112 to 122. A page that loads on scroll now needs
the user to scroll it. Ask them, then observe again.

Element frames are in screen coordinates, so `include_frames` is what tells you
what is actually in view — the list itself covers the whole page either way.
Measured on pull request #12 in a 1150x844 Safari window: **435 elements
spanning y 33-4047, 4.8 viewports, of which 246 — 56% — sit below the fold**,
the GitHub footer among them, all read without the page moving.

**Getting the whole page is what makes `limit` and `filter` interact badly**,
and the note now says so. The default limit is 250, that same page holds 435,
and `filter` is applied *after* the walk — so filtering for `Privacy`, which is
genuinely on the page at y 3736, came back `count: 0` because the walk stopped
at 250 long before reaching it. "No match" is not the same claim as "not on the
page", so a filtered miss over a `truncated` walk says which one it means and
tells the caller to raise `limit`. Raising it to 600 finds both matches.

Coming back empty has two causes that are not the same failure, and
`BrowserObserveTool.note` keeps them apart: a walk that found nothing means the
page published nothing — still loading, canvas-drawn, or Chrome — while a filter
that excluded everything means the page read perfectly well. The first version
gave both the same "the page may still be loading" answer, which sent someone
debugging a browser that had just handed back 435 elements.

### When to fall back to pixels

A canvas, a chart, a map or a WebGL view publishes no semantics — and so does
every Chrome tab. For those, `macos_capture_window` plus `image_ocr` is the
answer. The split mirrors the game side: a fast semantic path, a slow visual
one. Both are reads; neither touches anything.

## Android controls

Nine general primitives, with **no per-app code anywhere**: the intent is that
composite skills ("open the build menu", "find the selected unit") are
*discovered* on top of them rather than hand-written per application.

```bash
nautilus-mcp --android auto        # the only attached device
nautilus-mcp --android <serial>    # a specific one; ADB overrides the binary
nautilus-mcp --android off         # leave them out
```

Drive them without the server:

```bash
cd crates && cargo run --example android_probe -- tools     # what the model reads
cargo run --example android_probe -- observe /tmp/s.png
cargo run --example android_probe -- tap 0.908 0.537
```

### Coordinates are normalized, and rotation is read

Every model-facing coordinate is `0.0..=1.0`, never pixels: a discovered skill
recorded as `tap(0.91, 0.54)` survives a different device and a rotation;
`tap(1213, 404)` does not. A pixel value passed where a fraction belongs is
**rejected**, not clamped — clamping to the edge reads as "the tap missed"
forever.

`wm size` reports the *panel*, not the display. On a landscape handheld
(Retroid Pocket 3+, rotation 1) it answers `752x1336` while the framebuffer —
and every coordinate `input tap` accepts — is `1336x752`. Trusting it transposes
every tap. Geometry therefore comes from `dumpsys window displays`' `cur=`
field, which is already rotation-applied; `wm size` is only a fallback, with the
swap applied by hand. `android_observe` compares the PNG's IHDR against the
geometry it believed and warns if they ever disagree.

Verified on-device: screenshot 1336x752, and `(0.908, 0.537)` → pixel
`(1213, 404)` opened the icon that sat at that spot in the screenshot.

### `am start`, not `monkey`

`monkey -p <pkg> 1` is the usual one-liner and is **not** used. Against a large
game it hung for over 20s, survived the adb client being killed (killing adb
does not kill the on-device process — it was left orphaned in `futex_wait`), and
never started the app. `launch_app` resolves the launcher activity with
`cmd package resolve-activity --brief` and starts it explicitly: 143ms.

Every `adb` invocation runs under a 20s timeout for that reason — a wedged adb
must fail the tool call, not hang the server.

### Known limits

- **No hover.** `adb shell input` has no pointer, so a
  hypothesis → hover → tooltip → OCR loop is not expressible; `android_long_press`
  is the nearest substitute. scrcpy's control socket is what unlocks a real
  pointer and is the natural second transport behind `Device`.
- **Latency.** Measured on a Retroid Pocket 3+: `input` ~650ms (Android's `input`
  binary starts a JVM per call), screenshot ~400ms, geometry ~80ms. The scrcpy
  control socket sends a binary message instead and would make input ~free.
- **ASCII only** for `android_text`; Japanese needs an IME such as ADBKeyboard.
  Non-ASCII is rejected with that explanation rather than silently typing
  nothing.
- **No hover-driven inspection**, per the first bullet; crop, OCR, region
  proposal and diff are all present now, on both sources.

## Commands (`nautilus_run`)

`nautilus_run` takes a command line — `cod.goto 1140 810`, `cod.marches`,
`help` — and carries out a whole objective through the `android_` tools,
checking **every step against a fresh screenshot** before the next.

| command | |
|---|---|
| `cod.ui_status` | the UI state as JSON: screen (map, city, march panel, a dialog, ...), exact X/Y, open tile panel, march list. Every other command ends with the same, as `"ui"` (`cod.state` is an alias) |
| `cod.goto X Y` | the game's go-to box: types, checks what it typed, confirms the readout |
| `cod.inspect [X Y]` | tap a tile's object, read its panel: kind, exact X/Y, buttons, a crop |
| `cod.explore [radius=] [max=]` | every badge in view (and neighbouring views): kind and exact X/Y |
| `cod.marches` | slots used/total; each march's X/Y, timer and state (gathering / marching / returning) |
| `cod.gather X Y` | send a new march to the node at X/Y; confirmed from the march list |
| `cod.rally [row=N]` | join an alliance rally on a monster with the default march; confirmed by the row's joined flag |
| `cod.return <row \| X Y \| all>` | recall a march; confirmed by its recall button disappearing |
| `cod.inventory [tab=]` | open the bag, optionally a tab; screenshot |
| `cod.daily` | daily challenges: each row's progress and button |
| `cod.close` | back to the map: panels, the march panel, back-arrow dialogs, promotions, the city |
| `pack.list` | content packs: built in, and found in the pack directories |
| `pack.check <pack\|dir>` | offline: the pack loads, each template finds itself, every case comes out as stated |
| `pack.find <pack> [names]` | where a pack's templates are on the screen now |
| `pack.screen <pack>` | which of the pack's `screens.tsv` screens is showing |
| `pack.tap <pack> <template> [expect=]` | tap a template found on the screen; refuses `no_tap` ones |

### Why commands, and why here

Driving Call of Dragons through the primitives worked with Claude as the
client and not with others (codex, qwen). The hazards are the ones the
primitives leave to the client, and every one of them was hit while writing
these commands: a tap that did not take, a panel that opened over the spot
the next tap was aimed at, a keypad that opens somewhere else for the second
field, a coordinate read off the wrong frame. Each sequence that a model had
to rediscover every session — and could get wrong at any of a dozen steps — is
a command here, written once, verified once.

They are **not MCP tools**: one `nautilus_run` takes a line, so the tool list
does not grow with them, and `help` is the catalogue (the tool's description
lists them too, for a model that never calls `help`). They act **only through
the hub's own routing** (`android_tap`, `android_observe`), so they work
against the in-process core and the Swift core alike, and the frame store's
rules still hold. Nothing outside `run/cod.rs` knows the game exists.

A command that cannot confirm where it is **stops**, with the step log and a
half-size screenshot of where it stopped. It does not carry on blind: during
development one unverified dismiss tap hit an event chest and opened a sale,
and the next three taps landed on the sale.

### Navigation is the go-to box, not keys or dragging

The obvious alternatives were tried on the device and do not work:

| | |
|---|---|
| `input keyevent DPAD_*`, WASD, gamepad source, `--longpress` | the camera does not move |
| a real keyboard attached to the device | only Esc does anything, and it is BACK: it closes the open panel, or with none open asks to quit the game — so it is no safer than BACK and nothing sends it |
| mouse wheel / pinch | Android 11's `input` has neither; the Retroid's virtual mouse has no wheel axis |
| drag | works, but coarsely (a 300 px drag moved the camera 2 tiles) and inexactly; the readout then has to be read to know where it went |

The game's own coordinate box (the magnifier beside the readout) jumps the
camera to an exact tile, centred, at a standard zoom. Its keypad is the game's,
not the Android IME — `input text` types nothing into it — so digits are
tapped, and the Y keypad opens 120 px right of the X one. A go-to costs about
20 s, almost all of it the device: a tap is ~0.65 s (`input` starts a JVM) and a
screenshot ~1.0 s (PNG encoding on the device), and it checks itself at every
step.

### Every result says where it left the screen

A command's result — success **and** failure — ends with `"ui"`: the same
structured state `cod.ui_status` returns, read from the command's last
screenshot when nothing was tapped after it, else from a new one. An agent
should not have to observe again to know whether the dialog it opened is still
open, or whether a failed command left a panel over the map.

```json
"ui": {"screen": "map", "x": 1117, "y": 790, "tile_panel": null, "march_list": "closed"}
```

`screen` is map, city, march_panel, march_compose, march_select,
alliance_gatherers, promotion, dialog or unknown; overlays are tested before
the map, because a dialog can leave the map's corner button visible, dimmed,
behind it. `march_list` is `none` when no march is out — the game draws no
list then — which is different from `closed`.

Two screens say more than their name:

```json
{"screen": "city", "selected": {"building": "infantry_barracks", "info_at": [0.448, 0.77]}}
{"screen": "dialog", "dialog": "items", "tab": "resources", "title": "資源"}
```

- **City.** A tapped building is ringed with round buttons, the info button
  (a blue scroll) always leftmost, and its name drawn above them. The ring is
  found by that button; the name by a masked label template in a narrow band
  beside it (its top is 33-35 px above the button's centre on every ring
  measured). A ring whose name is not learned is `"unknown"` — something is
  selected, and it is not guessed — and `null` means nothing is.
- **Dialogs** are named by their title, the white text after the back arrow.
  The item bag's title is the name of the tab showing, so the tab comes free;
  the quest dialog's second side tab is titled タイタンの遺産 and holds the
  daily challenges (`tab: "challenges"`). An unlearned title is
  `"dialog": null`, still with `close_with`.

`cod.close` leaves the city by its map button, so "back to the map" holds from
there too; commands that need the map still refuse to start in the city rather
than leaving it themselves.

### Finding known pictures: a template matcher, not OpenCV

`run/matcher.rs` (~450 lines, no dependency beyond `png`) finds a picture cut
from a real screenshot — an icon, or a button's label — inside a stated area.
The game draws its UI at one size and every screenshot is resampled to the
reference size, so plain template matching is enough: no scales, rotation or
keypoints.

- **Score:** normalised cross-correlation with the three channels taken as one
  vector — a dimmed screen barely moves it, colour still counts.
- **Transparent pixels are ignored**, so an icon over the moving map is
  compared on the icon alone (the recall button is masked to its circle).
- **Refuses rather than guesses:** the best place must reach the template's
  score and beat the best place elsewhere by 0.1.
- A reduced copy is searched first, then a few peaks refined at full size:
  ~100 ms for six templates over a whole screen.

**Labels are masked to the text plus a 2 px rim**, and are only searched
inside the button already found by colour. Unmasked, the button's own
gradient dominated: 採集 scored 0.95 on the 派遣 button. Masked, any short dark
word still scores 0.81-0.88 across a whole screen, against 0.98-1.0 for the
real one inside its button — so labels confirm a button, they do not find one
(threshold 0.94).

The icons replaced hand-tuned pixel rules that each took a measuring session
(the toggle took three tries); measured over ~60 saved screens the template
and the rule agreed everywhere, with the next-best place at 0.17-0.59.

**One thing in the game is not drawn at one size**: a city building's ring
pops in with a bounce, and the city's zoom is the player's. A fifth column in
`templates.tsv` lists the scales to look at (`ring-info` uses 0.85-1.16), each
a resized copy of the template searched the same way. Building names are not
given scales, deliberately: they are fixed-size UI, scoring exactly 1.00 at
scale 1 on every shot, and text does not survive a 3% misfit — a name caught
mid-bounce (ring and label both ~5% large) scored 0.88-0.92 and is reported
as `unknown`, which is the honest answer for that frame.

Adding one: cut it from a screenshot (alpha 0 where it should be ignored)
into the pack's `templates/`, add a line to its `templates.tsv` (name, file,
area, score, [scales]), and crops of real screens to its `cases/` with
`yes`/`no` per template in `cases.tsv` — the `new-contentpack` skill walks
through it, with `packtool.py` doing the cutting. `COD_TEMPLATES=1 NAUTILUS_COD_SHOTS=<dir> cargo test cod_screens
-- --ignored --nocapture` prints every template's best score on every
screenshot (`COD_TEMPLATES=ring-info,bld-market` names the ones to print);
`COD_UI=1` prints `ui_status` and how long it took.

### Content packs: what an app looks like is data

The matcher and the digit reader know no game. What they look *for* is a
**content pack**, a directory under `contentpacks/`:

| file | |
|---|---|
| `pack.toml` | name (= the directory), title, app package, `reference` size, `no_tap` |
| `templates.tsv`, `templates/` | the pictures and where each may appear |
| `screens.tsv` | optional: a screen is the templates found on it, first match wins |
| `glyphs/` | optional: the digit reader's labelled samples |
| `cases/` | crops of real screens, `yes`/`no` per template |

`build.rs` compiles every pack under `contentpacks/` in — listing files is
the build's job, so there is no `FILES` array to keep in step any more — and
`cases/` into the tests only (they are most of the bytes). `cod.rs` asks the
built-in `cod` pack for its templates and reader by name. One check,
`Pack::check`, serves both `cargo test` (every built-in pack) and
`pack.check` (any directory): the pack loads with no problems, each template
finds itself pasted onto grey, each case comes out as `cases.tsv` says, the
glyph samples read back and, leave-one-out, are never misread. Templates
lacking a yes or a no case are listed as `untested`, not failed.

At run time packs are also read from `$NAUTILUS_PACKS` (a path list), else
`~/.config/nautilus/contentpacks/`, and any `pack.*` command takes a
directory path. A pack read from a directory is loaded afresh on every
command, so a pack being cut from a test play is used and checked without
rebuilding anything. A built-in name wins over a directory of the same name
— `cod.*` and `pack.* cod` never disagree — and `pack.list` names the
shadowed one. A directory pack reads only files inside itself.

The `pack.*` commands are generic on purpose: they find, classify and press,
and know nothing of what a button does. A game that needs more — a sequence,
a number read, a refusal like `cod.rally`'s — gets its own module, as
`cod.rs`. `pack.tap` refuses templates in the pack's `no_tap` list, for
whatever spends or cannot be undone.

### Reading digits without OCR

`run/vision.rs` reads a short line of digits and punctuation in the game's
font, at a place known to hold one — the readout, a panel footer, a march row.
It is **not OCR** and must not grow into it; see *There is no OCR on Linux*.
The rule it is built around is the same: **a glyph is read correctly or
refused, never read as a different digit**, and callers parse with a strict
pattern, so a refusal becomes "could not read", never a wrong number.

- Glyphs are column runs of ink inside the text's row band; each is matched to
  labelled samples (a pack's `glyphs/*.png` + `labels.tsv`; the samples *are*
  the templates).
- A match must beat the nearest *other* character by 1.4x. Distance alone
  cannot catch a digit whose own template is missing: with the readout's only 9
  left out, it sat at 0.035 from a 0, inside the range of correct reads.
- The threshold comes from the crop's own contrast, which shifts with what else
  the crop holds, so each line is read at three thresholds and a glyph kept only
  where two agree. One threshold alone called a 7 a Y.
- `parse_xy` refuses a number that runs into a `?`. Without that, `Y:796` read
  as `Y:7??` came back as 7 — a real bug, caught on a live panel.

`vision::check_samples`, part of every pack's check, is leave-one-out over
every sample and asserts exactly that property. Adding a sample: crop it into
the pack's `glyphs/`, add a line to `labels.tsv` (`_` for a glyph present but
not learned, such as a footer's kanji). Real screenshots can
be run through every detector with
`NAUTILUS_COD_SHOTS=<dir> cargo test cod_screens -- --ignored --nocapture`.

### What the game taught

- **An object's panel names the tile it stands on, but its sprite is drawn
  ~70 px above that tile.** After `cod.goto` to a node's coordinates the node is
  just above the centre, and the centre itself is bare ground of the same tile
  ("empty X:1151 Y:802" under a node whose own panel says X:1151 Y:802).
  `cod.inspect` therefore taps the badge nearest the centre first and checks
  the footer.
- **Tile panels are recognised by their button row plus a parseable footer**,
  never by colour alone, and the kind by the buttons: blue-red-blue is an empty
  tile (移転 — city relocation — is the first; nothing presses it), one blue is
  a resource (採集), one red a darkling (攻撃), gold a beast (捕獲). A
  darkling's footer is ~46 px lower (a checkbox row sits between), and its
  portrait covers the readout — so `cod.close` checks for a panel before
  deciding the map is covered.
- **The march list exists only while a march is out.** With every march
  home, the hero column and its toggle vanish, and the toggle moves with the
  number of marches (y 312 with five, 335 with one) — so it is found, not
  remembered. A row's state is its tint plus its button: green gathering,
  blue with the gold recall button marching out, blue without it returning
  (and a returning row's X/Y is the city's). Recall asks no confirmation.
- **An alliance building is different.** It has a name banner instead of a
  level badge, its sprite sits off-centre, and the bare ground of its own tile
  reports the same X/Y — so `find_panel` keeps looking past an empty panel.
  Its 採集 opens a list of its gatherers first, with a タップして加入 (join)
  row, then the usual march-select view.
- **The march panel's slot counter is too faint to rely on.** "4/5" in light
  grey reads as two glyphs, not three. The panel is recognised by its 部隊管理
  title (a template), and the count falls back to the rows read.
- **Gathering is 採集 → 部隊作成 → 進軍.** 採集 zooms the map out into a
  march-select view whose card offers 部隊作成; the composition screen comes
  pre-filled with the game's default heroes and troops. `cod.gather` sends that
  default, refusing only an empty one.
- **A rally is joined from 同盟 → 戦争 (the 集結 list).** Each row has the
  starter at the left, the target at the right, and a green + between; the +
  leads to the same march-select view and 部隊作成 → 進軍 as gathering. Once
  joined the + is gone and a green flag sits at the row's left, 69 px above
  the + line. `cod.rally` joins only rallies whose target it recognises as a
  monster (闇の城砦, by a name template) — a rally on a player is refused even
  with `row=N` — and never starts one. An empty list says
  同盟に戦争は起きていません: a rally sets off when its timer ends, and then
  it is gone from the list.
- **Taps do not always take.** アイテム needed three taps once and one the next
  time; every opener retries and checks.
- **Never BACK, nor Esc — the game treats them alike.** With nothing open
  either asks to quit the game. `cod.close` uses the dialog's own back arrow,
  a promotion's X (found by shape: its dark pixels lie on the diagonals), or
  a tap on the map away from a panel.

Measured on the Retroid Pocket 3+ (1336x752), the only screen these were
written against; another size is resampled to it, untested.

## Build & Run

```bash
make build          # Rust core + hub, and on macOS the Swift server
make test           # both suites (Linux: Rust only)
make install        # ~/bin/nautilus-mcp (hub); on macOS also ~/bin/nautilus-mcp-macos (core)
make list-tools     # what this machine offers

# configuration (all optional)
nautilus-mcp --config ./config.example.toml
NAUTILUS_CONFIG=~/.config/nautilus/config.toml nautilus-mcp

# other MCP servers, and project commands as tools
nautilus-mcp add godev -- ~/src/go-dev-mcp/output/godevmcp serve
nautilus-mcp add example https://mcp.example.com/mcp && nautilus-mcp auth example
nautilus-mcp wrap test 'make test'
nautilus-mcp ls -v; nautilus-mcp tools; nautilus-mcp call godev search_godoc query=mcp

# after changing crates/lib/src/nautilus.udl
make gen-uniffi
```

Exercise the protocol by hand — it is just lines of JSON:

```bash
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  | swift/.build/debug/nautilus-mcp
```

## Project Structure

```
nautilus-mcp/
├── crates/lib/src/      # nautilus_core: android controls + UniFFI surface
│   ├── android/         # device.rs (adb transport), tools.rs (primitives)
│   └── nautilus.udl
├── crates/lib/examples/ # android_probe.rs — drive the tools without the server
├── crates/server/src/   # the hub: mcp.rs, cli.rs, the in-process core, proxy/, run/
├── contentpacks/        # what each app looks like: templates, screens, glyphs, cases (cod)
├── .claude/skills/new-contentpack/  # building a pack from a test play, and packtool.py
├── swift/Sources/
│   ├── NautilusMcp/     # executable: args + stdio loop
│   ├── NautilusKit/     # MCP server + tools
│   ├── BrowserAX/       # Accessibility reader (Safari, Edge) + the element model
│   ├── ScreenCapture/   # WindowManager, OCR, ObjectDetector, ScreenPerception
│   ├── FoundationModelsKit/, AgentCore/, TTS/, Util/
│   └── NautilusBridge(FFI)/
├── scripts/gen_uniffi.sh
└── Makefile
```

## Troubleshooting

**An MCP client does not see the server at all**: check the installed binary
actually launches — `~/bin/nautilus-mcp --help; echo $?`. An exit of **137** is
SIGKILL, and the crash report will say `Taskgated Invalid Signature`.
Overwriting a binary that has already been run leaves the kernel holding a stale
ad-hoc signature for that path; every later launch is killed before it prints
anything, so the client sees a server that never answers. `make install`
re-signs for this reason; to fix a copy made some other way:

```bash
codesign --force --sign - ~/bin/nautilus-mcp
```

Nothing about the file gives this away — it is byte-identical to a working
binary and `codesign -v` calls it valid.

**"library 'nautilus_core' not found"**: `cd crates && cargo build --release`

**"no such module 'nautilus_coreFFI'"**: `bash scripts/gen_uniffi.sh`

**UniFFI checksum mismatch**: regenerate; the script copies for you.

**No `android_` tools**: check `adb devices`. An `unauthorized` device needs the
on-screen "Allow USB debugging" prompt accepted. Plugged in after the server
started? Call `nautilus_refresh` — no session restart needed. The reason is in
`nautilus_status`.

**No `browser_observe`**: Accessibility is not granted, and the grant belongs to
the application that *launches* the server — your terminal, or the MCP client —
not to `nautilus-mcp` itself and not to the browser. Add that application in
System Settings → Privacy & Security → Accessibility and restart it. Because the
grant follows the launcher, switching MCP clients means granting again, while
reinstalling the server does not.

**`browser_observe` on Chrome returns only the toolbar**: that is Chrome, not a
bug. It publishes no page through Accessibility at all, and the DevTools-protocol
backend that used to cover it went with the control tools. Read the page in
Safari or Edge, or fall back to `macos_capture_window` plus `image_ocr`.

**Looking for `browser_activate`, `browser_scroll`, `browser_back`,
`browser_record_*`**: removed on purpose — see *The browser is read and never
driven*. This server does not act on a browser. Ask the user to do it (the `say`
tool is there for exactly that) and observe again afterwards.

**`say` runs but nothing is heard**: the voice does not match the language of
the text, and AVSpeechSynthesizer is silent rather than approximate in that
case. It should not happen now — the voice is chosen per sentence — but a voice
pinned in the config for the wrong language would do it. The startup log names
the config in effect, and a configured voice that is not installed is warned
about there too.

**No `ask_local_model`**: the on-device model is unavailable (not Apple silicon,
or Apple Intelligence off). Logged at startup; the tool is simply absent.

**Screen capture returns nothing**: grant Screen Recording to the app that
launched the server, then restart it. `macos_permissions` reports whether it is
granted and names that application. Note these tools are **not** removed when
the grant is missing — they stay in the list and fail on the way to
`SCShareableContent`, which every one of them goes through.

**Anything is missing and it is not obvious why**: call `nautilus_status` — the
hub's, always present: core, startup reasons, every proxied server with its last
error and stderr, config errors. On macOS, `macos_permissions` adds the grants.

**A proxied server's tools are missing or failing**: `nautilus_status`, or
`nautilus-mcp tools <name>` in a terminal. Either shows the start error and the
server's stderr.

**The agent does not see new tools after a rebuild**: `tools/list_changed` was
sent, but some clients ignore it. `nautilus_search_tools` and
`nautilus_call_tool` always see the current set.

**A rebuild is picked up too early**: raise `--settle` in the client
registration, e.g. `claude mcp add nautilus -- nautilus-mcp --settle 1s`.

**A `${VAR}` header is empty**: the variable is not in the environment the
client launches nautilus-mcp with (`claude mcp add -e VAR=... nautilus -- ...`).

**`auth` fails with "dynamic client registration failed"**: the provider needs
a pre-registered client — `nautilus-mcp auth --client-id ID --port N <name>`,
with `http://127.0.0.1:N/callback` registered as its redirect URI. Over SSH,
forward that port and pass `--no-browser`.

## What is deliberately not here

The agent (app-server client, backend spawning, goals, skills, conversation
memory), the Windows C# frontend, speech recognition, and the voice REPL. They
live in the history of [voice-agent](https://github.com/fpt/voice-agent).

From go-mcpproxy: **prompts and resources are not proxied** — tools only, as
there — and its config file is not read.

Browser **control** and the demonstration recorder were here and were removed —
`browser_activate`, `browser_set_value`, `browser_scroll`, `browser_back`,
`browser_record_*`, `browser_events_*`, the `BrowserCDP` target and the
`CGEventTap` with them. The reasoning is in *The browser is read and never
driven*; the code is on the `backup/browser-cdp-and-control` branch if any of
the measurements behind it are ever needed again.
