#!/usr/bin/env python3
"""Bundle Voxa with non-system shared libraries and verify Linux portability."""

import hashlib
import os
import re
import subprocess
import sys

EXCLUDE_PREFIXES = (
    "linux-vdso.so.",
    "ld-linux-x86-64.so.",
    "libc.so.",
    "libm.so.",
    "libdl.so.",
    "librt.so.",
    "libpthread.so.",
    "libresolv.so.",
    "libutil.so.",
    "libnsl.so.",
    "libgcc_s.so.",
    "libstdc++.so.",
    "libasound.so.",
    "libfontconfig.so.",
    "libuuid.so.",
    "libGL.so.",
    "libEGL.so.",
    "libGLX.so.",
    "libGLdispatch.so.",
    "libX11.so.",
    "libwayland-",
    "libxkbcommon.so.",
    "libvulkan.so.",
)

REQUIRED_PREFIXES = (
    "libopenh264.so.",
    "libvpx.so.",
    "libopus.so.",
    "libv4l2.so.",
    "libpj",
)

NEEDED_RE = re.compile(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]")
LDD_RE = re.compile(r"^\s*(\S+)\s+=>\s+(\S+)", re.MULTILINE)
INTERP_RE = re.compile(r"\[Requesting program interpreter:\s+([^\]]+)\]")
GLIBC_RE = re.compile(r"\bGLIBC_(\d+\.\d+(?:\.\d+)?)")
GLIBCXX_RE = re.compile(r"\bGLIBCXX_(\d+\.\d+(?:\.\d+)?)")


def parse_args(argv):
    opts = {
        "binary": "/opt/voxa-stage/voxa",
        "out_dir": "/out",
        "work_dir": "/opt/voxa-dist",
    }
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg in ("--binary", "--out-dir", "--work-dir"):
            if i + 1 >= len(argv):
                raise SystemExit(f"missing value for {arg}")
            opts[arg[2:].replace("-", "_")] = argv[i + 1]
            i += 2
        elif arg in ("-h", "--help"):
            print(
                "usage: package-linux.py "
                "[--binary PATH] [--out-dir DIR] [--work-dir DIR]"
            )
            raise SystemExit(0)
        else:
            raise SystemExit(f"unknown argument: {arg}")
    return opts


def is_excluded(soname):
    return soname.startswith(EXCLUDE_PREFIXES)


def ver_tuple(v):
    return tuple(int(p) for p in v.split("."))


def run(cmd, check=True):
    return subprocess.run(cmd, check=check, text=True, capture_output=True)


def get_needed(elf):
    return NEEDED_RE.findall(run(["readelf", "-d", elf]).stdout)


def get_ldd_map(elf):
    out = run(["ldd", elf]).stdout
    mapping = {}
    for line in out.splitlines():
        m = LDD_RE.match(line)
        if not m:
            continue
        soname, target = m.group(1), m.group(2)
        if target == "not":
            raise SystemExit(f"Unresolved dependency for {elf}: {line.strip()}")
        mapping[soname] = target
    return mapping


