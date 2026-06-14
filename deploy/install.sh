#!/usr/bin/env bash
#
# install.sh — build udp_multiplexer (release) and install it as a systemd
# service on THIS host.
#
# What it does:
#   1. cargo build --release   (run as the invoking user, not root)
#   2. install the binary       -> /usr/local/bin/<name>
#   3. bundle the config         -> /etc/<name>/config.toml
#   4. write a hardened unit      -> /etc/systemd/system/<name>.service
#   5. daemon-reload, enable, (re)start, and report status
#
# Idempotent: re-running upgrades the binary and restarts the service. An
# existing /etc/<name>/config.toml is preserved (a .new copy is dropped beside
# it for review) so a redeploy never clobbers host-local edits.
#
# Usage:
#   sudo ./deploy/install.sh [--config FILE] [--name NAME] [--prefix DIR]
#
#   --config FILE   config .toml to bundle (default: config.toml).
#                   Installed on the host as /etc/<name>/config.toml.
#   --name NAME     service / unit name        (default: udp_multiplexer)
#   --prefix DIR    binary install dir         (default: /usr/local/bin)
#
set -Eeuo pipefail

# --------------------------------------------------------------------------
# defaults
# --------------------------------------------------------------------------
CARGO_BIN="udp_multiplexer"          # fixed: [[bin]] name in Cargo.toml
SERVICE_NAME="udp_multiplexer"
CONFIG_SRC="config.toml"             # source config; installed AS config.toml
PREFIX="/usr/local/bin"

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd)"
REPO_DIR="$(cd -- "$SCRIPT_DIR/.." >/dev/null 2>&1 && pwd)"

# --------------------------------------------------------------------------
# pretty logging + error flags
# --------------------------------------------------------------------------
log()  { printf '\033[1;32m[install]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[install]\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[install] ERROR:\033[0m %s\n' "$*" >&2; exit 1; }

# Report the failing line on any uncaught error (set -e / pipefail / unset var).
trap 'rc=$?; printf "\033[1;31m[install] FAILED\033[0m at line %s (exit %s)\n" "${BASH_LINENO[0]}" "$rc" >&2; exit $rc' ERR

usage() { sed -n '2,32p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

# --------------------------------------------------------------------------
# args
# --------------------------------------------------------------------------
while [[ $# -gt 0 ]]; do
  case "$1" in
    --config) CONFIG_SRC="${2:?--config needs a path}"; shift 2;;
    --name)   SERVICE_NAME="${2:?--name needs a value}"; shift 2;;
    --prefix) PREFIX="${2:?--prefix needs a dir}"; shift 2;;
    -h|--help) usage; exit 0;;
    *) die "unknown argument: $1 (try --help)";;
  esac
done

# --------------------------------------------------------------------------
# preflight
# --------------------------------------------------------------------------
[[ $EUID -eq 0 ]]                  || die "must run as root: sudo $0 $*"
command -v systemctl >/dev/null    || die "systemctl not found — this installer targets systemd hosts"

# Resolve the config: accept an absolute path, a CWD-relative path, or a name
# relative to the repo root.
if   [[ -f "$CONFIG_SRC" ]]; then :
elif [[ -f "$REPO_DIR/$CONFIG_SRC" ]]; then CONFIG_SRC="$REPO_DIR/$CONFIG_SRC"
else die "config file not found: $CONFIG_SRC"
fi
log "config to bundle: $CONFIG_SRC"

# Build as the user who invoked sudo, so target/ and ~/.cargo stay user-owned
# and cargo is found on their PATH (login shell).
BUILD_USER="${SUDO_USER:-root}"
if [[ "$BUILD_USER" != "root" ]] && id "$BUILD_USER" >/dev/null 2>&1; then
  sudo -u "$BUILD_USER" -H bash -lc 'command -v cargo' >/dev/null 2>&1 \
    || die "cargo not found for user '$BUILD_USER' — install Rust for that user"
  log "building release as '$BUILD_USER' ..."
  sudo -u "$BUILD_USER" -H bash -lc "cd '$REPO_DIR' && cargo build --release" \
    || die "cargo build --release failed"
else
  command -v cargo >/dev/null || die "cargo not found on root PATH"
  warn "no SUDO_USER — building as root; cargo artifacts will be root-owned"
  ( cd "$REPO_DIR" && cargo build --release ) || die "cargo build --release failed"
fi

BIN_SRC="$REPO_DIR/target/release/$CARGO_BIN"
[[ -x "$BIN_SRC" ]] || die "expected release binary missing: $BIN_SRC"

# --------------------------------------------------------------------------
# install layout
# --------------------------------------------------------------------------
BIN_DST="$PREFIX/$SERVICE_NAME"
CONFIG_DIR="/etc/$SERVICE_NAME"
CONFIG_DST="$CONFIG_DIR/config.toml"
UNIT_DST="/etc/systemd/system/$SERVICE_NAME.service"

log "installing binary -> $BIN_DST"
install -D -m 0755 "$BIN_SRC" "$BIN_DST"

log "installing config -> $CONFIG_DST"
install -d -m 0755 "$CONFIG_DIR"
if [[ -f "$CONFIG_DST" ]]; then
  install -m 0644 "$CONFIG_SRC" "$CONFIG_DST.new"
  warn "existing config preserved; new version written to $CONFIG_DST.new"
else
  install -m 0644 "$CONFIG_SRC" "$CONFIG_DST"
fi

log "writing systemd unit -> $UNIT_DST"
cat > "$UNIT_DST" <<EOF
[Unit]
Description=UDP/HTTP priority multiplexer ($SERVICE_NAME)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=$BIN_DST --config $CONFIG_DST
Restart=on-failure
RestartSec=2

# Run under a throwaway, unprivileged system user (no leftover account).
DynamicUser=yes

# Hardening — the process only reads its config and talks UDP/TCP; it writes
# nothing to disk (logs go to the journal).
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
RestrictNamespaces=yes
LockPersonality=yes

StandardOutput=journal
StandardError=journal
SyslogIdentifier=$SERVICE_NAME

[Install]
WantedBy=multi-user.target
EOF

# --------------------------------------------------------------------------
# activate
# --------------------------------------------------------------------------
log "reloading systemd + enabling service"
systemctl daemon-reload
systemctl enable "$SERVICE_NAME.service" >/dev/null
systemctl restart "$SERVICE_NAME.service"

sleep 1
if systemctl is-active --quiet "$SERVICE_NAME.service"; then
  log "service '$SERVICE_NAME' is active ✓"
else
  warn "service '$SERVICE_NAME' is NOT active — inspect with:"
  warn "    journalctl -u $SERVICE_NAME -e --no-pager"
  warn "(a config that binds host-specific IPs will fail to start on the wrong host)"
fi

cat <<EOF

$(log "done.")
  manage:    systemctl {status|restart|stop} $SERVICE_NAME
  logs:      journalctl -u $SERVICE_NAME -f
  config:    $CONFIG_DST
  uninstall: sudo $SCRIPT_DIR/uninstall.sh --name $SERVICE_NAME
EOF
