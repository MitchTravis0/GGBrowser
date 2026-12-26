# Compares our engine with Everything, Neutrasearch and UFFS on one real NTFS drive.
# Run it from a PowerShell window opened with "Run as administrator", not from the Claude app.
#
# What it does:
#  - refuses to start if any program isn't exactly the file we checked, if one of these tools is
#    already running, or if one of them already has data on this PC;
#  - has each tool index the drive twice, in opposite orders, because the second read is faster;
#  - times the same searches in each tool, one tool at a time;
#  - closes every program it started and deletes every index and folder they made.
# It installs nothing, adds no service, and changes no settings. It only reads from the drive being
# indexed, apart from its own files in $Out and UFFS's folder in %LOCALAPPDATA%, which it deletes.
# What stays is compare.log: times and totals, no file names.
param(
    [string] $Bench = "$env:USERPROFILE\.cache\ggbrowser-target\admin\release\ggb-bench.exe",
    [string] $Tools = "$env:USERPROFILE\.cache\ggbrowser-compare",
    [string] $Out = "$env:USERPROFILE\.cache\ggbrowser-target\data\admin",
    [ValidatePattern('^[A-Za-z]$')] [string] $Drive = 'C',
    [int] $Samples = 30,
    # Longest wait for one tool to index the drive, in seconds.
    [int] $Patience = 240
)
$ErrorActionPreference = 'Stop'
$words = 'e', 'in', 'dll', 'config', 'readme', 'index.js', 'zzqqxxnotfound'
$limit = 100
$invariant = [Globalization.CultureInfo]::InvariantCulture

$neutra = "$Tools\neutrasearch\neutrasearch-0.1.31-x86_64-pc-windows-msvc"
$exe = @{
    everything = "$Tools\everything\everything.exe"
    es         = "$Tools\es\es.exe"
    helper     = "$neutra\neutrasearch-helper.exe"
    query      = "$neutra\neutrasearch-query.exe"
    uffs       = "$Tools\uffs\uffs-windows-x64-min\uffs.exe"
    uffsd      = "$Tools\uffs\uffs-windows-x64-min\uffsd.exe"
}
# The files that were checked on 2026-12-25.
$known = @{
    everything = 'f191f756996a14a11e5445fa7103d302efd510cf2fbf920e6c0c8ed51d512e36'
    es         = '7fadef668b9d1740c58f7e8935e559d7ac89265923969228ab868791b8005731'
    helper     = '2f7fa3afe8971d6302572ac3d5c1cb84ec313ef77444e653eaf4d714ebbd7096'
    query      = '1f820805649ef91579c9e2e578584cfd50624832a4c458688f1aa2069322783e'
    uffs       = '285bc877ffe07216bbd80f1de19afd7b67e67fc955a72bbee98ba225469a45ea'
    uffsd      = 'bea27d55f98ee78392327e0e5685c16c30e342a2e178b138c313a0373b93cd60'
}
# Where these tools could keep data. None of these may exist before the run.
$leftovers = "$env:LOCALAPPDATA\uffs", "$env:APPDATA\uffs", "$env:TEMP\uffs_index_cache",
    "$env:LOCALAPPDATA\Neutrasearch", "$env:APPDATA\Neutrasearch",
    "$env:LOCALAPPDATA\Everything", "$env:APPDATA\Everything", "$env:APPDATA\voidtools"
$programs = 'everything', 'es', 'neutrasearch-helper', 'neutrasearch-query', 'uffs', 'uffsd', 'uffs-update'

# --- Checks. Nothing has been started or written until all of them pass. ---
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'Please run this from a PowerShell window opened with "Run as administrator".'
    exit 1
}
foreach ($name in $known.Keys) {
    if ((Get-FileHash -LiteralPath $exe[$name] -Algorithm SHA256).Hash -ne $known[$name]) {
        Write-Host "$($exe[$name]) is not the file that was checked. Nothing was run."
        exit 1
    }
}
if (-not (Test-Path -LiteralPath $Bench)) { Write-Host "$Bench is missing."; exit 1 }
$running = @(Get-Process -Name $programs -ErrorAction SilentlyContinue)
if ($running) { Write-Host "Already running: $($running.Name -join ', '). Nothing was run."; exit 1 }
$present = @($leftovers | Where-Object { Test-Path -LiteralPath $_ })
if ($present) { Write-Host "Already there: $($present -join ', '). Nothing was run."; exit 1 }

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$work = Join-Path $Out "compare-$PID"
if (Test-Path -LiteralPath $work) { Write-Host "$work is already there. Nothing was run."; exit 1 }
New-Item -ItemType Directory -Path $work | Out-Null
$log = Join-Path $Out 'compare.log'
"Comparison on ${Drive}:, $(Get-Date -Format s), $Samples samples, first $limit results" | Out-File $log -Encoding utf8

