#!/usr/bin/env python3
"""Zero-dependency CLI client for Slint's embedded MCP HTTP server (1.17+)."""

from __future__ import annotations

import argparse
import base64
import json
import os
import struct
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

INTERACTIVE_ROLES = {
    "Button",
    "Checkbox",
    "Combobox",
    "ListItem",
    "RadioButton",
    "Slider",
    "Spinbox",
    "Switch",
    "Tab",
    "TextInput",
}
OVERLAP_ROLES = {
    "Button",
    "Checkbox",
    "Combobox",
    "RadioButton",
    "Slider",
    "Switch",
    "Tab",
    "TextInput",
}
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


class McpError(RuntimeError):
    """Raised when an MCP transport, JSON-RPC, or tool call fails."""


class McpClient:
    def __init__(self, url: str, timeout: float = 15.0) -> None:
        self.url = url
        self.timeout = timeout
        self._next_id = 1

    def request(self, method: str, params: dict[str, Any] | None = None) -> Any:
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": self._next_id, "method": method}
        self._next_id += 1
        if params is not None:
            payload["params"] = params
        body = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            self.url,
            data=body,
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
            },
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                raw = resp.read()
        except urllib.error.HTTPError as exc:
            detail = exc.read().decode("utf-8", errors="replace").strip()
            raise McpError(f"HTTP {exc.code} from {self.url}: {detail}") from exc
        except (urllib.error.URLError, OSError) as exc:
            raise McpError(f"Cannot reach {self.url}: {exc}") from exc

        try:
            msg = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise McpError(f"Invalid JSON response from {self.url}: {exc}") from exc

        if "error" in msg:
            err = msg["error"]
            raise McpError(f"JSON-RPC error {err.get('code')}: {err.get('message')}")
        return msg.get("result")

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        payload: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        body = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            self.url,
            data=body,
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
            },
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                resp.read()
        except (urllib.error.URLError, OSError):
            # Notifications expect no reply body; connection close/204 is fine.
            return

    def initialize(self) -> Any:
        result = self.request("initialize", {})
        self.notify("notifications/initialized")
        return result

    def call_tool(self, name: str, arguments: dict[str, Any] | None = None) -> dict[str, Any]:
        result = self.request("tools/call", {"name": name, "arguments": arguments or {}})
        if not isinstance(result, dict):
            raise McpError(f"Unexpected tool result for {name}: {result!r}")
        if result.get("isError"):
            texts = [
                block.get("text", "")
                for block in result.get("content", [])
                if block.get("type") == "text"
            ]
            raise McpError("\n".join(texts) or f"Tool {name} failed")
        return result

    def call_tool_json(self, name: str, arguments: dict[str, Any] | None = None) -> Any:
        result = self.call_tool(name, arguments)
        for block in result.get("content", []):
            if block.get("type") == "text":
                try:
                    return json.loads(block.get("text", ""))
                except json.JSONDecodeError as exc:
                    raise McpError(f"Non-JSON text from {name}: {exc}") from exc
        raise McpError(f"No JSON content block returned by {name}")


def resolve_url(args: argparse.Namespace) -> str:
    if args.url:
        return args.url
    if args.port is not None:
        host = args.host or os.environ.get("SLINT_MCP_HOST") or "127.0.0.1"
        return f"http://{host}:{args.port}/mcp"
    env_url = os.environ.get("SLINT_MCP_URL")
    if env_url:
        return env_url
    host = args.host or os.environ.get("SLINT_MCP_HOST") or "127.0.0.1"
    port = os.environ.get("SLINT_MCP_PORT") or "9315"
    return f"http://{host}:{port}/mcp"


def parse_handle(raw: str) -> dict[str, str]:
    text = raw.strip()
    if text.startswith("{"):
        data = json.loads(text)
        if not isinstance(data, dict):
            raise McpError(f"Invalid handle JSON: {raw}")
        return {
            "index": str(data.get("index", "0")),
            "generation": str(data.get("generation", "0")),
        }
    if ":" not in text:
        raise McpError(f"Expected handle as INDEX:GEN or JSON object, got {raw!r}")
    index, gen = text.split(":", 1)
    if not index.isdigit() or not gen.isdigit():
        raise McpError(f"Handle fields must be non-negative integers, got {raw!r}")
    return {"index": index, "generation": gen}


