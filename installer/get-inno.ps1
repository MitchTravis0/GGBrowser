# Puts Inno Setup into a folder, for GitHub's builds. The checksum keeps a changed download out.
param([Parameter(Mandatory)] [string] $Folder)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$setup = Join-Path ([IO.Path]::GetTempPath()) 'innosetup-7.1.1-x64.exe'
Invoke-WebRequest 'https://github.com/jrsoftware/issrc/releases/download/is-7_1_1/innosetup-7.1.1-x64.exe' -OutFile $setup -UseBasicParsing
if ((Get-FileHash $setup).Hash -ne '8A5A6711C3766A6E5FB74F280BA0E3551E719CE94538D901FDBD1F8F9920B3F0') { throw 'the download is not the expected one' }
$run = Start-Process $setup -ArgumentList '/VERYSILENT', '/CURRENTUSER', '/SUPPRESSMSGBOXES', '/NORESTART', '/NOICONS', "/DIR=`"$Folder`"" -Wait -PassThru
if ($run.ExitCode) { throw "Inno Setup ended with $($run.ExitCode)" }
