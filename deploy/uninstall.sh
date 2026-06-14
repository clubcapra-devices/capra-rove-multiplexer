#!/usr/bin/env bash
#
# uninstall.sh — stop and remove a udp_multiplexer systemd service installed by
# install.sh. Safe to run repeatedly; missing pieces are skipped, not fatal.
#
# Usage:
#   sudo ./deploy/uninstall.sh [--name NAME] [--prefix DIR] [--purge]
#
#   --name NAME     service / unit name        (default: udp_multiplexer)
#   --prefix DIR    binary install dir         (default: /usr/local/bin)
#   --purge         also delete /etc/<name>/ (config). Without it, config is kept.
#
set -Eeuo pipefail

SERVICE_NAME="udp_multiplexer"
PREFIX="/usr/local/bin"
PURGE=0

log()  { printf '\033[1;32m[uninstall]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[uninstall]\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[uninstall] ERROR:\033[0m %s\n' "$*" >&2; exit 1; }

trap 'rc=$?; printf "\033[1;31m[uninstall] FAILED\033[0m at line %s (exit %s)\n" "${BASH_LINENO[0]}" "$rc" >&2; exit $rc' ERR

usage() { sed -n '2,13p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --name)   SERVICE_NAME="${2:?--name needs a value}"; shift 2;;
    --prefix) PREFIX="${2:?--prefix needs a dir}"; shift 2;;
    --purge)  PURGE=1; shift;;
    -h|--help) usage; exit 0;;
    *) die "unknown argument: $1 (try --help)";;
  esac
done

[[ $EUID -eq 0 ]]               || die "must run as root: sudo $0 $*"
command -v systemctl >/dev/null || die "systemctl not found"

UNIT_DST="/etc/systemd/system/$SERVICE_NAME.service"
BIN_DST="$PREFIX/$SERVICE_NAME"
CONFIG_DIR="/etc/$SERVICE_NAME"

# Stop + disable (ignore "not loaded"/"not found" — those mean already gone).
if systemctl list-unit-files "$SERVICE_NAME.service" >/dev/null 2>&1 \
   && systemctl is-enabled --quiet "$SERVICE_NAME.service" 2>/dev/null; then
  log "disabling $SERVICE_NAME"
  systemctl disable "$SERVICE_NAME.service" >/dev/null 2>&1 || true
fi
log "stopping $SERVICE_NAME (if running)"
systemctl stop "$SERVICE_NAME.service" 2>/dev/null || true

if [[ -f "$UNIT_DST" ]]; then
  log "removing unit $UNIT_DST"
  rm -f "$UNIT_DST"
else
  warn "no unit at $UNIT_DST"
fi

systemctl daemon-reload
systemctl reset-failed "$SERVICE_NAME.service" 2>/dev/null || true

if [[ -e "$BIN_DST" ]]; then
  log "removing binary $BIN_DST"
  rm -f "$BIN_DST"
else
  warn "no binary at $BIN_DST"
fi

if [[ $PURGE -eq 1 ]]; then
  if [[ -d "$CONFIG_DIR" ]]; then
    log "purging config dir $CONFIG_DIR"
    rm -rf "$CONFIG_DIR"
  fi
else
  [[ -d "$CONFIG_DIR" ]] && warn "config kept at $CONFIG_DIR (use --purge to remove)"
fi

log "done — $SERVICE_NAME removed."