function Write-Log([string] $text) { $text | Out-File $log -Append -Encoding utf8; Write-Host $text }
function Format-Ms([double] $value) { $value.ToString('0.00', $invariant) }

# Start a program without a window. With -Keep, return it running, with no output attached.
function Start-Tool([string] $file, [string] $arguments, [switch] $Keep, [switch] $Talk) {
    $info = New-Object Diagnostics.ProcessStartInfo $file, $arguments
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WorkingDirectory = $work
    $info.RedirectStandardOutput = -not $Keep
    $info.RedirectStandardError = (-not $Keep) -and (-not $Talk)
    $info.RedirectStandardInput = [bool] $Talk
    [Diagnostics.Process]::Start($info)
}
# Run a program to its end. The time includes starting it and reading its output.
function Invoke-Tool([string] $file, [string] $arguments, [int] $seconds = 60) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Tool $file $arguments
    $output = $process.StandardOutput.ReadToEndAsync()
    $errors = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($seconds * 1000)) {
        $process.Kill()
        throw "$(Split-Path $file -Leaf) took longer than $seconds s"
    }
    [void] $output.Wait(5000)
    [void] $errors.Wait(5000)
    $time = $clock.Elapsed.TotalMilliseconds
    [pscustomobject]@{ Ms = $time; Out = $output.Result; Err = $errors.Result; Code = $process.ExitCode }
}
function Get-Percentile($values, [int] $percent) {
    $sorted = @($values | Sort-Object)
    $sorted[[Math]::Max(1, [Math]::Ceiling($sorted.Count * $percent / 100)) - 1]
}
function Write-Memory([string] $name) {
    $all = @(Get-Process -Name $name -ErrorAction SilentlyContinue)
    $private = ($all | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB
    $resident = ($all | Measure-Object WorkingSet64 -Sum).Sum / 1MB
    Write-Log ("  memory: {0:0} MB private, {1:0} MB in RAM" -f $private, $resident)
}
# Close only copies started from our own folder.
function Stop-Leftover {
    foreach ($process in @(Get-Process -Name $programs -ErrorAction SilentlyContinue)) {
        if ($process.Path -and $process.Path.StartsWith("$Tools\", [StringComparison]::OrdinalIgnoreCase)) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
            [void] $process.WaitForExit(10000)
        }
    }
}
# Time a command-line tool. Starting it is measured separately, as $idle, so it can be subtracted.
function Measure-CommandLine([string] $file, [string] $idle, [scriptblock] $search, [scriptblock] $count, [string] $inside) {
    $base = Get-Percentile (1..$Samples | ForEach-Object { (Invoke-Tool $file $idle).Ms }) 50
    Write-Log "  starting $(Split-Path $file -Leaf) takes $(Format-Ms $base) ms, subtracted below"
    foreach ($word in $words) {
        $times = @(); $own = @()
        foreach ($round in 1..($Samples + 2)) {
            $run = Invoke-Tool $file (& $search $word)
            if ($run.Code -ne 0) { throw "searching for $word failed with code $($run.Code)" }
            if ($round -le 2) { continue }
            $times += $run.Ms - $base
            if ($inside -and $run.Err -match $inside) { $own += [double]::Parse($Matches[1], $invariant) }
        }
        $line = "  $word`t$(& $count $word) matches`tmedian $(Format-Ms (Get-Percentile $times 50)) ms`t95th $(Format-Ms (Get-Percentile $times 95)) ms"
        if ($own) { $line += "`tits own figure: median $(Format-Ms (Get-Percentile $own 50)) ms" }
        Write-Log $line
    }
}

# --- The four tools. Each one indexes the drive, and searches if asked to. ---
function Test-Ours([int] $round, [bool] $search) {
    $run = Invoke-Tool $Bench "scan --method table --out `"$work\ours$round.ggb`" ${Drive}:\" $Patience
    if ($run.Code -ne 0) { throw "scan failed: $($run.Err)" }
    $total = if ($run.Out -match 'total [\d.]+ s, (\d+) entries') { $Matches[1] }
    Write-Log "Ours, round ${round}: $(Format-Ms ($run.Ms / 1000)) s, $total entries"
    if ($run.Out -match 'peak process memory ([\d.]+) MB') { Write-Log "  peak while indexing $($Matches[1]) MB" }
    if (-not $search) { return }
    $run = Invoke-Tool $Bench "scan --method table --permissions `"$work\ours.txt`" --out `"$work\ours-p.ggb`" ${Drive}:\" $Patience
    Write-Log "  also reading folder permissions, which the others don't do: $(Format-Ms ($run.Ms / 1000)) s"
    $run = Invoke-Tool $Bench "time --index `"$work\ours$round.ggb`" --samples $Samples --limit $limit $($words -join ' ')"
    foreach ($line in $run.Out -split "`r?`n") {
        $part = $line -split "`t"
        if ($part[0] -eq 'search') { Write-Log "  $($part[1])`t$($part[2]) matches`tmedian $($part[3]) ms`t95th $($part[4]) ms" }
        if ($part[0] -eq 'memory') { Write-Log "  memory: $($part[1]) MB private" }
    }
}
function Test-Neutrasearch([int] $round, [bool] $search) {
    $run = Invoke-Tool $exe.helper "--build-index ${Drive}:\ `"$work\neutra$round.nsx`"" $Patience
    if ($run.Code -ne 0) { throw "indexing failed with code $($run.Code): $($run.Err)" }
    $total = if ($run.Out -match 'records=(\d+)') { $Matches[1] }
    Write-Log "Neutrasearch, round ${round}: $(Format-Ms ($run.Ms / 1000)) s, $total entries"
    if (-not $search) { return }
    Write-Log '  (it also matches folder names in the path, so it finds more and does more work)'
    # Otherwise PowerShell can put an invisible marker in front of the first line.
    $encoding = [Console]::InputEncoding
    [Console]::InputEncoding = [Text.Encoding]::ASCII
    $process = Start-Tool $exe.query "--index `"$work\neutra$round.nsx`" --stdio" -Talk
    try {
        foreach ($word in $words) {
            $times = @(); $own = @(); $matched = 0
            $request = [Text.Encoding]::ASCII.GetBytes("{`"query`":`"$word`",`"limit`":$limit}`n")
            foreach ($sample in 1..($Samples + 2)) {
                $clock = [Diagnostics.Stopwatch]::StartNew()
                $process.StandardInput.BaseStream.Write($request, 0, $request.Length)
                $process.StandardInput.BaseStream.Flush()
                $reply = $process.StandardOutput.ReadLineAsync()
                if (-not $reply.Wait(60000)) { throw "no answer for $word" }
                $time = $clock.Elapsed.TotalMilliseconds
                if ($reply.Result -notmatch '"matched":(\d+)') { throw "unexpected answer for $word" }
                $matched = $Matches[1]
                if ($sample -le 2) { continue }
                $times += $time
                if ($reply.Result -match '"search_us":(\d+)') { $own += [double] $Matches[1] / 1000 }
            }
            Write-Log "  $word`t$matched matches`tmedian $(Format-Ms (Get-Percentile $times 50)) ms`t95th $(Format-Ms (Get-Percentile $times 95)) ms`tits own figure: median $(Format-Ms (Get-Percentile $own 50)) ms"
        }
        Write-Memory 'neutrasearch-query'
    } finally {
        [Console]::InputEncoding = $encoding
        $process.StandardInput.Close()
        if (-not $process.WaitForExit(10000)) { $process.Kill() }
    }
}
function Test-Uffs([int] $round, [bool] $search) {
    $env:UFFS_NO_AUTOSTART = $null
    $clock = [Diagnostics.Stopwatch]::StartNew()
    # No output attached: the background program would hold on to it and we'd wait forever.
    $start = Start-Tool $exe.uffs "--daemon start --drive $Drive --no-cache" -Keep
    if (-not $start.WaitForExit($Patience * 1000)) { $start.Kill(); throw 'starting took too long' }
    # From here on, a search must never start another copy.
    $env:UFFS_NO_AUTOSTART = '1'
    do {
        $run = Invoke-Tool $exe.uffs "`"*readme*`" --drive $Drive --limit 1 --columns Path --header false" $Patience
        $ready = $run.Code -eq 0 -and $run.Out.Trim()
        if (-not $ready) { Start-Sleep -Milliseconds 100 }
    } until ($ready -or $clock.Elapsed.TotalSeconds -gt $Patience)
    if (-not $ready) { throw "not ready after $Patience s: $($run.Err)" }
    $seconds = $clock.Elapsed.TotalSeconds
    $status = Invoke-Tool $exe.uffs '--daemon status'
    $total = if ($status.Out -match '([\d,]+) records') { $Matches[1] -replace ',' }
    Write-Log "UFFS, round ${round}: $(Format-Ms $seconds) s, $total entries"
    if ($search) {
        $count = {
            param($word)
            $run = Invoke-Tool $exe.uffs "`"*$word*`" --drive $Drive --count"
            if ($run.Out -match '(\d[\d,]*)') { $Matches[1] -replace ',' } else { '?' }
        }
        Measure-CommandLine $exe.uffs '--version' {
            param($word) "`"*$word*`" --drive $Drive --limit $limit --columns Path --profile"
        } $count 'daemon: (\d+) ms'
        Write-Memory 'uffsd'
    }
    [void] (Invoke-Tool $exe.uffs '--daemon stop')
    Start-Sleep -Milliseconds 500
}
function Test-Everything([int] $round, [bool] $search) {
    # Only this drive, no update checks, no servers, and everything kept in our own folder.
    $volume = (Get-Volume -DriveLetter $Drive).UniqueId.TrimEnd('\') -replace '\\', '\\'
    @"
[Everything]
app_data=0
run_as_admin=0
check_for_updates_on_startup=0
show_tray_icon=0
allow_http_server=0
allow_etp_server=0
auto_include_fixed_volumes=0
auto_include_removable_volumes=0
auto_include_fixed_refs_volumes=0
auto_include_removable_refs_volumes=0
ntfs_volume_guids="$volume"
ntfs_volume_paths="${Drive}:"
ntfs_volume_roots=""
ntfs_volume_includes=1
ntfs_volume_load_recent_changes=0
ntfs_volume_include_onlys=""
ntfs_volume_monitors=1
"@ | Out-File "$work\everything$round.ini" -Encoding ascii
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Tool $exe.everything "-instance ggb -config `"$work\everything$round.ini`" -db `"$work\everything$round.db`" -startup" -Keep
    try {
        $total = 0
        do {
            $run = Invoke-Tool $exe.es "-instance ggb -timeout $($Patience * 1000) -get-result-count" ($Patience + 5)
            if ($run.Code -eq 0 -and $run.Out -match '(\d+)') { $total = [int] $Matches[1] }
            if ($process.HasExited) { throw "it closed by itself, code $($process.ExitCode)" }
            if ($total -eq 0) { Start-Sleep -Milliseconds 100 }
        } until ($total -gt 0 -or $clock.Elapsed.TotalSeconds -gt $Patience)
        if ($total -eq 0) { throw "not ready after $Patience s" }
        Write-Log "Everything, round ${round}: $(Format-Ms $clock.Elapsed.TotalSeconds) s, $total entries"
        foreach ($other in (Get-Volume | Where-Object { $_.DriveLetter -and $_.DriveLetter -ne $Drive }).DriveLetter) {
            $run = Invoke-Tool $exe.es "-instance ggb -get-result-count `"${other}:\\`""
            if ($run.Out -match '[1-9]') { Write-Log "  warning: it also indexed ${other}:, so its figures aren't comparable" }
        }
        if ($search) {
            $count = { param($word) (Invoke-Tool $exe.es "-instance ggb -get-result-count $word").Out.Trim() }
            Measure-CommandLine $exe.es '-instance ggb -get-everything-version' {
                param($word) "-instance ggb -n $limit $word"
            } $count
            Write-Memory 'everything'
        }
    } finally {
        if (-not $process.HasExited) { [void] (Invoke-Tool $exe.es '-instance ggb -exit' 30) }
        if (-not $process.WaitForExit(10000)) { $process.Kill() }
    }
}

# --- Run them, then clean up whatever happened. ---
try {
    $order = 'Ours', 'Everything', 'Uffs', 'Neutrasearch'
    foreach ($round in 1, 2) {
        foreach ($name in $order) {
            # One tool failing shouldn't lose the others' results.
            try { & "Test-$name" $round ($round -eq 2) } catch { Write-Log "$name, round $round failed: $_" }
            Stop-Leftover
        }
        [Array]::Reverse($order)
    }
} finally {
    $env:UFFS_NO_AUTOSTART = $null
    Stop-Leftover
    # These didn't exist before, so the tools made them. Junctions are never followed.
    foreach ($path in @($work) + $leftovers) {
        if (-not (Test-Path -LiteralPath $path)) { continue }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { Write-Log "left alone, because it is a link: $path"; continue }
        Remove-Item -LiteralPath $path -Recurse -Force -Confirm:$false -ErrorAction SilentlyContinue
    }
    $left = @(@($work) + $leftovers | Where-Object { Test-Path -LiteralPath $_ })
    $still = @(Get-Process -Name $programs -ErrorAction SilentlyContinue)
    if ($left) { Write-Log "could not delete: $($left -join ', ')" } else { Write-Log 'All indexes and tool folders deleted.' }
    if ($still) { Write-Log "still running: $($still.Name -join ', ')" } else { Write-Log 'All tools closed.' }
}
Write-Log 'Finished.'
