#Requires -Version 5.1
<#
.SYNOPSIS
  Stop and remove a udp_multiplexer Scheduled-Task service installed by
  install.ps1. Safe to run repeatedly; missing pieces are skipped.

.PARAMETER Name
  Service / task name (default: udp_multiplexer).

.PARAMETER InstallDir
  Binary install directory (default: %ProgramFiles%\udp_multiplexer).

.PARAMETER Purge
  Also delete %ProgramData%\<name>\ (the config). Without it, config is kept.

.EXAMPLE
  .\deploy\uninstall.ps1
  .\deploy\uninstall.ps1 -Name green-mux -Purge
#>
[CmdletBinding()]
param(
  [string]$Name       = "udp_multiplexer",
  [string]$InstallDir = (Join-Path $env:ProgramFiles "udp_multiplexer"),
  [switch]$Purge
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-Log  { param([string]$m) Write-Host "[uninstall] $m" -ForegroundColor Green }
function Write-Warn { param([string]$m) Write-Host "[uninstall] $m" -ForegroundColor Yellow }
function Die        { param([string]$m) Write-Host "[uninstall] ERROR: $m" -ForegroundColor Red; exit 1 }

trap {
  Write-Host "[uninstall] FAILED: $($_.Exception.Message)" -ForegroundColor Red
  if ($_.ScriptStackTrace) { Write-Host $_.ScriptStackTrace -ForegroundColor DarkGray }
  exit 1
}

$principal = New-Object Security.Principal.WindowsPrincipal(
  [Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltinRole]::Administrator)) {
  Die "must run elevated — open PowerShell as Administrator"
}

$BinDst    = Join-Path $InstallDir "$Name.exe"
$ConfigDir = Join-Path $env:ProgramData $Name

if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) {
  Write-Log "stopping + removing scheduled task '$Name'"
  Stop-ScheduledTask       -TaskName $Name -ErrorAction SilentlyContinue
  Unregister-ScheduledTask -TaskName $Name -Confirm:$false
} else {
  Write-Warn "no scheduled task named '$Name'"
}

if (Test-Path -LiteralPath $BinDst) {
  Write-Log "removing binary $BinDst"
  Remove-Item -LiteralPath $BinDst -Force
  # Drop the install dir if we left it empty.
  if (-not (Get-ChildItem -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue)) {
    Remove-Item -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue
  }
} else {
  Write-Warn "no binary at $BinDst"
}

if ($Purge) {
  if (Test-Path -LiteralPath $ConfigDir) {
    Write-Log "purging config dir $ConfigDir"
    Remove-Item -Recurse -Force -LiteralPath $ConfigDir
  }
} elseif (Test-Path -LiteralPath $ConfigDir) {
  Write-Warn "config kept at $ConfigDir (use -Purge to remove)"
}

Write-Log "done — $Name removed."
