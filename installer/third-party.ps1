# Writes the licences of everything inside the two programs to one file. Fails if a text or licence is missing.
param([Parameter(Mandatory)] [string] $Out, [string] $Target = 'x86_64-pc-windows-msvc')
$ErrorActionPreference = 'Stop'
$used = cargo tree --locked -p ggb-app -p ggb-service --target $Target -e normal --prefix none --format '{p}' |
    ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Where-Object { $_.Trim() -and $_ -notmatch '^ggb-' } | Sort-Object -Unique
if ($LASTEXITCODE) { throw 'cargo tree failed' }
$packages = (cargo metadata --locked --format-version 1 --filter-platform $Target | ConvertFrom-Json).packages
if ($LASTEXITCODE) { throw 'cargo metadata failed' }

# Licences that allow what we do. A new one needs a look first.
$fine = 'MIT', 'Apache-2.0', 'Zlib', 'ISC', 'BSD-2-Clause', 'BSD-3-Clause', 'BSL-1.0', 'Unicode-3.0', '0BSD', 'Unlicense', 'CC0-1.0', 'OFL-1.1', 'Ubuntu-font-1.0', 'bzip2-1.0.6'
$texts = [ordered]@{}
$list = foreach ($name in $used) {
    $package = $packages | Where-Object { "$($_.name) v$($_.version)" -eq $name } | Select-Object -First 1
    if (-not $package) { throw "$name isn't known" }
    if (-not $package.license) { throw "$name names no licence" }
    foreach ($part in ($package.license -replace '[()]' -replace '/', ' OR ' -split ' AND ')) {
        if (-not ($part.Trim() -split ' OR ' | Where-Object { $fine -contains $_.Trim() })) { throw "$name has the licence $($package.license)" }
    }
    "$name  ($($package.license))  $($package.repository)"
    $folder = Split-Path $package.manifest_path
    Get-ChildItem $folder -Recurse -File -Depth 2 | Where-Object {
        $_.Name -match '^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)' -or ($_.Directory.Name -eq 'fonts' -and $_.Extension -eq '.txt')
    } | Where-Object { $_.Extension -notin '.rs', '.html' } | ForEach-Object {
        $text = [IO.File]::ReadAllText($_.FullName).Replace("`r`n", "`n").Trim()
        if (-not $texts.Contains($text)) { $texts[$text] = New-Object Collections.ArrayList }
        if ($texts[$text] -notcontains $name) { [void]$texts[$text].Add($name) }
    }
}
$result = New-Object Text.StringBuilder
[void]$result.AppendLine("GGBrowser contains the Rust standard library (MIT OR Apache-2.0, https://www.rust-lang.org) and these packages.`nEach is used under a licence that it offers. The texts that come with them follow.`n")
$list | ForEach-Object { [void]$result.AppendLine($_) }
foreach ($text in $texts.Keys) {
    [void]$result.AppendLine("`n" + '=' * 80 + "`n" + ($texts[$text] -join ', ') + "`n" + '=' * 80 + "`n`n$text")
}
[IO.File]::WriteAllText($Out, $result.ToString(), (New-Object Text.UTF8Encoding $false))
"$(@($list).Count) packages, $($texts.Count) texts"
