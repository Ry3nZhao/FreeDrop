# Removes FreeDrop's AirDrop component (docs/AIRDROP.md sections 6.3, 7).
#
#   uninstall.ps1 [-DryRun]
#
# Gives the card back first, then removes the service, the driver packages,
# the local signing certificate (Root, TrustedPublisher, and My should a
# copy be there), the firewall rules, the files and the settings. Files
# received over AirDrop are FreeDrop's and stay where they are. A step that
# fails is logged and the others still run.
[CmdletBinding()]
param([switch]$DryRun)
. (Join-Path $PSScriptRoot 'common.ps1')
$script:Dry = [bool]$DryRun
Start-Log 'uninstall'
Confirm-Administrator

if (Get-Service $script:ServiceName -ErrorAction SilentlyContinue) {
  Invoke-BestEffort "Stop and delete $script:ServiceName" {
    Stop-Service $script:ServiceName -Force -ErrorAction SilentlyContinue
    Invoke-Native sc.exe @('delete', $script:ServiceName) | Out-Null
  }
}

Restore-Cards

foreach ($package in @(Get-OurDriverPackages)) {
  Invoke-BestEffort "Delete driver package $($package.Name)" {
    Invoke-Native pnputil.exe @('/delete-driver', $package.Name, '/uninstall', '/force') | Out-Null
  }
}

foreach ($cert in @(Get-OurCertificates)) {
  Invoke-BestEffort "Delete certificate $($cert.Thumbprint) from $($cert.PSParentPath -replace '.*::', '')" {
    Remove-Item -LiteralPath $cert.PSPath -DeleteKey -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $cert.PSPath) { Remove-Item -LiteralPath $cert.PSPath }
  }
}
if (-not $script:Dry -and @(Get-OurCertificates).Count) {
  Write-Note 'A FreeDrop AirDrop certificate is still there; remove it in certlm.msc.'
}

if (Get-NetFirewallRule -Group $script:FirewallGroup -ErrorAction SilentlyContinue) {
  Invoke-BestEffort 'Delete the firewall rules' { Remove-NetFirewallRule -Group $script:FirewallGroup }
}

if (Test-Path $script:InstallDir) {
  Invoke-BestEffort "Delete $script:InstallDir" { Remove-Item -LiteralPath $script:InstallDir -Recurse -Force }
}
if (Test-Path $script:RegistryKey) {
  Invoke-BestEffort "Delete $script:RegistryKey" { Remove-Item $script:RegistryKey -Recurse -Force }
}
# The state folder: Wi-Fi profile backup and the taken-card record go; the
# logs stay for a report.
foreach ($leftover in 'wlan', 'taken.json') {
  $path = Join-Path $script:StateDir $leftover
  if (Test-Path $path) { Invoke-BestEffort "Delete $path" { Remove-Item -LiteralPath $path -Recurse -Force } }
}
Write-Note $(if ($script:Dry) { 'Dry run: nothing was changed.' } else { 'Uninstalled.' })
