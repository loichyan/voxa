# Slint MCP protocol and visual review checklist

Reference loaded on demand when interpreting handles, enum parameters, `audit` anomalies, or rendered screenshots.

## Handle contract

- Handles are protobuf-JSON `{index, generation}` pairs encoded as uint64 strings; `{}` represents `0:0`.
- The CLI accepts `INDEX:GEN` (for example `1:0` or `0:0`) or a JSON object.
- **Window handles and element handles are not interchangeable.** Obtain window handles from `windows` and element handles from `window-props` (`rootElementHandle`), `tree`, `find`, or `query`.
- Live elements keep their handles across queries; conditional branches (`if ...`) destroy handles when hidden. Always re-query after modal open/close or state switches.

## Supported enum values

Pass exact PascalCase spellings:

- `AccessibleRole`: `Unknown`, `Button`, `Checkbox`, `Combobox`, `List`, `Slider`, `Spinbox`, `Tab`, `TabList`, `Text`, `Table`, `Tree`, `ProgressIndicator`, `TextInput`, `Switch`, `ListItem`, `TabPanel`, `Groupbox`, `Image`, `RadioButton`, `RadioGroup`, `Banner`, `Complementary`, `ContentInfo`, `Form`, `Main`, `Navigation`, `Region`, `Search`
- `PointerEventButton`: `Left`, `Right`, `Middle`, `Back`, `Forward`, `Other`
- `ClickAction`: `SingleClick`, `DoubleClick`
- `ElementAccessibilityAction`: `Default_`, `Increment`, `Decrement`, `Expand`
- `KeyEventType`: `PressAndRelease`, `Press`, `Release`

## Custom widget targeting caveat

Slint components built from raw `Rectangle` + `TouchArea` do not expose an accessible role or label automatically. When `query --role Button` misses a visible control, inspect `tree` for `TouchArea` or `Rectangle` type names and verify whether the widget should declare `accessible-role` and `accessible-label` for both accessibility and reliable automation.

## Triaging `audit` findings

| Finding | Likely real defect | Likely benign (verify visually) |
| :--- | :--- | :--- |
| `debugInfoMissing` | Built without `SLINT_EMIT_DEBUG_INFO=1`; rebuild before trusting tree results. | None. |
| `tree_truncated` | Large UI exceeded `--max-elements`; re-run with higher limit or `--root`. | None. |
| `zero_size_visible` | Missing `min-width`/`min-height` or broken layout constraint collapses control. | Parent wrapper whose child holds the interactive hit box, or intentionally collapsed spacer with inherited label. |
| `out_of_bounds` | Modal, form, or toolbar overflows logical window bounds (clipped or unreachable controls). | Off-viewport items inside a `ScrollView`/`Flickable` that can be scrolled into view, or oversized decorative background layers. |
| `interactive_overlap` | Sibling buttons/inputs collide or clip into each other at the current window size. | Two distinct controls layered inside a composite widget where one intentionally sits on top (confirm click hit-testing visually). |

## Multimodal screenshot checklist

Inspect every captured PNG for:

1. **Viewport fit and overflow**: Confirm modals, dialogs, expanded forms, and footers sit completely inside the window bounds with reachable primary actions at both preferred and minimum window sizes.
2. **Text wrapping and clipping**: Check button labels, headers, long URIs, status banners, and placeholders for unintended ellipsis, mid-word truncation, or vertical clipping.
3. **Typography and glyph fallback**: Confirm CJK, symbols, and monospace snippets render without tofu boxes (`□`) or broken baselines. Note that `SLINT_BACKEND=headless` uses the CPU `SoftwareRenderer` and system font fallback, which can differ subtly from GPU `FemtoVG`/`Skia` antialiasing.
4. **Alignment and spacing**: Check horizontal/vertical padding, label-to-input rhythm, badge alignment, and consistent corner radii/borders across peer panels.
5. **Contrast and visual hierarchy**: Verify primary actions stand out clearly from secondary/disabled controls, and error/warning banners remain legible against their background.
6. **Media and dynamic content**: Verify live/synthetic video frames keep correct aspect ratio (`cover`/`contain`), PiP overlays do not cover essential controls, and empty/idle placeholders communicate state clearly.
7. **State integrity**: Confirm visible identity, registration status, form errors, and active-tab highlights match the exact interaction just performed.