def fmt_handle(handle: dict[str, Any] | None) -> str:
    if not handle:
        return "0:0"
    return f"{handle.get('index', '0')}:{handle.get('generation', '0')}"


def resolve_window(client: McpClient, raw_window: str | None) -> dict[str, str]:
    if raw_window:
        return parse_handle(raw_window)
    data = client.call_tool_json("list_windows")
    handles = data.get("windowHandles") or []
    if not handles:
        raise McpError("No open windows reported by list_windows")
    h = handles[0]
    return {"index": str(h.get("index", "0")), "generation": str(h.get("generation", "0"))}


def resolve_root_element(
    client: McpClient, raw_window: str | None, raw_root: str | None
) -> tuple[dict[str, str], dict[str, Any] | None]:
    if raw_root:
        return parse_handle(raw_root), None
    win = resolve_window(client, raw_window)
    wprops = client.call_tool_json("get_window_properties", {"windowHandle": win})
    root = wprops.get("rootElementHandle") or {}
    return {
        "index": str(root.get("index", "0")),
        "generation": str(root.get("generation", "0")),
    }, wprops


def modifiers_arg(args: argparse.Namespace) -> dict[str, bool] | None:
    mods = {
        "shift": bool(getattr(args, "shift", False)),
        "control": bool(getattr(args, "ctrl", False)),
        "alt": bool(getattr(args, "alt", False)),
        "meta": bool(getattr(args, "meta", False)),
    }
    return mods if any(mods.values()) else None


def elem_rect(node: dict[str, Any]) -> tuple[float, float, float, float]:
    pos = node.get("absolutePosition") or {}
    size = node.get("size") or {}
    return (
        float(pos.get("x", 0.0)),
        float(pos.get("y", 0.0)),
        float(size.get("width", 0.0)),
        float(size.get("height", 0.0)),
    )


def elem_names(node: dict[str, Any]) -> str:
    entries = node.get("typeNamesAndIds") or []
    parts: list[str] = []
    for entry in entries:
        tname = entry.get("typeName") or ""
        eid = entry.get("id") or ""
        if eid:
            parts.append(f"{tname}#{eid}" if tname else f"#{eid}")
        elif tname:
            parts.append(tname)
    return " / ".join(parts) if parts else "<unnamed>"


def elem_summary(node: dict[str, Any], handle: dict[str, Any] | None = None) -> str:
    h = fmt_handle(handle if handle is not None else node.get("handle"))
    x, y, w, hgt = elem_rect(node)
    role = node.get("accessibleRole") or ""
    opacity = float(node.get("computedOpacity", 0.0))
    label = node.get("accessibleLabel") or ""
    value = node.get("accessibleValue") or ""
    placeholder = node.get("accessiblePlaceholderText") or ""

    bits = [
        f"{h:<7}",
        elem_names(node),
        f"rect=({x:.1f},{y:.1f},{w:.1f}x{hgt:.1f})",
        f"op={opacity:.2f}",
    ]
    if role and role != "Unknown":
        bits.append(f"role={role}")
    if label:
        bits.append(f"label={label!r}")
    if value:
        bits.append(f"value={value!r}")
    if placeholder:
        bits.append(f"placeholder={placeholder!r}")
    return "  ".join(bits)


def contains(
    outer: tuple[float, float, float, float], inner: tuple[float, float, float, float], tol: float = 0.5
) -> bool:
    ox, oy, ow, oh = outer
    ix, iy, iw, ih = inner
    return (
        ix >= ox - tol
        and iy >= oy - tol
        and ix + iw <= ox + ow + tol
        and iy + ih <= oy + oh + tol
    )


def overlap_area(
    a: tuple[float, float, float, float], b: tuple[float, float, float, float]
) -> float:
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    dx = min(ax + aw, bx + bw) - max(ax, bx)
    dy = min(ay + ah, by + bh) - max(ay, by)
    if dx <= 0.0 or dy <= 0.0:
        return 0.0
    return dx * dy


