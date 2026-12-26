# Writes update.txt, by which the app recognises a new version. The secret key comes from GGB_UPDATE_KEY.
param(
    [Parameter(Mandatory)] [string] $Setup,
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $Out,
    [string] $Public
)
$ErrorActionPreference = 'Stop'
if (-not $Public) { $Public = Join-Path $PSScriptRoot 'update-key.txt' }
if (-not $env:GGB_UPDATE_KEY) { throw 'GGB_UPDATE_KEY is empty. Add it to the secrets of the repository.' }
$hash = (Get-FileHash $Setup -Algorithm SHA256).Hash.ToLower()
$text = "ggbrowser update 1`nversion $Version`nsize $((Get-Item $Setup).Length)`nsha256 $hash`n"
$bytes = [Text.Encoding]::ASCII.GetBytes($text)
$blob = [Convert]::FromBase64String($env:GGB_UPDATE_KEY.Trim())
$key = [Security.Cryptography.CngKey]::Import($blob, [Security.Cryptography.CngKeyBlobFormat]::EccPrivateBlob)
$signer = New-Object Security.Cryptography.ECDsaCng $key
$sha256 = [Security.Cryptography.HashAlgorithmName]::SHA256
$signature = $signer.SignData($bytes, $sha256)

# With the key that the app has, not with the one that signed.
$point = (Get-Content $Public -Raw).Trim()
$known = [byte[]] (0x45, 0x43, 0x53, 0x31, 32, 0, 0, 0) + [byte[]] (0..63 | ForEach-Object {
    [Convert]::ToByte($point.Substring(2 * $_, 2), 16)
})
$known = [Security.Cryptography.CngKey]::Import($known, [Security.Cryptography.CngKeyBlobFormat]::EccPublicBlob)
if (-not (New-Object Security.Cryptography.ECDsaCng $known).VerifyData($bytes, $signature, $sha256)) {
    throw 'GGB_UPDATE_KEY does not belong to the key in the app'
}
[IO.File]::WriteAllText($Out, [BitConverter]::ToString($signature).Replace('-', '').ToLower() + "`n" + $text)
"Signed $Version ($hash)"
