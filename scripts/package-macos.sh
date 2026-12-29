#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_PATH="${1:-target/release/voxa}"
DIST_DIR="${2:-dist}"

if [[ ! -f "$BIN_PATH" ]]; then
  echo "error: binary not found: $BIN_PATH" >&2
  exit 1
fi

VERSION="$(sed -nE 's/^version[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$ROOT_DIR/Cargo.toml" | head -n1)"
if [[ -z "$VERSION" ]]; then
  echo "error: failed to parse version from Cargo.toml" >&2
  exit 1
fi

mkdir -p "$DIST_DIR"
DIST_DIR="$(cd "$DIST_DIR" && pwd)"
STAGING_DIR="$(mktemp -d "${TMPDIR:-/tmp}/voxa-macos-pkg-XXXXXX")"
trap 'rm -rf "$STAGING_DIR"' EXIT

APP_DIR="$STAGING_DIR/Voxa.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
FRAMEWORKS_DIR="$CONTENTS_DIR/Frameworks"
mkdir -p "$MACOS_DIR" "$FRAMEWORKS_DIR"

cat >"$CONTENTS_DIR/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Voxa</string>
  <key>CFBundleDisplayName</key>
  <string>Voxa</string>
  <key>CFBundleIdentifier</key>
  <string>org.voxa.softphone</string>
  <key>CFBundleExecutable</key>
  <string>voxa</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSCameraUsageDescription</key>
  <string>Voxa needs camera access for 1v1 SIP video calls.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>Voxa needs microphone access for 1v1 SIP audio and video calls.</string>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Voxa needs local network access to connect to SIP peers on your local network.</string>
</dict>
</plist>
EOF

install -m 755 "$BIN_PATH" "$MACOS_DIR/voxa"

VOXA_ORIG_BIN="$BIN_PATH" python3 - "$MACOS_DIR/voxa" "$FRAMEWORKS_DIR" "${VOXA_PJSIP_DIR:-}" <<'PY'
import os
import re
import shutil
import subprocess
import sys

out_bin = os.path.abspath(sys.argv[1])
frameworks_dir = os.path.abspath(sys.argv[2])
pjsip_dir = sys.argv[3].strip()

SYSTEM_PREFIXES = ("/usr/lib/", "/System/Library/")
REQUIRED_PREFIXES = ("libpjsua", "libopus", "libvpx", "libopenh264", "libyuv")
DEP_RE = re.compile(r"^\s*(\S+)\s+\(compatibility version", re.MULTILINE)
RPATH_RE = re.compile(r"cmd LC_RPATH\s+cmdsize \d+\s+path\s+(.+?)\s+\(offset", re.MULTILINE)

base_search_dirs = []
if pjsip_dir:
    base_search_dirs.extend([
        os.path.join(pjsip_dir, "lib"),
        os.path.join(pjsip_dir, "lib", "pjproject", "third_party"),
    ])
base_search_dirs.extend(["/opt/homebrew/lib", "/usr/local/lib"])


def run(cmd, check=True):
    return subprocess.run(cmd, check=check, text=True, capture_output=True)


def get_install_id(macho):
    lines = [line.strip() for line in run(["otool", "-D", macho]).stdout.splitlines() if line.strip()]
    return lines[1] if len(lines) >= 2 else None


def get_deps(macho):
    out = run(["otool", "-L", macho]).stdout
    lines = out.splitlines()[1:]
    deps = []
    for line in lines:
        m = DEP_RE.match(line)
        if m:
            deps.append(m.group(1))
    return deps


def get_rpaths(macho):
    out = run(["otool", "-l", macho]).stdout
    return RPATH_RE.findall(out)


def is_system_dep(dep):
    return dep.startswith(SYSTEM_PREFIXES)


def resolve_dep(dep, owner_path, owner_rpaths, orig_owner_dir):
    if os.path.isabs(dep) and os.path.isfile(dep):
        return os.path.realpath(dep)

    candidates = []
    for prefix, base in (
        ("@loader_path/", orig_owner_dir),
        ("@executable_path/", os.path.dirname(out_bin)),
    ):
        if dep.startswith(prefix):
            rel = dep[len(prefix):]
            candidates.append(os.path.join(base, rel))

    if dep.startswith("@rpath/"):
        rel = dep[len("@rpath/"):]
        for rpath in owner_rpaths:
            expanded = (
                rpath.replace("@loader_path", orig_owner_dir)
                .replace("@executable_path", os.path.dirname(out_bin))
            )
            candidates.append(os.path.join(expanded, rel))
        for d in base_search_dirs:
            candidates.append(os.path.join(d, rel))
    else:
        base_name = os.path.basename(dep)
        for d in base_search_dirs:
            candidates.append(os.path.join(d, base_name))

    for cand in candidates:
        if os.path.isfile(cand):
            return os.path.realpath(cand)
    raise SystemExit(f"Failed to resolve dylib {dep} referenced by {owner_path}")


