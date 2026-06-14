# Deploy `udp_multiplexer` as a service

Builds the release binary, bundles a config, and registers a background service
**on the host that runs the script**.

By default the bundled config is **`config.toml`**; pass a different `.toml` to
override. Either way it lands on the host as `config.toml`.

| Host | Script | Service mechanism |
|------|--------|-------------------|
| **Fedora** / **Ubuntu** (any systemd Linux) | `install.sh` / `uninstall.sh` | systemd unit, `DynamicUser` + hardening |
| **Windows** 10/11, Server | `install.ps1` / `uninstall.ps1` | Scheduled Task at startup, as `SYSTEM`, auto-restart |

`.proto` files are compiled **into** the binary, so nothing but the binary and a
config is deployed.

---

## Linux — Fedora & Ubuntu

Both use systemd, so one script covers them. Requires `sudo` and `cargo`.

```bash
sudo ./deploy/install.sh                              # bundles config.toml
sudo ./deploy/install.sh --config green_multiplexer.toml
sudo ./deploy/install.sh --name green-mux            # custom service name
```

Layout:

| Artifact | Path |
|----------|------|
| binary | `/usr/local/bin/<name>` (override with `--prefix`) |
| config | `/etc/<name>/config.toml` |
| unit   | `/etc/systemd/system/<name>.service` |

Manage / remove:

```bash
systemctl status  udp_multiplexer
journalctl -u udp_multiplexer -f

sudo ./deploy/uninstall.sh            # keep config
sudo ./deploy/uninstall.sh --purge    # also delete /etc/<name>/
```

The service runs under `DynamicUser=yes` (throwaway unprivileged account) with
`ProtectSystem=strict` and namespace hardening; it writes nothing to disk — logs
go to the journal.

---

## Windows

Windows has no systemd, and the multiplexer is a plain console binary (it does
not speak the Service Control Manager protocol), so it is registered as a
**Scheduled Task** that starts at boot under `SYSTEM` and auto-restarts on
failure. Requires an **elevated** PowerShell and `cargo` on `PATH`.

```powershell
# Run PowerShell as Administrator, from the repo root:
.\deploy\install.ps1                                  # bundles config.toml
.\deploy\install.ps1 -Config green_multiplexer.toml
.\deploy\install.ps1 -Name green-mux                  # custom task name
```

Layout:

| Artifact | Path |
|----------|------|
| binary | `%ProgramFiles%\udp_multiplexer\<name>.exe` (override with `-InstallDir`) |
| config | `%ProgramData%\<name>\config.toml` |
| service | Scheduled Task `<name>` |

Manage / remove:

```powershell
Get-ScheduledTask -TaskName udp_multiplexer | Get-ScheduledTaskInfo
Stop-ScheduledTask  -TaskName udp_multiplexer ; Start-ScheduledTask -TaskName udp_multiplexer

.\deploy\uninstall.ps1            # keep config
.\deploy\uninstall.ps1 -Purge     # also delete %ProgramData%\<name>\
```

> If script execution is blocked, launch with:
> `powershell -ExecutionPolicy Bypass -File .\deploy\install.ps1`

---

## Notes (all platforms)

- Both installers are **idempotent**: re-running upgrades the binary and
  restarts the service. An existing host config is **preserved** — the new one
  is written next to it as `config.toml.new` for review.
- All scripts use strict error handling and report the failing line/statement on
  any error (`set -Eeuo pipefail` on Linux; `Set-StrictMode` + `$ErrorAction
  Stop` + `trap` on Windows).
- The build runs as the invoking (non-root) user on Linux so cargo artifacts
  stay user-owned.
- A config that binds host-specific IPs (e.g. `green_multiplexer.toml` →
  `192.168.2.4`) only starts on a host that actually owns those addresses;
  elsewhere the service fails fast and the installer points you at the logs.
