# Makes the key that signs updates. The secret half must never get into the repository. The app has the public half,
# so without the secret half nobody can update the versions that people already have.
param(
    [Parameter(Mandatory)] [string] $Secret,
    [string] $Public
)
$ErrorActionPreference = 'Stop'
if (-not $Public) { $Public = Join-Path $PSScriptRoot 'update-key.txt' }
if (Test-Path $Secret) { throw "$Secret is there already" }
$make = New-Object Security.Cryptography.CngKeyCreationParameters
$make.ExportPolicy = 'AllowPlaintextExport'
# Without a name, so that Windows does not keep it. $null would become an empty name, and Windows keeps that one.
$key = [Security.Cryptography.CngKey]::Create([Security.Cryptography.CngAlgorithm]::ECDsaP256, [NullString]::Value, $make)
$blob = $key.Export([Security.Cryptography.CngKeyBlobFormat]::EccPrivateBlob)
[IO.File]::WriteAllText($Secret, [Convert]::ToBase64String($blob))
# After 8 bytes about the kind of key come X and Y.
[IO.File]::WriteAllText($Public, [BitConverter]::ToString($blob, 8, 64).Replace('-', '').ToLower() + "`n")
"The secret key is in $Secret. Keep a copy somewhere safe."