def run_audit(
    wprops: dict[str, Any], tree: dict[str, Any], max_items: int = 20
) -> dict[str, Any]:
    scale = float(wprops.get("scaleFactor", 1.0)) or 1.0
    phys = wprops.get("size") or {}
    win_w = float(phys.get("width", 0)) / scale
    win_h = float(phys.get("height", 0)) / scale

    elements = tree.get("elements") or []
    findings: dict[str, list[dict[str, Any]]] = {
        "zero_size_visible": [],
        "out_of_bounds": [],
        "interactive_overlap": [],
    }

    overlap_candidates: list[tuple[dict[str, Any], tuple[float, float, float, float]]] = []
    tol = 1.5

    for el in elements:
        opacity = float(el.get("computedOpacity", 0.0))
        if opacity <= 0.0:
            continue
        x, y, w, h = elem_rect(el)
        role = el.get("accessibleRole") or ""
        label = el.get("accessibleLabel") or ""
        value = el.get("accessibleValue") or ""
        handle = fmt_handle(el.get("handle"))
        name = elem_names(el)

        if (w <= 0.0 or h <= 0.0) and (role in INTERACTIVE_ROLES or label or value):
            findings["zero_size_visible"].append(
                {
                    "handle": handle,
                    "name": name,
                    "role": role,
                    "label": label,
                    "rect": [round(x, 1), round(y, 1), round(w, 1), round(h, 1)],
                }
            )
            continue

        if w <= 0.0 or h <= 0.0:
            continue

        if win_w > 0.0 and win_h > 0.0:
            if x < -tol or y < -tol or x + w > win_w + tol or y + h > win_h + tol:
                findings["out_of_bounds"].append(
                    {
                        "handle": handle,
                        "name": name,
                        "role": role,
                        "label": label,
                        "rect": [round(x, 1), round(y, 1), round(w, 1), round(h, 1)],
                    }
                )

        if role in OVERLAP_ROLES:
            overlap_candidates.append((el, (x, y, w, h)))

    for i in range(len(overlap_candidates)):
        el_a, ra = overlap_candidates[i]
        for j in range(i + 1, len(overlap_candidates)):
            el_b, rb = overlap_candidates[j]
            area = overlap_area(ra, rb)
            if area <= 4.0:
                continue
            if contains(ra, rb) or contains(rb, ra):
                continue
            findings["interactive_overlap"].append(
                {
                    "a": {
                        "handle": fmt_handle(el_a.get("handle")),
                        "name": elem_names(el_a),
                        "role": el_a.get("accessibleRole") or "",
                        "label": el_a.get("accessibleLabel") or "",
                        "rect": [round(v, 1) for v in ra],
                    },
                    "b": {
                        "handle": fmt_handle(el_b.get("handle")),
                        "name": elem_names(el_b),
                        "role": el_b.get("accessibleRole") or "",
                        "label": el_b.get("accessibleLabel") or "",
                        "rect": [round(v, 1) for v in rb],
                    },
                    "overlapArea": round(area, 1),
                }
            )

    return {
        "logicalSize": {"width": round(win_w, 1), "height": round(win_h, 1)},
        "scaleFactor": scale,
        "elementCount": len(elements),
        "truncated": bool(tree.get("truncated", False)),
        "debugInfoMissing": bool(tree.get("debugInfoMissing", False)),
        "counts": {k: len(v) for k, v in findings.items()},
        "findings": {k: v[:max_items] for k, v in findings.items()},
    }


def print_json(data: Any) -> None:
    print(json.dumps(data, indent=2, ensure_ascii=False))


def cmd_wait(client: McpClient, args: argparse.Namespace) -> int:
    deadline = time.monotonic() + args.timeout
    last_err = ""
    while time.monotonic() < deadline:
        try:
            client.initialize()
            data = client.call_tool_json("list_windows")
            handles = data.get("windowHandles") or []
            if handles:
                for h in handles:
                    print(fmt_handle(h))
                return 0
            last_err = "server reachable, waiting for first window"
        except McpError as exc:
            last_err = str(exc)
        time.sleep(args.interval)
    raise McpError(f"Timed out after {args.timeout}s waiting for MCP window: {last_err}")