def ensure_rpath(macho, rpath):
    if rpath in get_rpaths(macho):
        return
    run(["install_name_tool", "-add_rpath", rpath, macho])


bundled = {}
orig_paths = {out_bin: os.path.abspath(os.environ.get("VOXA_ORIG_BIN", out_bin))}
queue = [out_bin]
visited = set()

while queue:
    macho = queue.pop(0)
    if macho in visited:
        continue
    visited.add(macho)

    orig_path = orig_paths[macho]
    orig_dir = os.path.dirname(orig_path)
    self_id = get_install_id(macho) if macho != out_bin else None
    rpaths = get_rpaths(macho)
    changes = []

    for dep in get_deps(macho):
        if is_system_dep(dep) or dep == self_id:
            continue
        resolved = resolve_dep(dep, orig_path, rpaths, orig_dir)
        base_name = os.path.basename(resolved)
        if base_name not in bundled:
            dest = os.path.join(frameworks_dir, base_name)
            shutil.copy2(resolved, dest)
            os.chmod(dest, 0o755)
            bundled[base_name] = dest
            orig_paths[dest] = resolved
            queue.append(dest)
        target_ref = f"@rpath/{base_name}"
        if dep != target_ref:
            changes.append((dep, target_ref))

    if macho != out_bin:
        run(["install_name_tool", "-id", f"@rpath/{os.path.basename(macho)}", macho])
    for old_ref, new_ref in changes:
        run(["install_name_tool", "-change", old_ref, new_ref, macho])

ensure_rpath(out_bin, "@executable_path/../Frameworks")
for lib_path in sorted(bundled.values()):
    ensure_rpath(lib_path, "@loader_path")

# Integrity gates.
all_machos = [out_bin, *sorted(bundled.values())]
for macho in all_machos:
    self_id = get_install_id(macho) if macho != out_bin else None
    for dep in get_deps(macho):
        if is_system_dep(dep) or dep == self_id:
            continue
        lower_name = os.path.basename(dep).lower()
        if lower_name.startswith(("libssl", "libcrypto")):
            raise SystemExit(f"Unexpected OpenSSL dependency in {macho}: {dep}")
        if not dep.startswith("@rpath/"):
            raise SystemExit(f"Non-relocated dependency in {macho}: {dep}")
        fw_path = os.path.join(frameworks_dir, dep[len("@rpath/"):])
        if not os.path.isfile(fw_path):
            raise SystemExit(f"Missing bundled framework {fw_path} for {macho}")

lib_names = sorted(bundled.keys())
for prefix in REQUIRED_PREFIXES:
    if not any(name.startswith(prefix) for name in lib_names):
        raise SystemExit(
            f"Required bundled dylib missing (prefix {prefix}); got: {lib_names}"
        )

print(f"Verified {len(lib_names)} bundled dylibs:")
for name in lib_names:
    print(f"  Contents/Frameworks/{name}")
PY

codesign --force --deep --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

# Smoke tests.
"$MACOS_DIR/voxa" --help >/dev/null
BAD_CFG="$STAGING_DIR/bad.toml"
printf 'not = [valid toml\n' >"$BAD_CFG"
set +e
"$MACOS_DIR/voxa" --config "$BAD_CFG" >/dev/null 2>&1
rc=$?
set -e
if [[ "$rc" -ne 2 ]]; then
  echo "error: expected exit code 2 for malformed config, got $rc" >&2
  exit 1
fi

ARCHIVE="$DIST_DIR/voxa-macos-arm64.zip"
rm -f "$ARCHIVE" "$ARCHIVE.sha256"
ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" "$ARCHIVE"
digest="$(shasum -a 256 "$ARCHIVE" | awk '{print $1}')"
printf '%s  %s\n' "$digest" "$(basename "$ARCHIVE")" >"$ARCHIVE.sha256"
echo "Packed $ARCHIVE ($(du -h "$ARCHIVE" | cut -f1)) sha256=$digest"
