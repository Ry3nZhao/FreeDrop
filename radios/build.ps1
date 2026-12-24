# Builds the AirDrop radio programs (GPL-2.0-only) and the register proxy
# (MIT) from the upstream commit pinned in manifest.json, and stages them
# with their firmware, licences and a record of their sources:
#
#   <Out>\radios\freedrop-radio-*.exe     the radio programs
#   <Out>\radios\firmware\                the firmware they load (linux-firmware)
#   <Out>\radios\licenses\                GPL-2.0, firmware licences
#   <Out>\radios\SOURCES.txt              where the corresponding source is
#   <Out>\driver\regproxy\freedrop_regproxy.dll (+ our INF, unsigned)
#   <Out>\driver\winusb\freedrop_winusb.inf
#
# Runs the upstream's own fetch and build scripts in a clone of its own,
# which download toolchains (WDK, MinGW) and firmware: meant for CI or a
# build machine, not a computer whose Wi-Fi you use. Nothing is installed,
# signed or bound to any device here.
[CmdletBinding()]
param(
  [string]$Out = (Join-Path $PSScriptRoot 'out'),
  [string]$Work = (Join-Path $PSScriptRoot 'work'),
  # Build only these backends (iwx, iwm, rtl, rtw89, mt7925, mt792x).
  [string[]]$Only = @(),
  [switch]$SkipRegproxy
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

$manifest = Get-Content -Raw (Join-Path $PSScriptRoot 'manifest.json') | ConvertFrom-Json
$up = $manifest.upstream
$src = Join-Path $Work $up.name

if (-not (Test-Path (Join-Path $src '.git'))) {
  New-Item -ItemType Directory -Force $Work | Out-Null
  git clone --quiet --no-checkout $up.repo $src
  if ($LASTEXITCODE) { throw "clone $($up.repo) failed" }
}
git -C $src fetch --quiet origin $up.commit
if ($LASTEXITCODE) { throw "fetch $($up.commit) failed" }
git -C $src checkout --quiet --force $up.commit
if ($LASTEXITCODE) { throw "checkout $($up.commit) failed" }
$head = (git -C $src rev-parse HEAD).Trim()
if ($head -ne $up.commit) { throw "expected $($up.commit), have $head" }

Write-Host "== $($up.name) @ $($up.commit.Substring(0, 12)): dependencies"
& (Join-Path $src $manifest.deps)

$radios = Join-Path $Out 'radios'
foreach ($dir in $radios, "$radios\firmware", "$radios\licenses") {
  New-Item -ItemType Directory -Force $dir | Out-Null
}

$built = @()
foreach ($p in $manifest.programs) {
  if ($Only.Count -and $Only -notcontains $p.backend) { continue }
  Write-Host "== $($p.backend): $($p.script)"
  & (Join-Path $src $p.script) | Out-Host
  $exe = Join-Path $src $p.output
  if (-not (Test-Path $exe)) { throw "$($p.backend): $($p.output) was not built" }
  Copy-Item $exe (Join-Path $radios $p.name) -Force
  if ($p.firmware) {
    $fw = Join-Path $src $p.firmware
    if (Test-Path $fw) { Copy-Item "$fw\*" "$radios\firmware\" -Recurse -Force }
  }
  $built += $p
}

# Licences: the programs' own, and those of every firmware file fetched.
Copy-Item (Join-Path $PSScriptRoot 'LICENSE') "$radios\licenses\GPL-2.0.txt" -Force
Get-ChildItem (Join-Path $src 'third_party') -Recurse -File -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -like 'LICENCE.*' -or $_.Name -like 'LICENSE.*' -or $_.Name -eq 'WHENCE' } |
  ForEach-Object { Copy-Item $_.FullName "$radios\licenses\" -Force }
Get-ChildItem $src -Recurse -File -Filter 'LICENSE.mt76' -ErrorAction SilentlyContinue |
  Select-Object -First 1 | ForEach-Object { Copy-Item $_.FullName "$radios\licenses\" -Force }

# GPL-2.0 section 3: say exactly where the corresponding source is.
$lines = @(
  'FreeDrop AirDrop radio programs',
  '',
  'These programs are licensed under the GNU General Public License,',
  'version 2 only (licenses\GPL-2.0.txt). They are separate programs: FreeDrop',
  'starts them and exchanges 802.11 frames with them over a named pipe',
  '(radio_link). They are not linked with FreeDrop.',
  '',
  "Corresponding source: $($up.repo) at commit $($up.commit),",
  'built with FreeDrop''s radios\build.ps1 (https://github.com/Ry3nZhao/FreeDrop),',
  'which only renames the outputs:',
  ''
)
foreach ($p in $built) { $lines += "  $($p.name)  <-  $($p.output) ($($p.script))" }
$lines += ''
$lines += 'Third-party sources and firmware the upstream build fetched are pinned in'
$lines += "$($manifest.deps) at that commit."
Set-Content -Encoding utf8 "$radios\SOURCES.txt" $lines

if (-not $SkipRegproxy) {
  Write-Host '== register proxy'
  & (Join-Path $src $manifest.regproxy.script) | Out-Host
  $dll = Join-Path $src $manifest.regproxy.output
  if (-not (Test-Path $dll)) { throw "the register proxy was not built" }
  $drv = Join-Path $Out 'driver\regproxy'
  New-Item -ItemType Directory -Force $drv | Out-Null
  Copy-Item $dll (Join-Path $drv $manifest.regproxy.name) -Force
  Copy-Item (Join-Path $PSScriptRoot '..\installer\airdrop\driver\regproxy\freedrop_regproxy.inf') $drv -Force
}
$usb = Join-Path $Out 'driver\winusb'
New-Item -ItemType Directory -Force $usb | Out-Null
Copy-Item (Join-Path $PSScriptRoot '..\installer\airdrop\driver\winusb\freedrop_winusb.inf') $usb -Force

Get-ChildItem $Out -Recurse -File | Select-Object @{n = 'Path'; e = { $_.FullName.Substring($Out.Length + 1) } }, Length |
  Format-Table -AutoSize | Out-Host
