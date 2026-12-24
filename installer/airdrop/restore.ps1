# FreeDrop - restore Windows Wi-Fi (docs/AIRDROP.md section 7).
#
#   restore.ps1 [-DryRun]
#
# Whatever state FreeDrop's AirDrop component left the Wi-Fi card in:
#   1. stops the FreeDropAirDrop service and sets it to start by hand, so
#      it cannot take the card again;
#   2. gives every card on a FreeDrop driver back to its own driver;
#   3. removes a leftover awdl0 interface;
#   4. puts back the Wi-Fi profiles saved before the card was taken, and
#      makes sure WLAN AutoConfig runs.
# It keeps the driver package and the certificate, so AirDrop can be turned
# on again; uninstalling the component removes those.
#
# Needs nothing of FreeDrop but common.ps1 beside it: it runs from the
# Start menu shortcut (restore.cmd), from a copy of the two files anywhere,
# with the install folder gone, or in Safe Mode, as administrator. Log: %ProgramData%\FreeDrop\airdrop\restore.log.
[CmdletBinding()]
param([switch]$DryRun)

$common = Join-Path $PSScriptRoot 'common.ps1'
if (Test-Path $common) {
  . $common
} else {
  throw "common.ps1 must sit beside restore.ps1 ($PSScriptRoot)"
}
$script:Dry = [bool]$DryRun
Start-Log 'restore'
Confirm-Administrator

$service = Get-Service $script:ServiceName -ErrorAction SilentlyContinue
if ($service) {
  Invoke-BestEffort "Stop $script:ServiceName and set it to start by hand" {
    Stop-Service $script:ServiceName -Force -ErrorAction SilentlyContinue
    Set-Service $script:ServiceName -StartupType Manual
  }
} else {
  Write-Note "$script:ServiceName is not installed."
}

Restore-Cards
Write-Note $(if ($script:Dry) { 'Dry run: nothing was changed.' } else { 'Done. If Wi-Fi does not come back, restart the computer once.' })
