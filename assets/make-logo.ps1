# Draws the logo: logo.png for the new tab page, icon.ico for Windows. Run after changing it.
Add-Type -AssemblyName System.Drawing
function New-Logo([int]$Size) {
    $big = 1024
    $b = New-Object Drawing.Bitmap $big, $big
    $g = [Drawing.Graphics]::FromImage($b)
    $g.SmoothingMode = 'AntiAlias'
    $path = New-Object Drawing.Drawing2D.GraphicsPath
    $m = 24; $d = 520; $e = $big - $m - $d
    $path.AddArc($m, $m, $d, $d, 180, 90); $path.AddArc($e, $m, $d, $d, 270, 90)
    $path.AddArc($e, $e, $d, $d, 0, 90); $path.AddArc($m, $e, $d, $d, 90, 90); $path.CloseFigure()
    $from = [Drawing.Color]::FromArgb(255, 226, 106, 106); $to = [Drawing.Color]::FromArgb(255, 242, 184, 98)
    $fill = New-Object Drawing.Drawing2D.LinearGradientBrush (New-Object Drawing.Point 0, 0), (New-Object Drawing.Point $big, $big), $from, $to
    $g.FillPath($fill, $path)
    $g.SetClip($path)
    # Small sizes get fewer, thicker strokes, or they turn to mush.
    $small = $Size -le 24
    $pen = New-Object Drawing.Pen ([Drawing.Color]::White), $(if ($small) { 118 } else { 78 })
    $pen.StartCap = 'Round'; $pen.EndCap = 'Round'
    $curves = if ($small) {
        , @(230, 500, 400, 590, 600, 520, 760, 270)
        , @(330, 780, 480, 830, 660, 770, 790, 580)
    } else {
        , @(-20, 470, 140, 560, 330, 540, 440, 390)
        , @(560, 480, 680, 430, 740, 330, 745, 200)
        , @(280, 700, 410, 760, 540, 720, 610, 600)
        , @(650, 850, 760, 810, 840, 730, 880, 610)
    }
    foreach ($c in $curves) { $g.DrawBezier($pen, $c[0], $c[1], $c[2], $c[3], $c[4], $c[5], $c[6], $c[7]) }
    if (-not $small) { $g.FillEllipse([Drawing.Brushes]::White, 262, 200, 96, 96) }
    $out = New-Object Drawing.Bitmap $Size, $Size
    $h = [Drawing.Graphics]::FromImage($out)
    $h.InterpolationMode = 'HighQualityBicubic'; $h.PixelOffsetMode = 'HighQuality'
    $h.DrawImage($b, 0, 0, $Size, $Size)
    $g.Dispose(); $h.Dispose(); $b.Dispose()
    $out
}
function Get-Png($Bitmap) { $m = New-Object IO.MemoryStream; $Bitmap.Save($m, [Drawing.Imaging.ImageFormat]::Png); , $m.ToArray() }

[IO.File]::WriteAllBytes("$PSScriptRoot\logo.png", (Get-Png (New-Logo 192)))
$sizes = 16, 20, 24, 32, 48, 64, 256
$images = foreach ($n in $sizes) { , (Get-Png (New-Logo $n)) }
$ico = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter $ico
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$at = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $n = $sizes[$i] % 256
    $w.Write([byte]$n); $w.Write([byte]$n); $w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$images[$i].Length); $w.Write([uint32]$at); $at += $images[$i].Length
}
foreach ($p in $images) { $w.Write([byte[]]$p) }
[IO.File]::WriteAllBytes("$PSScriptRoot\icon.ico", $ico.ToArray())