#Requires -Version 5.1
<#
.SYNOPSIS
  Build udp_multiplexer (release) and install it as a background service on THIS
  Windows host, using a Scheduled Task that runs at startup under SYSTEM.

.DESCRIPTION
  Windows has no systemd, and the multiplexer is a plain console binary (it does
  not implement the Service Control Manager protocol), so a raw `sc.exe create`
  would be killed at start. Instead this registers a Scheduled Task that:
    * runs at boot as the SYSTEM account,
    * has no execution time limit (runs forever),
    * auto-restarts on failure.

  Idempotent: re-running upgrades the binary and re-registers the task. An
  existing config under %ProgramData% is preserved (a .new copy is left beside
  it for review).

.PARAMETER Config
  Config .toml to bundle (default: config.toml). Installed on the host as
  %ProgramData%\<name>\config.toml.

.PARAMETER Name
  Service / task name (default: udp_multiplexer).

.PARAMETER InstallDir
  Binary install directory (default: %ProgramFiles%\udp_multiplexer).

.EXAMPLE
  # From an elevated PowerShell:
  .\deploy\install.ps1
  .\deploy\install.ps1 -Config green_multiplexer.toml -Name green-mux
#>
[CmdletBinding()]
param(
  [string]$Config     = "config.toml",
  [string]$Name       = "udp_multiplexer",
  [string]$InstallDir = (Join-Path $env:ProgramFiles "udp_multiplexer")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-Log  { param([string]$m) Write-Host "[install] $m" -ForegroundColor Green }
function Write-Warn { param([string]$m) Write-Host "[install] $m" -ForegroundColor Yellow }
function Die        { param([string]$m) Write-Host "[install] ERROR: $m" -ForegroundColor Red; exit 1 }

# Report the failing statement on any uncaught error (the "error flag").
trap {
  Write-Host "[install] FAILED: $($_.Exception.Message)" -ForegroundColor Red
  if ($_.ScriptStackTrace) { Write-Host $_.ScriptStackTrace -ForegroundColor DarkGray }
  exit 1
}

$CargoBin  = "udp_multiplexer.exe"   # fixed: [[bin]] name in Cargo.toml (+ .exe)
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoDir   = Split-Path -Parent $ScriptDir

# ---- preflight ----
$principal = New-Object Security.Principal.WindowsPrincipal(
  [Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltinRole]::Administrator)) {
  Die "must run elevated — open PowerShell as Administrator"
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
  Die "cargo not found on PATH — install Rust (https://rustup.rs)"
}

# Resolve config: absolute, CWD-relative, or repo-root-relative.
if     (Test-Path -LiteralPath $Config) {
  $ConfigSrc = (Resolve-Path -LiteralPath $Config).Path
} elseif (Test-Path -LiteralPath (Join-Path $RepoDir $Config)) {
  $ConfigSrc = (Resolve-Path -LiteralPath (Join-Path $RepoDir $Config)).Path
} else {
  Die "config file not found: $Config"
}
Write-Log "config to bundle: $ConfigSrc"

# ---- build ----
Write-Log "building release ..."
Push-Location $RepoDir
try {
  cargo build --release
  if ($LASTEXITCODE -ne 0) { Die "cargo build --release failed (exit $LASTEXITCODE)" }
} finally {
  Pop-Location
}

$BinSrc = Join-Path $RepoDir "target\release\$CargoBin"
if (-not (Test-Path -LiteralPath $BinSrc)) { Die "expected release binary missing: $BinSrc" }

# ---- install layout ----
$BinDst    = Join-Path $InstallDir "$Name.exe"
$ConfigDir = Join-Path $env:ProgramData $Name
$ConfigDst = Join-Path $ConfigDir "config.toml"

Write-Log "installing binary -> $BinDst"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -LiteralPath $BinSrc -Destination $BinDst -Force

Write-Log "installing config -> $ConfigDst"
New-Item -ItemType Directory -Force -Path $ConfigDir | Out-Null
if (Test-Path -LiteralPath $ConfigDst) {
  Copy-Item -LiteralPath $ConfigSrc -Destination "$ConfigDst.new" -Force
  Write-Warn "existing config preserved; new version written to $ConfigDst.new"
} else {
  Copy-Item -LiteralPath $ConfigSrc -Destination $ConfigDst -Force
}

# ---- register the scheduled task (the "service") ----
Write-Log "registering scheduled task '$Name' (at startup, as SYSTEM, auto-restart)"
$action  = New-ScheduledTaskAction  -Execute $BinDst -Argument "--config `"$ConfigDst`""
$trigger = New-ScheduledTaskTrigger -AtStartup
$prin    = New-ScheduledTaskPrincipal -UserId "SYSTEM" -LogonType ServiceAccount -RunLevel Highest
$set     = New-ScheduledTaskSettingsSet `
             -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable `
             -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
             -ExecutionTimeLimit (New-TimeSpan -Seconds 0)   # 0 = run forever

if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) {
  Unregister-ScheduledTask -TaskName $Name -Confirm:$false
}
Register-ScheduledTask -TaskName $Name -Action $action -Trigger $trigger `
  -Principal $prin -Settings $set `
  -Description "UDP/HTTP priority multiplexer ($Name)" | Out-Null

Start-ScheduledTask -TaskName $Name
Start-Sleep -Seconds 1
$state = (Get-ScheduledTask -TaskName $Name).State
if ($state -eq 'Running') {
  Write-Log "task '$Name' is Running"
} else {
  Write-Warn "task '$Name' state is '$state' — check Task Scheduler / Event Viewer"
  Write-Warn "(a config that binds host-specific IPs only starts on a host that owns them)"
}

Write-Host ""
Write-Log "done."
Write-Host "  manage:    Get-ScheduledTask -TaskName $Name | Get-ScheduledTaskInfo"
Write-Host "  restart:   Stop-ScheduledTask -TaskName $Name ; Start-ScheduledTask -TaskName $Name"
Write-Host "  config:    $ConfigDst"
Write-Host "  uninstall: .\deploy\uninstall.ps1 -Name $Name"
