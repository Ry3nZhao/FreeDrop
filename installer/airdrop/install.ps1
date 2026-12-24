# Installs FreeDrop's AirDrop component (docs/AIRDROP.md section 6).
#
#   install.ps1 -Source <staged folder> [-DryRun]
#
# <staged folder> is what the release build stages: freedrop-airdropd.exe,
# wintun.dll, radios\ and driver\ (radios\build.ps1 makes the last two).
#
# Does, undoing what it did if a step fails:
#   1. checks the computer has a card AirDrop can use, and stops otherwise
#      without changing anything;
#   2. copies the files to Program Files\FreeDrop\airdrop;
#   3. signs the card's driver package with a certificate made here and
#      trusted only on this computer, whose private key is deleted at once
#      (section 6.3);
#   4. adds the package to the driver store without binding it: the card
#      stays with Windows until AirDrop is used;
#   5. installs and starts the FreeDropAirDrop service;
#   6. opens the AirDrop port to link-local addresses only.
[CmdletBinding()]
param(
  [Parameter(Mandatory)] [string]$Source,
  [switch]$DryRun
)
. (Join-Path $PSScriptRoot 'common.ps1')
$script:Dry = [bool]$DryRun
Start-Log 'install'
Confirm-Administrator

$Source = (Resolve-Path $Source).Path
$daemon = Join-Path $Source 'freedrop-airdropd.exe'
if (-not (Test-Path $daemon)) { throw "$daemon is missing" }

# 1. The card. `devices` reads only; exit code 2 means no usable card.
$report = & $daemon devices 2>&1 | Out-String
$code = $LASTEXITCODE
Write-Note $report.TrimEnd()
if ($code -eq 2) {
  Write-Note 'This computer has no Wi-Fi card AirDrop can use. Nothing was changed.'
  exit 0
}
if ($code -ne 0) { throw "freedrop-airdropd devices failed ($code)" }
$usb = $report -match 'AirDrop card: .*\(USB\\'
$bus = if ($usb) { 'winusb' } else { 'regproxy' }
$package = Join-Path $Source "driver\$bus"
$inf = Get-ChildItem $package -Filter '*.inf' | Select-Object -First 1
if (-not $inf) { throw "no driver package in $package" }
$cat = Join-Path $package ([IO.Path]::ChangeExtension($inf.Name, '.cat'))
if (-not (Test-Path $cat)) { throw "$cat is missing (radios\build.ps1 makes it with Inf2Cat)" }

