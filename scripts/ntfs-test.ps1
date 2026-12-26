# Times the NTFS file table against the ordinary folder walk, and saves both results to compare.
# Must run as administrator, from a terminal that was not started by a packaged (MSIX) app such as
# the Claude app: Windows refuses raw reads there on some drives, and shows altered folders.
#
# It only reads from the drives being tested. To $Out it writes a log, which holds totals but no
# file names, and the saved indexes, which hold real file names.
param(
    [Parameter(Mandatory)] [string] $Bench,
    [Parameter(Mandatory)] [string] $Out,
    [string[]] $Drives = @('C')
)
$log = Join-Path $Out 'ntfs-test.log'
function Write-Log($text) { $text | Out-File $log -Append -Encoding utf8 }
function Invoke-Scan($method, $threads, $kb, $drive, $name) {
    Write-Log "== $drive $method, $threads threads, $kb KB -> $name"
    $lines = & $Bench scan --method $method --threads $threads --buffer-kb $kb --out (Join-Path $Out "$name.ggb") "${drive}:\" 2>&1
    Write-Log ($lines | ForEach-Object { "$_" })
    Write-Log "exit $LASTEXITCODE"
    return $LASTEXITCODE -eq 0
}
'' | Out-File $log -Encoding utf8
# Started with -File, "C,E" arrives as one piece of text.
$Drives = $Drives -split ','
try {
    $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    Write-Log "administrator: $($me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))"
    foreach ($drive in $Drives) {
        # The drive changes while this runs. Reading the table before and after the walk shows
        # which differences come from that.
        # Only the first run can be slowed by waiting for the disk, so it uses the likeliest settings.
        $hdd = (Get-PhysicalDisk -DeviceNumber (Get-Partition -DriveLetter $drive).DiskNumber).MediaType -eq 'HDD'
        if (-not (Invoke-Scan table $(if ($hdd) { 1 } else { 8 }) 1024 $drive "$drive-table1")) { continue }
        foreach ($threads in 1, 4, 16) {
            foreach ($kb in 256, 4096) {
                [void](Invoke-Scan table $threads $kb $drive "$drive-timing")
            }
        }
        # On a hard disk the walk takes far too long to repeat here.
        if (-not $hdd) { [void](Invoke-Scan walk 16 256 $drive "$drive-walk") }
        [void](Invoke-Scan table 8 1024 $drive "$drive-table2")
    }
} catch {
    Write-Log "script error: $_"
} finally {
    Write-Log 'finished'
}
