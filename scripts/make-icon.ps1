# Draws assets/logo.svg's shapes as assets/icon.ico (Windows) and assets/icon.png (window, README).
# Change the shapes in both places.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$assets = Join-Path (Split-Path $PSScriptRoot) 'assets'

function New-Picture([int] $Size) {
    $picture = New-Object Drawing.Bitmap $Size, $Size
    $g = [Drawing.Graphics]::FromImage($picture)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'HighQuality'
    $g.ScaleTransform($Size / 64, $Size / 64)
    $folder = New-Object Drawing.Drawing2D.GraphicsPath
    $folder.AddArc(4, 8, 14, 14, 180, 90)
    $folder.AddArc(15.5, 8, 14, 14, 270, 45)
    $folder.AddLine(27.5, 10.1, 32, 14.6)
    $folder.AddArc(46, 14.6, 14, 14, 270, 90)
    $folder.AddArc(46, 42, 14, 14, 0, 90)
    $folder.AddArc(4, 42, 14, 14, 90, 90)
    $folder.CloseFigure()
    $g.FillPath((New-Object Drawing.SolidBrush ([Drawing.ColorTranslator]::FromHtml('#0b7565'))), $folder)
    $white = New-Object Drawing.Pen ([Drawing.Color]::White), 6
    $white.StartCap = $white.EndCap = 'Round'
    $g.DrawLine($white, 38.5, 41.5, 46, 49)
    $g.FillEllipse([Drawing.Brushes]::White, 16.5, 19.5, 27, 27)
    $glass = New-Object Drawing.SolidBrush ([Drawing.ColorTranslator]::FromHtml('#5fd3b9'))
    $g.FillEllipse($glass, 21.5, 24.5, 17, 17)
    $g.Dispose()
    $stream = New-Object IO.MemoryStream
    $picture.Save($stream, [Drawing.Imaging.ImageFormat]::Png)
    , $stream.ToArray()
}

[IO.File]::WriteAllBytes("$assets\icon.png", (New-Picture 256))
$sizes = 16, 20, 24, 32, 40, 48, 64, 128, 256
$pictures = $sizes | ForEach-Object { , (New-Picture $_) }
$out = New-Object IO.BinaryWriter ([IO.File]::Create("$assets\icon.ico"))
$out.Write([uint16]0); $out.Write([uint16]1); $out.Write([uint16]$sizes.Count)
$at = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $side = [byte]($sizes[$i] % 256)
    $out.Write($side); $out.Write($side); $out.Write([uint16]0)
    $out.Write([uint16]1); $out.Write([uint16]32)
    $out.Write([uint32]$pictures[$i].Length); $out.Write([uint32]$at)
    $at += $pictures[$i].Length
}
foreach ($picture in $pictures) { $out.Write([byte[]]$picture) }
$out.Dispose()
