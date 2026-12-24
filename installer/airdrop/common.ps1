# Shared by install.ps1, uninstall.ps1 and restore.ps1 (restore.ps1 also
# works without it, for an install folder that is gone). Windows PowerShell
# 5.1, no modules beyond what Windows ships.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

$script:ServiceName   = 'FreeDropAirDrop'
$script:InstallDir    = Join-Path $env:ProgramFiles 'FreeDrop\airdrop'
$script:StateDir      = Join-Path $env:ProgramData 'FreeDrop\airdrop'
$script:RegistryKey   = 'HKLM:\SOFTWARE\FreeDrop\AirDrop'
$script:Provider      = 'FreeDrop'
$script:CertSubject   = 'CN=FreeDrop AirDrop local driver signing'
$script:FirewallGroup = 'FreeDrop AirDrop'
$script:AirDropPort   = 8771
# The catalogs our two driver packages name; how their copies in the
# driver store (oemNN.inf) are found again.
$script:DriverCatalogs = @('freedrop_regproxy.cat', 'freedrop_winusb.cat')

# -DryRun: say what would change, change nothing. Set by the script that
# dot-sources this one (not here, which would reset its -DryRun).
if (-not (Test-Path variable:script:Dry)) { $script:Dry = $false }
$script:Log = $null

function Start-Log([string]$Name) {
  if (-not $script:Dry) {
    New-Item -ItemType Directory -Force $script:StateDir | Out-Null
    $script:Log = Join-Path $script:StateDir "$Name.log"
  }
  Write-Note "---- $Name $(Get-Date -Format s)$(if ($script:Dry) { ' (dry run)' })"
}

function Write-Note([string]$Text) {
  Write-Host $Text
  if ($script:Log) { Add-Content -LiteralPath $script:Log -Value $Text -Encoding utf8 }
}

# Runs $Do unless this is a dry run; either way, logs $What.
function Invoke-Change([string]$What, [scriptblock]$Do) {
  if ($script:Dry) {
    Write-Note "[dry run] $What"
    return
  }
  Write-Note $What
  & $Do
}

# Like Invoke-Change, but a failure is logged and the script goes on: for
# undoing, where every step should get its chance.
function Invoke-BestEffort([string]$What, [scriptblock]$Do) {
  try { Invoke-Change $What $Do }
  catch { Write-Note "  failed: $($_.Exception.Message)" }
}

function Confirm-Administrator {
  if ($script:Dry) { return }
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  $admin = (New-Object Security.Principal.WindowsPrincipal $id).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
  if (-not $admin) { throw 'Run this as administrator.' }
}

function Invoke-Native([string]$Exe, [string[]]$Arguments) {
  $out = & $Exe @Arguments 2>&1 | Out-String
  if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments -join ' ') failed ($LASTEXITCODE): $out" }
  $out
}

# Our driver packages in the driver store: oemNN.inf files naming one of
# our catalogs and our provider. Reads files only, so it does not depend on
# pnputil's (translated) output.
function Get-OurDriverPackages {
  Get-ChildItem (Join-Path $env:windir 'INF') -Filter 'oem*.inf' -ErrorAction SilentlyContinue |
    Where-Object {
      $text = Get-Content -LiteralPath $_.FullName -Raw -ErrorAction SilentlyContinue
      $text -and ($script:DriverCatalogs | Where-Object { $text -match [regex]::Escape($_) }) -and
        $text -match 'Provider\s*=\s*"FreeDrop"'
    }
}

# Devices bound to one of our drivers now: InstanceId and FriendlyName.
function Get-OurDevices {
  Get-CimInstance Win32_PnPSignedDriver -Filter "DriverProviderName = '$script:Provider'" -ErrorAction SilentlyContinue |
    Where-Object { $_.DeviceID } |
    ForEach-Object { [pscustomobject]@{ InstanceId = $_.DeviceID; FriendlyName = $_.DeviceName } }
}

# The local signing certificate(s), wherever they are: by the thumbprint
# recorded at install, else by the exact subject.
function Get-OurCertificates {
  $thumb = $null
  if (Test-Path $script:RegistryKey) {
    $thumb = (Get-ItemProperty $script:RegistryKey -ErrorAction SilentlyContinue).CertThumbprint
  }
  foreach ($store in 'Root', 'TrustedPublisher', 'My') {
    Get-ChildItem "Cert:\LocalMachine\$store" -ErrorAction SilentlyContinue | Where-Object {
      ($thumb -and $_.Thumbprint -eq $thumb) -or
        ($_.Subject -eq $script:CertSubject -or $_.Subject -like "$($script:CertSubject), OU=*")
    }
  }
}

# Gives every card on our drivers back to Windows: removes the device and
# rescans, so Windows installs the best-ranked driver, the vendor's (ours
# match generic IDs only and rank below it). Then puts back the Wi-Fi
# profiles the service saved, and makes sure WLAN AutoConfig runs.
function Restore-Cards {
  $devices = @(Get-OurDevices)
  if (-not $devices.Count) { Write-Note 'No card is on a FreeDrop driver.' }
  foreach ($d in $devices) {
    Invoke-BestEffort "Give $($d.FriendlyName) ($($d.InstanceId)) back to its own driver" {
      Invoke-Native pnputil.exe @('/remove-device', $d.InstanceId) | Out-Null
    }
  }
  $awdl = Get-NetAdapter -Name 'awdl0' -ErrorAction SilentlyContinue
  if ($awdl) {
    Invoke-BestEffort 'Remove the awdl0 interface' {
      Invoke-Native pnputil.exe @('/remove-device', $awdl.PnPDeviceID) | Out-Null
    }
  }
  if ($devices.Count -or $awdl) {
    Invoke-BestEffort 'Scan for hardware changes' { Invoke-Native pnputil.exe @('/scan-devices') | Out-Null }
  }
  Invoke-BestEffort 'Make sure WLAN AutoConfig runs' {
    Set-Service WlanSvc -StartupType Automatic
    Start-Service WlanSvc
  }
  $backup = Join-Path $script:StateDir 'wlan'
  $profiles = @(Get-ChildItem $backup -Filter '*.xml' -ErrorAction SilentlyContinue)
  if ($profiles.Count) {
    Invoke-BestEffort "Put back $($profiles.Count) saved Wi-Fi profiles" {
      $deadline = (Get-Date).AddSeconds(30)
      foreach ($p in $profiles) {
        do {
          & netsh.exe wlan add profile "filename=$($p.FullName)" user=all | Out-Null
          if ($LASTEXITCODE -eq 0) { break }
          Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $deadline)
      }
    }
  }
  $taken = Join-Path $script:StateDir 'taken.json'
  if (Test-Path $taken) { Invoke-BestEffort 'Forget the taken card' { Remove-Item -LiteralPath $taken -Force } }
}
