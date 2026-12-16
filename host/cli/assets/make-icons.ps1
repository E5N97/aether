# Builds the Windows icons from the app icon art (run again when the art changes):
#   aether.ico       exe / taskbar / Explorer / UAC icon, and the tray icon while idle
#   aether-live.ico  tray icon while a device is connected (green dot)
# Sizes 16 20 24 32 40 48 64 256, PNG-compressed entries (Windows Vista+).
#   powershell -NoProfile -ExecutionPolicy Bypass -File host\cli\assets\make-icons.ps1
param(
    [string]$Source = (Join-Path $PSScriptRoot '..\..\..\client\iPadOS\tools\icon\AppIcon-1024.png'),
    [string]$OutDir = $PSScriptRoot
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
    # The art is already a rounded square with transparent corners: just scale it.
    $attr = New-Object System.Drawing.Imaging.ImageAttributes
    $attr.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY) # no dark fringe at the edges
    $g.DrawImage($src, (New-Object System.Drawing.Rectangle 0, 0, $size, $size), 0, 0, $src.Width, $src.Height, [System.Drawing.GraphicsUnit]::Pixel, $attr)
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