def main():
    opts = parse_args(sys.argv[1:])
    src_bin = os.path.abspath(opts["binary"])
    dist_parent = os.path.abspath(opts["work_dir"])
    out_dir = os.path.abspath(opts["out_dir"])

    dist_root = os.path.join(dist_parent, "voxa")
    out_bin = os.path.join(dist_root, "voxa")
    out_lib = os.path.join(dist_root, "lib")
    archive = os.path.join(out_dir, "voxa-linux-x86_64.tar.gz")
    sha_file = os.path.join(out_dir, "voxa-linux-x86_64.tar.gz.sha256")

    if not os.path.isfile(src_bin):
        raise SystemExit(f"Binary not found: {src_bin}")

    run(["rm", "-rf", dist_root])
    os.makedirs(out_lib, exist_ok=True)
    os.makedirs(out_dir, exist_ok=True)

    run(["install", "-m755", src_bin, out_bin])
    run(["strip", "--strip-unneeded", out_bin])

    bundled = {}
    queue = [out_bin]
    visited_elfs = set()

    while queue:
        elf = queue.pop(0)
        if elf in visited_elfs:
            continue
        visited_elfs.add(elf)

        ldd_map = get_ldd_map(elf)
        for soname in get_needed(elf):
            if is_excluded(soname) or soname in bundled:
                continue
            resolved = ldd_map.get(soname)
            if not resolved:
                raise SystemExit(f"Failed to resolve DT_NEEDED {soname} for {elf}")
            dest = os.path.join(out_lib, soname)
            run(["install", "-m755", os.path.realpath(resolved), dest])
            bundled[soname] = dest
            queue.append(dest)

    run(["patchelf", "--set-rpath", "$ORIGIN/lib", out_bin])
    lib_files = [os.path.join(out_lib, name) for name in sorted(os.listdir(out_lib))]
    for lib in lib_files:
        run(["patchelf", "--set-rpath", "$ORIGIN", lib])
        strip_res = run(["strip", "--strip-unneeded", lib], check=False)
        if strip_res.returncode != 0:
            print(f"strip skipped for {os.path.basename(lib)}: {strip_res.stderr.strip()}")

    # Gate 1: PT_INTERP check.
    interp_out = run(["readelf", "-l", out_bin]).stdout
    m_interp = INTERP_RE.search(interp_out)
    if not m_interp or m_interp.group(1) != "/lib64/ld-linux-x86-64.so.2":
        raise SystemExit(f"Unexpected PT_INTERP: {m_interp.group(1) if m_interp else None}")

    # Gate 2: ldd resolution and no OpenSSL.
    final_ldd = run(["ldd", out_bin]).stdout
    if "not found" in final_ldd:
        raise SystemExit(f"Missing libraries in final ldd:\n{final_ldd}")
    final_map = get_ldd_map(out_bin)
    for soname, target in final_map.items():
        if soname.startswith(("libssl.so.", "libcrypto.so.")):
            raise SystemExit(f"Unexpected OpenSSL dependency: {soname} => {target}")
    for soname in sorted(bundled):
        expected = os.path.join(out_lib, soname)
        actual = final_map.get(soname)
        if actual != expected:
            raise SystemExit(f"Bundled lib {soname} resolved to {actual}, expected {expected}")

    # Gate 3: symbol version ceiling (Ubuntu 22.04 baseline).
    max_glibc = (0, 0)
    max_glibcxx = (0, 0)
    for elf in [out_bin, *lib_files]:
        syms = run(["readelf", "-sW", elf]).stdout
        for v in GLIBC_RE.findall(syms):
            vt = ver_tuple(v)
            if vt > max_glibc:
                max_glibc = vt
        for v in GLIBCXX_RE.findall(syms):
            vt = ver_tuple(v)
            if vt > max_glibcxx:
                max_glibcxx = vt

    if max_glibc > (2, 35):
        raise SystemExit(f"GLIBC version too high: {'.'.join(map(str, max_glibc))} > 2.35")
    if max_glibcxx > (3, 4, 30):
        raise SystemExit(f"GLIBCXX version too high: {'.'.join(map(str, max_glibcxx))} > 3.4.30")

    # Gate 4: required PJSIP and codec libraries present.
    lib_names = sorted(bundled.keys())
    for prefix in REQUIRED_PREFIXES:
        if not any(name.startswith(prefix) for name in lib_names):
            raise SystemExit(
                f"Required bundled library missing (prefix {prefix}); got: {lib_names}"
            )

    print(
        f"Verified {len(lib_names)} bundled libraries; "
        f"max GLIBC={'.'.join(map(str, max_glibc))}, "
        f"max GLIBCXX={'.'.join(map(str, max_glibcxx))}"
    )
    for name in lib_names:
        print(f"  lib/{name}")

    run(["tar", "-C", dist_parent, "-czf", archive, "voxa"])
    with open(archive, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    with open(sha_file, "w", encoding="utf-8") as f:
        f.write(f"{digest}  {os.path.basename(archive)}\n")
    print(f"Packed {archive} ({os.path.getsize(archive)} bytes) sha256={digest}")


if __name__ == "__main__":
    main()