def cmd_tools(client: McpClient, _args: argparse.Namespace) -> int:
    res = client.request("tools/list", {})
    for tool in res.get("tools", []):
        desc = (tool.get("description") or "").splitlines()[0]
        print(f"{tool.get('name')}: {desc}")
    return 0


def cmd_windows(client: McpClient, args: argparse.Namespace) -> int:
    data = client.call_tool_json("list_windows")
    if args.format == "json":
        print_json(data)
    else:
        for h in data.get("windowHandles") or []:
            print(fmt_handle(h))
    return 0


def cmd_window_props(client: McpClient, args: argparse.Namespace) -> int:
    win = resolve_window(client, args.window)
    data = client.call_tool_json("get_window_properties", {"windowHandle": win})
    if args.format == "json":
        print_json(data)
    else:
        size = data.get("size") or {}
        pos = data.get("position") or {}
        scale = float(data.get("scaleFactor", 1.0)) or 1.0
        w = int(size.get("width", 0))
        h = int(size.get("height", 0))
        print(f"window={fmt_handle(win)}  root={fmt_handle(data.get('rootElementHandle'))}")
        print(
            f"physical={w}x{h}  logical={w / scale:.1f}x{h / scale:.1f}  "
            f"scale={scale}  pos=({pos.get('x', 0)},{pos.get('y', 0)})"
        )
    return 0


def cmd_tree(client: McpClient, args: argparse.Namespace) -> int:
    root, _ = resolve_root_element(client, args.window, args.root)
    data = client.call_tool_json(
        "get_element_tree", {"elementHandle": root, "maxElements": args.max_elements}
    )
    if args.format == "json":
        print_json(data)
        return 0
    if data.get("debugInfoMissing"):
        print(f"WARNING: debugInfoMissing=true ({data.get('note', '')})", file=sys.stderr)
    for el in data.get("elements") or []:
        print(elem_summary(el))
    if data.get("truncated"):
        print(
            f"WARNING: truncated at {data.get('totalCount', args.max_elements)} elements",
            file=sys.stderr,
        )
    return 0


def cmd_audit(client: McpClient, args: argparse.Namespace) -> int:
    win = resolve_window(client, args.window)
    wprops = client.call_tool_json("get_window_properties", {"windowHandle": win})
    root = wprops.get("rootElementHandle") or {}
    root_handle = {
        "index": str(root.get("index", "0")),
        "generation": str(root.get("generation", "0")),
    }
    tree = client.call_tool_json(
        "get_element_tree", {"elementHandle": root_handle, "maxElements": args.max_elements}
    )
    report = run_audit(wprops, tree, max_items=args.limit)
    if args.format == "json":
        print_json(report)
        return 0

    ls = report["logicalSize"]
    print(
        f"window={fmt_handle(win)}  logical={ls['width']}x{ls['height']}  "
        f"scale={report['scaleFactor']}  elements={report['elementCount']}  "
        f"truncated={report['truncated']}  debugInfoMissing={report['debugInfoMissing']}"
    )
    if report["debugInfoMissing"]:
        print("FAIL: debugInfoMissing=true (rebuild with SLINT_EMIT_DEBUG_INFO=1)")
    counts = report["counts"]
    print(
        f"counts: zero_size_visible={counts['zero_size_visible']}  "
        f"out_of_bounds={counts['out_of_bounds']}  "
        f"interactive_overlap={counts['interactive_overlap']}"
    )
    for kind in ("zero_size_visible", "out_of_bounds"):
        items = report["findings"][kind]
        if items:
            print(f"\n[{kind}]")
            for item in items:
                print(
                    f"  {item['handle']:<7} {item['name']} role={item['role']} "
                    f"label={item['label']!r} rect={item['rect']}"
                )
    overlaps = report["findings"]["interactive_overlap"]
    if overlaps:
        print("\n[interactive_overlap]")
        for pair in overlaps:
            a, b = pair["a"], pair["b"]
            print(
                f"  area={pair['overlapArea']}  "
                f"{a['handle']}({a['role']} {a['label']!r} {a['rect']}) <-> "
                f"{b['handle']}({b['role']} {b['label']!r} {b['rect']})"
            )
    return 0


