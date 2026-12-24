# Stages everything install.ps1 takes as -Source:
#
#   <Out>\freedrop-airdropd.exe     the service (GPL-3.0-only, this repository)
#   <Out>\wintun.dll                WireGuard's Wintun (prebuilt, see NOTICE)
#   <Out>\radios\                   radio programs, firmware, licences (GPL-2.0-only)
#   <Out>\driver\regproxy\          register proxy DLL, INF, catalog (MIT)
#   <Out>\driver\winusb\            WinUSB INF, catalog (MIT)
#   <Out>\install.ps1 ... restore.cmd
#
# Catalogs are made with Inf2Cat, unsigned: install.ps1 signs them on the
# user's computer. For CI or a build machine (radios\build.ps1 downloads
# toolchains); installs nothing.
[CmdletBinding()]
param(
  [string]$Out = (Join-Path $PSScriptRoot 'stage'),
  [string]$Work = (Join-Path $PSScriptRoot '..\..\radios\work'),
  [string[]]$Only = @()
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

if (Test-Path $Out) { Remove-Item -LiteralPath $Out -Recurse -Force }
New-Item -ItemType Directory -Force $Out | Out-Null

Write-Host '== freedrop-airdropd'
cargo build --release -p freedrop-airdropd --manifest-path (Join-Path $repo 'Cargo.toml')
if ($LASTEXITCODE) { throw 'cargo build failed' }
Copy-Item (Join-Path $repo 'target\release\freedrop-airdropd.exe') $Out

& (Join-Path $repo 'radios\build.ps1') -Out $Out -Work $Work -Only $Only

# Wintun: the copy the upstream build fetched for its own AWDL daemon.
$wintun = Get-ChildItem $Work -Recurse -Filter 'wintun.dll' -ErrorAction SilentlyContinue |
  Where-Object { $_.FullName -match '\\amd64\\|\\deps\\wintun\\' } | Select-Object -First 1
if (-not $wintun) { throw 'wintun.dll was not fetched' }
Copy-Item $wintun.FullName $Out

# Catalogs.
$inf2cat = @(
  Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Recurse -Filter 'Inf2Cat.exe' -ErrorAction SilentlyContinue
  Get-ChildItem $Work -Recurse -Filter 'Inf2Cat.exe' -ErrorAction SilentlyContinue
) | Where-Object { $_.FullName -match '\\x86\\' } | Select-Object -First 1
if (-not $inf2cat) { throw 'Inf2Cat.exe not found (Windows Driver Kit)' }
foreach ($dir in Get-ChildItem (Join-Path $Out 'driver') -Directory) {
  & $inf2cat.FullName "/driver:$($dir.FullName)" '/os:10_VB_X64' '/uselocaltime'
  if ($LASTEXITCODE) { throw "Inf2Cat failed for $($dir.Name)" }
}

Copy-Item (Join-Path $PSScriptRoot '*.ps1') $Out -Exclude 'stage.ps1'
Copy-Item (Join-Path $PSScriptRoot 'restore.cmd') $Out
Get-ChildItem $Out -Recurse -File | Measure-Object -Property Length -Sum |
  ForEach-Object { Write-Host ("staged {0} files, {1:N1} MB in {2}" -f $_.Count, ($_.Sum / 1MB), $Out) }
