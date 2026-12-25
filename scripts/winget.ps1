# Writes the files winget wants for a release into dist\winget, from the setup
# in dist. release.ps1 runs it; the files go to Microsoft by hand:
#
#   powershell -ExecutionPolicy Bypass -File scripts\winget.ps1 -Version 1.4.9
#
# What to do with them is in CLAUDE.md, "winget".
param([Parameter(Mandatory = $true)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version)
$ErrorActionPreference = 'Stop'
$dist = Join-Path (Split-Path $PSScriptRoot) 'dist'
$setup = Join-Path $dist 'Skerrin-Setup.exe'
$found = [Diagnostics.FileVersionInfo]::GetVersionInfo($setup).ProductVersion
if ($found -and -not $found.StartsWith($Version)) { throw "The setup in dist is $found, not $Version" }
$sha = (Get-FileHash $setup -Algorithm SHA256).Hash
$page = 'https://github.com/mdrumanbadsha35-a11y/Skerrin'
$id = 'Skerrin.Skerrin'
$schema = '1.28.0'
$dir = Join-Path $dist "winget\manifests\s\Skerrin\Skerrin\$Version"
New-Item -ItemType Directory -Force $dir | Out-Null

function Save([string]$name, [string]$kind, [string]$text) {
    $head = "# yaml-language-server: `$schema=https://aka.ms/winget-manifest.$kind.$schema.schema.json`n`nPackageIdentifier: $id`nPackageVersion: $Version`n"
    $all = $head + $text.Trim() + "`nManifestType: $kind`nManifestVersion: $schema`n"
    [IO.File]::WriteAllText((Join-Path $dir $name), $all.Replace("`r`n", "`n"))
}

Save "$id.yaml" 'version' 'DefaultLocale: en-US'

# The program has one entry in Windows' list of apps, "Skerrin", for this user.
Save "$id.installer.yaml" 'installer' @"
Platform:
- Windows.Desktop
MinimumOSVersion: 10.0.22000.0
InstallerType: exe
Scope: user
InstallModes:
- interactive
- silent
- silentWithProgress
InstallerSwitches:
  Silent: --silent
  SilentWithProgress: --silent
  InstallLocation: --install-to "<INSTALLPATH>"
UpgradeBehavior: install
ProductCode: Skerrin
Installers:
- Architecture: x64
  InstallerUrl: $page/releases/download/v$Version/Skerrin-Setup.exe
  InstallerSha256: $sha
"@

Save "$id.locale.en-US.yaml" 'defaultLocale' @"
PackageLocale: en-US
Publisher: mdrumanbadsha35-a11y, Rover1218
PublisherUrl: https://github.com/mdrumanbadsha35-a11y
PublisherSupportUrl: $page/issues
PrivacyUrl: $page/blob/main/PRIVACY.md
PackageName: Skerrin
PackageUrl: $page
License: MIT
LicenseUrl: $page/blob/main/LICENSE
ShortDescription: An ultra-smooth Dynamic Island for Windows 11, with a modern search, a glass dock and a Start menu of its own.
Description: |-
  Skerrin is a small island at the top of the screen. Point at it and it opens with your music, a search for apps, files and settings, reminders, notifications, quick controls and more. If you like, a glass dock with a Start menu of its own takes the place of the taskbar.
  It is one small program without a browser inside, needs no account and tracks nothing.
Moniker: skerrin
Tags:
- dock
- dynamic-island
- launcher
- notch
- start-menu
- taskbar
- windows-11
ReleaseNotesUrl: $page/releases/tag/v$Version
"@
Write-Host "Ready: $dir"
