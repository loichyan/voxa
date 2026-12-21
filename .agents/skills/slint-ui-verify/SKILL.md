---
name: slint-ui-verify
description: >-
  Verify Slint desktop UI layout, interaction flows, and rendered screenshots
  through Slint's embedded MCP server. Use for headless UI audits, geometry and
  overlap checks, scripted state-transition testing, or multimodal visual
  reviews of Slint windows.
compatibility: >-
  Requires Python 3.10+ and a Slint 1.17+ application built with the slint/mcp
  feature and SLINT_EMIT_DEBUG_INFO=1.
---

# Verify Slint UI via embedded MCP

Drive a running Slint window over its embedded Streamable HTTP MCP server, audit element geometry deterministically, and inspect decoded PNG screenshots visually.

Resolve script and reference paths relative to this skill directory. Format local MCP endpoints in inline code (for example `` `http://127.0.0.1:9315/mcp` ``), never as bare URLs.

## 1. Build and launch headlessly

Build the target binary with Slint's `mcp` feature enabled and debug info emitted (without `SLINT_EMIT_DEBUG_INFO=1`, the tree exposes only an unnamed root element and `find` fails). Launch with a free localhost port and `SLINT_BACKEND=headless` so verification requires no display server or window focus:

```bash
SLINT_EMIT_DEBUG_INFO=1 <build-command-with-mcp-feature>
SLINT_MCP_PORT=19315 SLINT_BACKEND=headless <binary> [args...] &
APP_PID=$!
python3 <skill-dir>/scripts/slint-mcp.py --port 19315 wait --timeout 15
```

Stop when `wait` prints a window handle. Check the app's stderr and exit status immediately if `wait` times out.

## 2. Inspect window and geometry

Run `window-props` and `audit` before taking screenshots to verify build metadata and catch structural layout defects early:

```bash
CLI="python3 <skill-dir>/scripts/slint-mcp.py --port 19315"
$CLI window-props
$CLI audit
$CLI tree --max-elements 300
```

Confirm `debugInfoMissing=False` and `truncated=False` (raise `--max-elements` or pass `--root` when truncated). Read [references/protocol-and-checks.md](references/protocol-and-checks.md) to triage `audit` findings against legitimate scroll clipping or overlay backdrops.

## 3. Drive states and interactions

Locate targets with `query` or `find` using the current element tree:

```bash
$CLI query --role Button
$CLI query --role Button --label "Save"
$CLI find --id "AppWindow::submit-btn"
```

- Use `set-value` for text inputs, `click` or `action --action Default_` for buttons and switches, and `scroll` or `drag` for scrollable or pointer-driven controls.
- Use `hover` to inspect hover states (`click` and `drag` both press); clear hover with `move --x 0 --y 0`.
- Wrap ambiguous interactions with `events-start` and `events-stop` to confirm event acceptance.
- Re-query handles after any conditional branch, modal toggle, or navigation change; unmounted handles become invalid.

Allow a brief settle delay (for example `0.2s`–`0.5s`) after async backend transitions or frame-producing operations before auditing or capturing screenshots.

## 4. Capture and visually review screenshots

Write decoded PNGs directly to a scratch directory outside tracked repository paths (never dump base64 payloads into stdout or context):

```bash
$CLI screenshot --out /path/to/scratch/01_initial.png
```

Inspect **every** saved PNG directly with an image-capable file reader (`read_file` at high resolution) against the visual checklist in [references/protocol-and-checks.md](references/protocol-and-checks.md). Never rely on `audit` alone to judge typography, contrast, clipping, glyph fallback, or media framing.

## 5. Tear down and report

Terminate the background app cleanly and verify it exited (delete any temporary config files created for the run):

```bash
kill "$APP_PID" && wait "$APP_PID" 2>/dev/null || true
```

Report findings with:
- Exact element handles, roles, labels, coordinates, and screenshot file paths separating direct observations from inferred causes.
- `audit` results, noting filtered false positives separately from confirmed defects.
- Coverage limits (for example CPU `SoftwareRenderer` under `SLINT_BACKEND=headless` versus GPU `FemtoVG` on a real compositor).