def cmd_find(client: McpClient, args: argparse.Namespace) -> int:
    win = resolve_window(client, args.window)
    data = client.call_tool_json(
        "find_elements_by_id", {"windowHandle": win, "elementsId": args.id}
    )
    if args.format == "json":
        print_json(data)
    else:
        for h in data.get("elementHandles") or []:
            print(fmt_handle(h))
    return 0


def cmd_query(client: McpClient, args: argparse.Namespace) -> int:
    root, _ = resolve_root_element(client, args.window, args.root)
    stack: list[dict[str, Any]] = []
    if not args.direct_only:
        stack.append({"matchDescendants": True})
    if args.id:
        stack.append({"matchElementId": args.id})
    if args.type:
        stack.append({"matchElementTypeName": args.type})
    if args.type_or_base:
        stack.append({"matchElementTypeNameOrBase": args.type_or_base})
    if args.role:
        stack.append({"matchElementAccessibleRole": args.role})
    if args.label:
        stack.append({"matchElementAccessibleLabel": args.label})
    if len(stack) == (0 if args.direct_only else 1):
        raise McpError("Provide at least one filter (--id, --type, --type-or-base, --role, --label)")

    data = client.call_tool_json(
        "query_element_descendants",
        {"elementHandle": root, "queryStack": stack, "findAll": not args.first},
    )
    # Slint's recursive matcher can return duplicate handles across nested subtrees.
    deduped: list[dict[str, str]] = []
    seen: set[tuple[str, str]] = set()
    for h in data.get("elementHandles") or []:
        eh = {"index": str(h.get("index", "0")), "generation": str(h.get("generation", "0"))}
        key = (eh["index"], eh["generation"])
        if key not in seen:
            seen.add(key)
            deduped.append(eh)
    if args.format == "json":
        print_json({"elementHandles": deduped})
        return 0
    for eh in deduped:
        props = client.call_tool_json("get_element_properties", {"elementHandle": eh})
        print(elem_summary(props, eh))
    return 0


def cmd_props(client: McpClient, args: argparse.Namespace) -> int:
    eh = parse_handle(args.element)
    data = client.call_tool_json("get_element_properties", {"elementHandle": eh})
    if args.format == "json":
        print_json(data)
    else:
        print(elem_summary(data, eh))
    return 0


def cmd_screenshot(client: McpClient, args: argparse.Namespace) -> int:
    win = resolve_window(client, args.window)
    result = client.call_tool("take_screenshot", {"windowHandle": win, "imageMimeType": "image/png"})
    image_b64 = None
    for block in result.get("content", []):
        if block.get("type") == "image":
            image_b64 = block.get("data")
            break
    if not image_b64:
        raise McpError("No image block returned by take_screenshot")
    png_bytes = base64.b64decode(image_b64)
    if len(png_bytes) < 24 or png_bytes[:8] != PNG_SIGNATURE:
        raise McpError("Decoded screenshot payload is not a valid PNG")
    width, height = struct.unpack(">II", png_bytes[16:24])
    out_path = Path(args.out).expanduser().resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(png_bytes)
    print(f"{out_path}  {width}x{height}  {len(png_bytes)} bytes")
    return 0


def cmd_click(client: McpClient, args: argparse.Namespace) -> int:
    payload: dict[str, Any] = {
        "elementHandle": parse_handle(args.element),
        "action": "DoubleClick" if args.double else "SingleClick",
        "button": args.button,
    }
    mods = modifiers_arg(args)
    if mods:
        payload["modifiers"] = mods
    client.call_tool_json("click_element", payload)
    print("ok")
    return 0


def cmd_hover(client: McpClient, args: argparse.Namespace) -> int:
    payload: dict[str, Any] = {"elementHandle": parse_handle(args.element)}
    mods = modifiers_arg(args)
    if mods:
        payload["modifiers"] = mods
    client.call_tool_json("hover_element", payload)
    print("ok")
    return 0


