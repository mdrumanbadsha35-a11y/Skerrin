# Makes a release: raises the version, tests, builds the one file people
# download and signs it for the updater.
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Version 1.0.1 -Notes "What is new"
#   ... the same with -Publish: commits, tags, pushes and puts it on GitHub
#
# Needs the private key made by make-keys.ps1, and for -Publish the GitHub
# CLI (gh), signed in. Installed copies find the release within ten minutes.
param(
    [Parameter(Mandatory = $true)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$Notes = '',
    [string]$Keys,
    [string]$Gh = 'gh',
    [switch]$Publish
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (-not $Keys) { $Keys = Join-Path (Split-Path $root) 'Islet-Keys' }
# The owner's Rust; elsewhere the usual one is used.
if (Test-Path 'E:\Rust\cargo\bin') {
    $env:RUSTUP_HOME = 'E:\Rust\rustup'; $env:CARGO_HOME = 'E:\Rust\cargo'
    $env:Path = "E:\Rust\cargo\bin;$env:Path"
    $env:TEMP = Join-Path $root '.tmp'; $env:TMP = $env:TEMP
}
function Step([string]$what, [scriptblock]$do) {
    Write-Host "== $what"
    & $do
    if ($LASTEXITCODE -ne 0) { throw "$what failed" }
}
# A test feed must never end up in a release.
Remove-Item Env:SKERRIN_FEED -ErrorAction SilentlyContinue
Push-Location $root
try {
    if ($Publish) {
        if (git status --porcelain) { throw 'There are changes that are not committed' }
        if (git tag --list "v$Version") { throw "v$Version is there already" }
        Step 'GitHub' { & $Gh auth status }
    }
    # Only the package's own version, the first in the file.
    $toml = [IO.File]::ReadAllText("$root\Cargo.toml")
    $new = ([regex]'(?m)^version = "[^"]*"').Replace($toml, "version = `"$Version`"", 1)
    if ($new -ne $toml) { [IO.File]::WriteAllText("$root\Cargo.toml", $new) }
    Step 'Tests' { cargo test --quiet }
    # The program names the source files it came from, and with them the builder's
    # user name. These flags take the place of those in .cargo\config.toml, so
    # the static C runtime is here again.
    $cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
    $env:CARGO_ENCODED_RUSTFLAGS = @('-C', 'target-feature=+crt-static', "--remap-path-prefix=$cargo=cargo", "--remap-path-prefix=$rustup=rustup",
        "--remap-path-prefix=$root=skerrin") -join [char]0x1f
    try { Step 'Build' { cargo build --release } } finally { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS }
    $inside = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$root\target\release\skerrin.exe"))
    if ($inside.IndexOf("\Users\$env:USERNAME\", [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw 'The program names your user folder' }

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force $dist | Out-Null
    $setup = Join-Path $dist 'Skerrin-Setup.exe'
    $offer = Join-Path $dist 'update.json'
    Copy-Item 'target\release\skerrin.exe' $setup -Force
    & (Join-Path $PSScriptRoot 'sign-update.ps1') -File $setup -Version $Version -Out $offer -Keys $Keys
    # The portable copy (#31): the app in a folder of its own. Its settings
    # stay in a data folder beside it, and updates replace it where it is.
    $zip = Join-Path $dist 'Skerrin-portable-x64.zip'
    $box = Join-Path $dist 'portable'
    Remove-Item -Recurse -Force $box -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force "$box\Skerrin" | Out-Null
    Copy-Item 'target\release\skerrin.exe' "$box\Skerrin\skerrin.exe"
    Compress-Archive -Path "$box\Skerrin" -DestinationPath $zip -Force
    Remove-Item -Recurse -Force $box
    # Skerrin was Islet until 1.4.3: copies from then ask for this name, and
    # can't get here without it. The same file, so the signature fits both.
    $former = Join-Path $dist 'Islet-Setup.exe'
    Copy-Item $setup $former -Force
    & (Join-Path $PSScriptRoot 'winget.ps1') -Version $Version
    Write-Host "Ready: $setup, $zip"

    if (-not $Publish) { return }
    if (git status --porcelain) {
        Step 'Commit' { git commit -q -m "chore: release $Version" -- Cargo.toml Cargo.lock }
    }
    Step 'Tag' { git tag "v$Version" }
    Step 'Push' { git push origin HEAD "v$Version" }
    # All files at once: "latest" must never have one without the other.
    $text = Join-Path $dist 'notes.md'
    [IO.File]::WriteAllText($text, $(if ($Notes) { $Notes } else { "Skerrin $Version" }))
    # Named, or gh may take the repository this one came from (a second remote).
    $repo = (git remote get-url origin) -replace '\.git$', ''
    Step 'Release' { & $Gh release create "v$Version" --repo $repo $setup $zip $offer $former --title "Skerrin $Version" --notes-file $text --latest }
} finally { Pop-Location }
