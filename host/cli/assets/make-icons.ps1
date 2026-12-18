# Builds the Windows icons from the app icon art (run again when the art changes):
#   aether.ico       exe / taskbar / Explorer / UAC icon, and the tray icon while idle
#   aether-live.ico  tray icon while a device is connected (green dot)
# Sizes 16 20 24 32 40 48 64 256, PNG-compressed entries (Windows Vista+).
#   powershell -NoProfile -ExecutionPolicy Bypass -File host\cli\assets\make-icons.ps1
param(
    [string]$Source = (Join-Path $PSScriptRoot '..\..\..\client\iPadOS\tools\icon\AppIcon-1024.png'),
    [string]$OutDir = $PSScriptRoot,
    # Square of the art to use, as a fraction of its width, centred on the phoenix: the iOS tile
    # leaves a wide margin that turns the bird into a few pixels at tray size, so Windows zooms in.
    [double]$Zoom = 0.83,
    [double]$CentreX = 0.5, [double]$CentreY = 0.493
)
Add-Type -AssemblyName System.Drawing
$src = [System.Drawing.Image]::FromFile((Resolve-Path $Source))
$sizes = 16, 20, 24, 32, 40, 48, 64, 256

function New-Frame([int]$size, [bool]$live) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.PixelOffsetMode = 'HighQuality'
    $g.Clear([System.Drawing.Color]::Transparent)
    # Zoomed square of the art, then re-cut to a rounded tile (anti-aliased edge via FillPath).
    $side = $src.Width * $Zoom
    $sx = $src.Width * $CentreX - $side / 2; $sy = $src.Height * $CentreY - $side / 2
    $tile = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $tg = [System.Drawing.Graphics]::FromImage($tile)
    $tg.InterpolationMode = 'HighQualityBicubic'; $tg.PixelOffsetMode = 'HighQuality'
    $attr = New-Object System.Drawing.Imaging.ImageAttributes
    $attr.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY) # no dark fringe at the edges
    if ($size -le 32) {
        # Tray / dialog sizes: lift the blues so the phoenix still reads at a few pixels.
        $k = [single]1.25
        $cm = New-Object System.Drawing.Imaging.ColorMatrix
        $cm.Matrix00 = $k; $cm.Matrix11 = $k; $cm.Matrix22 = $k
        $attr.SetColorMatrix($cm)
    }
    $tg.DrawImage($src, (New-Object System.Drawing.Rectangle 0, 0, $size, $size), $sx, $sy, $side, $side, [System.Drawing.GraphicsUnit]::Pixel, $attr)
    $tg.Dispose()
    $r = [Math]::Max(2.0, $size * 0.22); $d = 2 * $r; $e = $size - 0.5
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.AddArc(0, 0, $d, $d, 180, 90); $path.AddArc($e - $d, 0, $d, $d, 270, 90)
    $path.AddArc($e - $d, $e - $d, $d, $d, 0, 90); $path.AddArc(0, $e - $d, $d, $d, 90, 90); $path.CloseFigure()
    $g.FillPath((New-Object System.Drawing.TextureBrush $tile), $path)
    $path.Dispose(); $tile.Dispose()
    if ($live) {
        # Green "connected" dot, bottom right, with a dark ring so it reads on any taskbar.
        $dot = [Math]::Max(7.0, $size * 0.46)
        $x = $size - $dot
        $y = $size - $dot
        $g.FillEllipse((New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 16, 24, 40))), $x, $y, $dot, $dot)
        $ring = [Math]::Max(1.2, $dot * 0.14)
        $g.FillEllipse((New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 52, 211, 153))), $x + $ring, $y + $ring, $dot - 2 * $ring, $dot - 2 * $ring)
    }
    $g.Dispose(); $attr.Dispose()
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    , $ms.ToArray()
}

function Write-Ico([string]$file, [bool]$live) {
    $frames = foreach ($s in $sizes) { , (New-Frame $s $live) }
    $out = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter $out
    $bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $s = $sizes[$i]; $data = $frames[$i]
        $dim = if ($s -ge 256) { 0 } else { $s }
        $bw.Write([byte]$dim); $bw.Write([byte]$dim); $bw.Write([byte]0); $bw.Write([byte]0)
        $bw.Write([uint16]1); $bw.Write([uint16]32)
        $bw.Write([uint32]$data.Length); $bw.Write([uint32]$offset)
        $offset += $data.Length
    }
    foreach ($data in $frames) { $bw.Write([byte[]]$data) }
    $bw.Flush()
    [System.IO.File]::WriteAllBytes($file, $out.ToArray())
    "wrote $file ($($out.Length) bytes)"
}

Write-Ico (Join-Path $OutDir 'aether.ico') $false
Write-Ico (Join-Path $OutDir 'aether-live.ico') $true
$src.Dispose()