def cmd_move(client: McpClient, args: argparse.Namespace) -> int:
    payload: dict[str, Any] = {
        "windowHandle": resolve_window(client, args.window),
        "position": {"x": args.x, "y": args.y},
    }
    mods = modifiers_arg(args)
    if mods:
        payload["modifiers"] = mods
    client.call_tool_json("move_pointer", payload)
    print("ok")
    return 0


def cmd_drag(client: McpClient, args: argparse.Namespace) -> int:
    payload: dict[str, Any] = {
        "elementHandle": parse_handle(args.element),
        "target": {"x": args.x, "y": args.y},
        "button": args.button,
    }
    mods = modifiers_arg(args)
    if mods:
        payload["modifiers"] = mods
    client.call_tool_json("drag_element", payload)
    print("ok")
    return 0


def cmd_scroll(client: McpClient, args: argparse.Namespace) -> int:
    payload: dict[str, Any] = {
        "elementHandle": parse_handle(args.element),
        "deltaX": args.dx,
        "deltaY": args.dy,
    }
    mods = modifiers_arg(args)
    if mods:
        payload["modifiers"] = mods
    client.call_tool_json("scroll_element", payload)
    print("ok")
    return 0


def cmd_action(client: McpClient, args: argparse.Namespace) -> int:
    client.call_tool_json(
        "invoke_accessibility_action",
        {"elementHandle": parse_handle(args.element), "action": args.action},
    )
    print("ok")
    return 0


def cmd_set_value(client: McpClient, args: argparse.Namespace) -> int:
    client.call_tool_json(
        "set_element_value", {"elementHandle": parse_handle(args.element), "value": args.value}
    )
    print("ok")
    return 0


def cmd_key(client: McpClient, args: argparse.Namespace) -> int:
    client.call_tool_json(
        "dispatch_key_event",
        {
            "windowHandle": resolve_window(client, args.window),
            "text": args.text,
            "eventType": args.type,
        },
    )
    print("ok")
    return 0


def cmd_events_start(client: McpClient, _args: argparse.Namespace) -> int:
    client.call_tool_json("start_event_recording")
    print("ok")
    return 0


def cmd_events_stop(client: McpClient, args: argparse.Namespace) -> int:
    data = client.call_tool_json("stop_event_recording")
    if args.format == "json":
        print_json(data)
    else:
        events = data.get("events") or []
        print(
            f"events={len(events)}  dropped={data.get('droppedCount', 0)}  "
            f"unknown={data.get('unknownEventCount', 0)}"
        )
        for ev in events:
            print(f"  seq={ev.get('sequence', 0)}  result={ev.get('result')}  event={ev.get('event')}")
    return 0


