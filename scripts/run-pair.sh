#!/usr/bin/env bash
set -euo pipefail

umask 077

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PBX=0
PBX_DOMAIN="${VOXA_PBX_DOMAIN:-127.0.0.1:5060}"
ALICE_USER="${VOXA_ALICE_USER:-1001}"
ALICE_PASS="${VOXA_ALICE_PASS:-voxa1001}"
BOB_USER="${VOXA_BOB_USER:-1002}"
BOB_PASS="${VOXA_BOB_PASS:-voxa1002}"
REG_CRED_CLI=0

usage() {
  cat <<'EOF'
usage: run-pair.sh [--pbx] [--domain HOST[:PORT]] [--alice-user USER] [--alice-pass PASS] [--bob-user USER] [--bob-pass PASS]

Options:
  --pbx                 Run in registrar mode against a SIP server (default domain: 127.0.0.1:5060)
  --domain HOST[:PORT]  Registrar server domain/IP (implies --pbx; env: VOXA_PBX_DOMAIN)
  --alice-user USER     Registrar username for alice (default: 1001; env: VOXA_ALICE_USER)
  --alice-pass PASS     Registrar password for alice (default: voxa1001; env: VOXA_ALICE_PASS)
  --bob-user USER       Registrar username for bob (default: 1002; env: VOXA_BOB_USER)
  --bob-pass PASS       Registrar password for bob (default: voxa1002; env: VOXA_BOB_PASS)
  -h, --help            Show this help message
EOF
}

fail_usage() {
  echo "error: $1" >&2
  usage >&2
  exit 2
}

require_value() {
  local opt="$1"
  local val="$2"
  if [[ -z "$val" ]]; then
    fail_usage "option '$opt' requires a non-empty value"
  fi
}

while (($# > 0)); do
  case "$1" in
    --pbx)
      PBX=1
      shift
      ;;
    --domain)
      (($# >= 2)) || fail_usage "option '--domain' requires a value"
      require_value "--domain" "$2"
      PBX=1
      PBX_DOMAIN="$2"
      shift 2
      ;;
    --domain=*)
      val="${1#*=}"
      require_value "--domain" "$val"
      PBX=1
      PBX_DOMAIN="$val"
      shift
      ;;
    --alice-user)
      (($# >= 2)) || fail_usage "option '--alice-user' requires a value"
      require_value "--alice-user" "$2"
      ALICE_USER="$2"
      REG_CRED_CLI=1
      shift 2
      ;;
    --alice-user=*)
      val="${1#*=}"
      require_value "--alice-user" "$val"
      ALICE_USER="$val"
      REG_CRED_CLI=1
      shift
      ;;
    --alice-pass)
      (($# >= 2)) || fail_usage "option '--alice-pass' requires a value"
      require_value "--alice-pass" "$2"
      ALICE_PASS="$2"
      REG_CRED_CLI=1
      shift 2
      ;;
    --alice-pass=*)
      val="${1#*=}"
      require_value "--alice-pass" "$val"
      ALICE_PASS="$val"
      REG_CRED_CLI=1
      shift
      ;;
    --bob-user)
      (($# >= 2)) || fail_usage "option '--bob-user' requires a value"
      require_value "--bob-user" "$2"
      BOB_USER="$2"
      REG_CRED_CLI=1
      shift 2
      ;;
    --bob-user=*)
      val="${1#*=}"
      require_value "--bob-user" "$val"
      BOB_USER="$val"
      REG_CRED_CLI=1
      shift
      ;;
    --bob-pass)
      (($# >= 2)) || fail_usage "option '--bob-pass' requires a value"
      require_value "--bob-pass" "$2"
      BOB_PASS="$2"
      REG_CRED_CLI=1
      shift 2
      ;;
    --bob-pass=*)
      val="${1#*=}"
      require_value "--bob-pass" "$val"
      BOB_PASS="$val"
      REG_CRED_CLI=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      fail_usage "unknown option '$1'"
      ;;
  esac
done

if ((REG_CRED_CLI && !PBX)); then
  fail_usage "registrar credential flags require --pbx or --domain"
fi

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

toml_escape() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  printf '%s' "$s"
}

write_config() {
  local path="$1"
  local name="$2"
  local port="$3"
  local username="$4"
  local password="$5"
  local esc_name esc_domain esc_user esc_pass
  esc_name="$(toml_escape "$name")"

  if ((PBX)); then
    esc_domain="$(toml_escape "$PBX_DOMAIN")"
    esc_user="$(toml_escape "$username")"
    esc_pass="$(toml_escape "$password")"
    cat >"$path" <<EOF
display_name = "$esc_name"
bind_port = $port

[account]
mode = "registrar"
domain = "$esc_domain"
username = "$esc_user"
password = "$esc_pass"

[media]
null_audio = true
colorbar_video = true
video_enabled = true

[nat]
ice_enabled = false
EOF
  else
    cat >"$path" <<EOF
display_name = "$esc_name"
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

detect_local_ip() {
  local ip=""
  if command -v ip >/dev/null 2>&1; then
    ip="$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for (i=1;i<=NF;i++) if ($i=="src") {print $(i+1); exit}}' || true)"
  fi
  if [[ -z "$ip" ]] && command -v hostname >/dev/null 2>&1; then
    ip="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
  fi
  printf '%s' "${ip:-127.0.0.1}"
}

write_contacts() {
  local path="$1"
  local peer_uri="$2"
  local peer_name="$3"
  local esc_uri esc_name
  esc_uri="$(toml_escape "$peer_uri")"
  esc_name="$(toml_escape "$peer_name")"
  cat >"$path" <<EOF
[[contacts]]
uri = "$esc_uri"
name = "$esc_name"
EOF
}

write_config "$tmp_dir/alice.toml" "alice" 5061 "$ALICE_USER" "$ALICE_PASS"
write_config "$tmp_dir/bob.toml" "bob" 5062 "$BOB_USER" "$BOB_PASS"

if ((PBX)); then
  write_contacts "$tmp_dir/alice.contacts.toml" "sip:${BOB_USER}@${PBX_DOMAIN}" "bob"
  write_contacts "$tmp_dir/bob.contacts.toml" "sip:${ALICE_USER}@${PBX_DOMAIN}" "alice"
else
  local_ip="$(detect_local_ip)"
  write_contacts "$tmp_dir/alice.contacts.toml" "sip:${local_ip}:5062" "bob"
  write_contacts "$tmp_dir/bob.contacts.toml" "sip:${local_ip}:5061" "alice"
fi

"$voxa_bin" --config "$tmp_dir/alice.toml" &
pids+=("$!")
"$voxa_bin" --config "$tmp_dir/bob.toml" &
pids+=("$!")

wait -n "${pids[@]}"
