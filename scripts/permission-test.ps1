# Checks that filtering the NTFS file table by permissions gives what this user can really browse to.
# Run it from an ordinary PowerShell window, NOT as administrator, and not from the Claude app. It
# opens one administrator prompt, for reading the file tables.
#
# It only reads from the drives being tested. To $Out it writes a log, which holds totals but no
# file names, and other files, which hold real file names and folder permissions.
param(
    [Parameter(Mandatory)] [string] $Bench,
    [Parameter(Mandatory)] [string] $Out,
    # Compared with an ordinary walk.
    [string] $Compare = 'C,E',
    # Only read, because walking a hard disk takes too long.
    [string] $ReadOnly = 'G',
    # Used by the script itself for the part that needs administrator rights.
    [switch] $Elevated
)
$log = Join-Path $Out 'permission-test.log'
function Write-Log($text) { $text | Out-File $log -Append -Encoding utf8 }
function Invoke-Bench($title) {
    Write-Log "== $title"
    Write-Log (& $Bench @args 2>&1 | ForEach-Object { "$_" })
    Write-Log "exit $LASTEXITCODE"
}
function File($name) { Join-Path $Out $name }
$compared = $Compare -split ',' | Where-Object { $_ }
$others = $ReadOnly -split ',' | Where-Object { $_ }
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

if ($Elevated) {
    foreach ($d in @($compared) + @($others)) {
        Invoke-Bench "$d table, as administrator: $isAdmin" scan --method table --out (File "$d-table.ggb") --permissions (File "$d-permissions.txt") "${d}:\"
    }
    exit
}
if ($isAdmin) {
    Write-Host 'Please run this from an ordinary PowerShell window, not as administrator.'
    exit 1
}
'' | Out-File $log -Encoding utf8
# The drive changes during the test. Walking before and after shows which differences come from that.
foreach ($d in $compared) { Invoke-Bench "$d walk before" scan --method walk --out (File "$d-walk1.ggb") "${d}:\" }
Write-Host 'Reading the file tables. Please approve the administrator prompt.'
try {
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Bench `"$Bench`" -Out `"$Out`" -Compare `"$Compare`" -ReadOnly `"$ReadOnly`" -Elevated"
    Start-Process powershell.exe -Verb RunAs -Wait -WindowStyle Minimized -ArgumentList $arguments -ErrorAction Stop
} catch {
    Write-Log "administrator part did not run: $_"
    Write-Host "The administrator part did not run: $_"
    exit 1
}
foreach ($d in $compared) { Invoke-Bench "$d walk after" scan --method walk --out (File "$d-walk2.ggb") "${d}:\" }
foreach ($d in @($compared) + @($others)) {
    Invoke-Bench "$d visible" visible --index (File "$d-table.ggb") --permissions (File "$d-permissions.txt") --out (File "$d-visible.ggb")
}
foreach ($d in $compared) {
    foreach ($n in 1, 2) {
        Invoke-Bench "$d visible part of the table, against walk $n" compare --details (File "$d-details$n.txt") (File "$d-visible.ggb") (File "$d-walk$n.ggb")
    }
}
Write-Log 'finished'
Write-Host 'Finished.'