def add_modifiers(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--shift", action="store_true")
    parser.add_argument("--ctrl", action="store_true")
    parser.add_argument("--alt", action="store_true")
    parser.add_argument("--meta", action="store_true")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="CLI client for Slint's embedded MCP HTTP server.")
    parser.add_argument("--url", help="Full MCP endpoint URL (overrides --host/--port and env).")
    parser.add_argument("--host", help="MCP host (default: SLINT_MCP_HOST or 127.0.0.1).")
    parser.add_argument("--port", type=int, help="MCP port (default: SLINT_MCP_PORT or 9315).")
    parser.add_argument("--timeout", type=float, default=15.0, help="HTTP request timeout seconds.")

    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("wait", help="Wait until the MCP server responds and reports a window.")
    p.add_argument("--timeout", type=float, default=15.0)
    p.add_argument("--interval", type=float, default=0.25)
    p.set_defaults(func=cmd_wait)

    p = sub.add_parser("tools", help="List tools exposed by the server.")
    p.set_defaults(func=cmd_tools)

    p = sub.add_parser("windows", help="List open window handles.")
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_windows)

    p = sub.add_parser("window-props", help="Inspect window size, scale factor, and root handle.")
    p.add_argument("--window")
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_window_props)

    p = sub.add_parser("tree", help="Dump element tree rooted at the window or an element.")
    p.add_argument("--window")
    p.add_argument("--root")
    p.add_argument("--max-elements", type=int, default=500)
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_tree)

    p = sub.add_parser("audit", help="Scan the UI tree for debug-info, bounds, zero-size, and overlap issues.")
    p.add_argument("--window")
    p.add_argument("--max-elements", type=int, default=1000)
    p.add_argument("--limit", type=int, default=20, help="Max findings printed per category.")
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_audit)

    p = sub.add_parser("find", help="Find elements by qualified ID (Component::id).")
    p.add_argument("--id", required=True)
    p.add_argument("--window")
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_find)

    p = sub.add_parser("query", help="Query descendants using a filter pipeline.")
    p.add_argument("--window")
    p.add_argument("--root")
    p.add_argument("--id")
    p.add_argument("--type")
    p.add_argument("--type-or-base")
    p.add_argument("--role")
    p.add_argument("--label")
    p.add_argument("--direct-only", action="store_true")
    p.add_argument("--first", action="store_true")
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_query)

    p = sub.add_parser("props", help="Inspect full properties of one element handle.")
    p.add_argument("--element", required=True)
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_props)

    p = sub.add_parser("screenshot", help="Capture a PNG screenshot and write decoded bytes to --out.")
    p.add_argument("--out", required=True)
    p.add_argument("--window")
    p.set_defaults(func=cmd_screenshot)

    p = sub.add_parser("click", help="Click the center of an element.")
    p.add_argument("--element", required=True)
    p.add_argument("--double", action="store_true")
    p.add_argument("--button", choices=("Left", "Right", "Middle", "Back", "Forward", "Other"), default="Left")
    add_modifiers(p)
    p.set_defaults(func=cmd_click)

    p = sub.add_parser("hover", help="Move pointer to the center of an element without pressing.")
    p.add_argument("--element", required=True)
    add_modifiers(p)
    p.set_defaults(func=cmd_hover)

    p = sub.add_parser("move", help="Move pointer to logical window coordinates.")
    p.add_argument("--x", type=float, required=True)
    p.add_argument("--y", type=float, required=True)
    p.add_argument("--window")
    add_modifiers(p)
    p.set_defaults(func=cmd_move)

    p = sub.add_parser("drag", help="Drag from an element's center to logical window coordinates.")
    p.add_argument("--element", required=True)
    p.add_argument("--x", type=float, required=True)
    p.add_argument("--y", type=float, required=True)
    p.add_argument("--button", choices=("Left", "Right", "Middle", "Back", "Forward", "Other"), default="Left")
    add_modifiers(p)
    p.set_defaults(func=cmd_drag)

    p = sub.add_parser("scroll", help="Send a mouse wheel event over an element.")
    p.add_argument("--element", required=True)
    p.add_argument("--dx", type=float, default=0.0)
    p.add_argument("--dy", type=float, default=0.0)
    add_modifiers(p)
    p.set_defaults(func=cmd_scroll)

    p = sub.add_parser("action", help="Invoke an accessibility action on an element.")
    p.add_argument("--element", required=True)
    p.add_argument("--action", choices=("Default_", "Increment", "Decrement", "Expand"), required=True)
    p.set_defaults(func=cmd_action)

    p = sub.add_parser("set-value", help="Set the accessible value of an element (e.g. TextInput text).")
    p.add_argument("--element", required=True)
    p.add_argument("--value", required=True)
    p.set_defaults(func=cmd_set_value)

    p = sub.add_parser("key", help="Dispatch a keyboard event to a window.")
    p.add_argument("--text", required=True)
    p.add_argument("--window")
    p.add_argument("--type", choices=("PressAndRelease", "Press", "Release"), default="PressAndRelease")
    p.set_defaults(func=cmd_key)

    p = sub.add_parser("events-start", help="Start recording input and window events.")
    p.set_defaults(func=cmd_events_start)

    p = sub.add_parser("events-stop", help="Stop recording and print captured events.")
    p.add_argument("--format", choices=("text", "json"), default="text")
    p.set_defaults(func=cmd_events_stop)

    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()
    client = McpClient(resolve_url(args), timeout=args.timeout)
    try:
        return args.func(client, args)
    except McpError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
