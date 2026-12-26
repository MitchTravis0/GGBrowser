# Follows the change journal of the Windows drive, where that needs administrator rights.
# Start it from a PowerShell window opened from the Start menu with "Run as administrator", not from
# the Claude app.
#
# It makes one new folder in $Out, changes thousands of small files in there, and deletes it again.
# Everything else on the drive is only read. To $Out it also writes a log, which holds totals but no
# file names, and saved indexes with details of the differences, which hold real file names.
param(
    [string] $Bench = "$env:USERPROFILE\.cache\ggbrowser-target\admin\release\ggb-bench.exe",
    [string] $Out = "$env:USERPROFILE\.cache\ggbrowser-target\data\admin",
    [int] $Steps = 6000
)
$log = Join-Path $Out 'journal-test.log'
function Write-Log($text) { $text | Out-File $log -Append -Encoding utf8; $text | Out-Host }
function Invoke-Bench($title) {
    Write-Log "== $title"
    Write-Log (& $Bench @args 2>&1 | ForEach-Object { "$_" })
    Write-Log "exit $LASTEXITCODE"
}
function File($name) { Join-Path $Out $name }
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'Please run this from a PowerShell window opened with "Run as administrator".'
    exit 1
}
if (-not (Test-Path $Bench) -or -not (Test-Path $Out)) {
    Write-Host "Can't find $Bench or $Out."
    exit 1
}
'' | Out-File $log -Encoding utf8
$folder = File 'journal-files'
Invoke-Bench 'follow' follow --folder $folder --save $Out --steps $Steps
# The drive keeps changing. What differs from the scan both before and after it is worth a look.
foreach ($when in 'before', 'after') {
    $index = File "follow-$when.ggb"
    if (Test-Path $index) {
        Invoke-Bench "index just $when a new scan, against that scan" compare --details (File "follow-$when.txt") $index (File 'follow-scan.ggb')
    }
}
Write-Log "test folder left behind: $(Test-Path $folder)"
Write-Log 'finished'
Write-Host 'Finished.'
