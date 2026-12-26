# Builds the programs and GGBrowser-Setup.exe. Nothing gets installed.
# Two steps, so that the programs can be signed in between: first -Only programs, then -Only setup.
param(
    [string] $Out = (Join-Path $env:TEMP 'ggbrowser-setup'),
    [string] $InnoSetup = 'ISCC.exe',
    [ValidateSet('all', 'programs', 'setup')] [string] $Only = 'all',
    # For tests: installs without an administrator and leaves the service alone.
    [switch] $Trial
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
New-Item -ItemType Directory -Force $Out | Out-Null
$programs = Join-Path $Out 'programs'

if ($Only -ne 'setup') {
    # Without the last, PCs lacking Microsoft's Visual C++ files couldn't start them.
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    # A target of its own keeps this apart from ordinary builds.
    $target = 'x86_64-pc-windows-msvc'
    cargo build --release --locked --target $target -p ggb-app -p ggb-service
    if ($LASTEXITCODE) { throw 'building failed' }
    $env:RUSTFLAGS = $null
    $folder = (cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).target_directory
    New-Item -ItemType Directory -Force $programs | Out-Null
    foreach ($name in 'ggb-app.exe', 'ggb-service.exe') {
        Copy-Item (Join-Path $folder "$target\release\$name") $programs
        $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Join-Path $programs $name)))
        if ($text -match 'VCRUNTIME\d+\.dll') { throw "$name needs $($Matches[0])" }
    }
    & "$PSScriptRoot\third-party.ps1" -Out (Join-Path $Out 'THIRD-PARTY.txt')
}
if ($Only -ne 'programs') {
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
    $words = @('/Qp', "/DPrograms=$programs", "/DOut=$Out", "/DVersion=$version")
    if ($Trial) { $words += '/DTrial' }
    & $InnoSetup @words "$PSScriptRoot\ggbrowser.iss"
    if ($LASTEXITCODE) { throw 'making the setup failed' }
    Get-Item (Join-Path $Out 'GGBrowser-Setup.exe') | Select-Object FullName, Length
}