$undo = New-Object System.Collections.Generic.List[scriptblock]
try {
  # 2. Files.
  Invoke-Change "Copy $Source to $script:InstallDir" {
    New-Item -ItemType Directory -Force $script:InstallDir | Out-Null
    Copy-Item "$Source\*" $script:InstallDir -Recurse -Force
  }
  $undo.Add({ Remove-Item -LiteralPath $script:InstallDir -Recurse -Force -ErrorAction SilentlyContinue })
  Invoke-Change 'Copy the restore and uninstall scripts beside it' {
    Copy-Item (Join-Path $PSScriptRoot '*.ps1'), (Join-Path $PSScriptRoot 'restore.cmd') $script:InstallDir -Force
  }
  $installed = Join-Path $script:InstallDir "driver\$bus"

  # 3. The certificate: made, used, its key deleted, in this order.
  $script:cert = $null
  Invoke-Change 'Make a code-signing certificate for this computer only' {
    $suffix = [Guid]::NewGuid().ToString('N').Substring(0, 12)
    $script:cert = New-SelfSignedCertificate -Type CodeSigningCert `
      -Subject "$script:CertSubject, OU=$suffix" `
      -CertStoreLocation 'Cert:\LocalMachine\My' `
      -KeyExportPolicy NonExportable -KeyUsage DigitalSignature `
      -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 `
      -NotAfter (Get-Date).AddYears(20) `
      -TextExtension @('2.5.29.19={critical}{text}ca=false')
  }
  $undo.Add({ Get-OurCertificates | Remove-Item -DeleteKey -ErrorAction SilentlyContinue })
  Invoke-Change "Sign $($inf.Name)'s catalog and driver files" {
    $files = @(Get-ChildItem $installed -Include '*.cat', '*.dll' -Recurse)
    foreach ($f in $files) {
      $sig = Set-AuthenticodeSignature -LiteralPath $f.FullName -Certificate $script:cert -HashAlgorithm SHA256
      if ($sig.Status -ne 'Valid' -and $sig.Status -ne 'UnknownError') {
        throw "signing $($f.Name): $($sig.Status) $($sig.StatusMessage)"
      }
    }
  }
  Invoke-Change 'Trust the certificate (Root, TrustedPublisher) and delete its private key' {
    $public = Join-Path $env:TEMP "freedrop-airdrop-$($script:cert.Thumbprint).cer"
    Export-Certificate -Cert $script:cert -FilePath $public | Out-Null
    Import-Certificate -FilePath $public -CertStoreLocation 'Cert:\LocalMachine\Root' | Out-Null
    Import-Certificate -FilePath $public -CertStoreLocation 'Cert:\LocalMachine\TrustedPublisher' | Out-Null
    Remove-Item -LiteralPath $public -Force
    Remove-Item -LiteralPath "Cert:\LocalMachine\My\$($script:cert.Thumbprint)" -DeleteKey
    $left = Get-ChildItem 'Cert:\LocalMachine' -Recurse |
      Where-Object { $_.Thumbprint -eq $script:cert.Thumbprint -and $_.HasPrivateKey }
    if ($left) { throw 'the private key is still there' }
    New-Item -Force $script:RegistryKey | Out-Null
    Set-ItemProperty $script:RegistryKey -Name CertThumbprint -Value $script:cert.Thumbprint
  }

  # 4. The driver package, into the store, bound to nothing.
  Invoke-Change "Add $($inf.Name) to the driver store (not bound)" {
    Invoke-Native pnputil.exe @('/add-driver', (Join-Path $installed $inf.Name)) | Out-Null
  }
  $undo.Add({
      Get-OurDriverPackages | ForEach-Object { & pnputil.exe /delete-driver $_.Name /uninstall /force | Out-Null }
    })

  # 5. The service.
  Invoke-Change "Install and start the $script:ServiceName service" {
    $exe = Join-Path $script:InstallDir 'freedrop-airdropd.exe'
    New-Service -Name $script:ServiceName -DisplayName 'FreeDrop AirDrop' `
      -Description 'Lends a supported Wi-Fi card to AirDrop while FreeDrop uses it.' `
      -BinaryPathName "`"$exe`" service" -StartupType Automatic | Out-Null
    # Restart after a crash; the service gives back a card it finds taken.
    Invoke-Native sc.exe @('failure', $script:ServiceName, 'reset=', '86400', 'actions=', 'restart/5000/restart/5000//') | Out-Null
    Start-Service $script:ServiceName
  }
  $undo.Add({
      Stop-Service $script:ServiceName -Force -ErrorAction SilentlyContinue
      & sc.exe delete $script:ServiceName | Out-Null
    })

  # 6. Firewall: the AirDrop port and mDNS, from link-local addresses only.
  Invoke-Change "Allow TCP $script:AirDropPort and mDNS from fe80::/10" {
    New-NetFirewallRule -DisplayName 'FreeDrop AirDrop' -Group $script:FirewallGroup `
      -Direction Inbound -Action Allow -Protocol TCP -LocalPort $script:AirDropPort `
      -RemoteAddress 'fe80::/10' -Profile Any | Out-Null
    New-NetFirewallRule -DisplayName 'FreeDrop AirDrop (mDNS)' -Group $script:FirewallGroup `
      -Direction Inbound -Action Allow -Protocol UDP -LocalPort 5353 `
      -RemoteAddress 'fe80::/10' -Profile Any | Out-Null
  }
  Write-Note 'Installed.'
} catch {
  Write-Note "Install failed: $($_.Exception.Message). Undoing."
  for ($i = $undo.Count - 1; $i -ge 0; $i--) {
    try { & $undo[$i] } catch { Write-Note "  undo step failed: $($_.Exception.Message)" }
  }
  if (Test-Path $script:RegistryKey) { Remove-Item $script:RegistryKey -Recurse -Force -ErrorAction SilentlyContinue }
  exit 1
}
