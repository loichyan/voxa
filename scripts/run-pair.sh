#!/usr/bin/env bash
set -euo pipefail

umask 077

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PBX=0
for arg in "$@"; do
  case "$arg" in
    --pbx) PBX=1 ;;
    *)
      echo "usage: $0 [--pbx]" >&2
      exit 2
      ;;
  esac
done

if [[ -z "${IN_NIX_SHELL:-}" ]] && ! pkg-config --atleast-version=2.18 libpjproject 2>/dev/null; then
  if command -v nix >/dev/null 2>&1; then
    exec nix develop -c "$0" "$@"
  fi
fi

cargo build -p voxa-app --bin voxa
target_dir="${CARGO_TARGET_DIR:-target}"
voxa_bin="${target_dir%/}/debug/voxa"

tmp_dir="/tmp/voxa-pair-$$"
mkdir -p "$tmp_dir"

pids=()
cleanup() {
  trap - INT TERM EXIT
  if ((${#pids[@]} > 0)); then
    kill "${pids[@]}" 2>/dev/null || true
    wait "${pids[@]}" 2>/dev/null || true
  fi
  rm -rf "$tmp_dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

write_config() {
  local path="$1"
  local name="$2"
  local port="$3"
  local username="$4"
  local password="$5"

  if ((PBX)); then
    cat >"$path" <<EOF
display_name = "$name"
bind_port = $port

[account]
mode = "registrar"
domain = "127.0.0.1:5060"
username = "$username"
password = "$password"

[media]
null_audio = true
colorbar_video = true
video_enabled = true

[nat]
ice_enabled = false
EOF
  else
    cat >"$path" <<EOF
display_name = "$name"
bind_port = $port

[account]
mode = "direct"

[media]
null_audio = true
colorbar_video = true
video_enabled = true

[nat]
ice_enabled = false
EOF
  fi
}

write_config "$tmp_dir/alice.toml" "alice" 5061 "1001" "voxa1001"
write_config "$tmp_dir/bob.toml" "bob" 5062 "1002" "voxa1002"

"$voxa_bin" --config "$tmp_dir/alice.toml" &
pids+=("$!")
"$voxa_bin" --config "$tmp_dir/bob.toml" &
pids+=("$!")

wait -n "${pids[@]}"
