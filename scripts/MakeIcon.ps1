# Rebuild the Windows icon with Windows PowerShell and System.Drawing.
using namespace System.Drawing
using namespace System.Drawing.Drawing2D
using namespace System.Drawing.Imaging

[CmdletBinding()]
param([string]$OutputPath)

$ErrorActionPreference = 'Stop'
if (!$OutputPath) { $OutputPath = Join-Path $PSScriptRoot '..\Desktop\Orbit.ico' }
Add-Type -AssemblyName System.Drawing

function New-Tile([single]$inset, [single]$radius) {
    $p = [GraphicsPath]::new()
    $d = 2 * $radius
    $far = 256 - $inset - $d
    $p.AddArc($inset, $inset, $d, $d, 180, 90)
    $p.AddArc($far, $inset, $d, $d, 270, 90)
    $p.AddArc($far, $far, $d, $d, 0, 90)
    $p.AddArc($inset, $far, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

function Draw-Slice($g, $inner, $outer, $start, $end, $gap, $rgb, $lift) {
    # Different angular offsets on the two circles keep the cuts parallel.
    $a = [Math]::Asin($gap / (2 * $outer)) * 180 / [Math]::PI
    $b = [Math]::Asin($gap / (2 * $inner)) * 180 / [Math]::PI
    $path = [GraphicsPath]::new()
    $path.AddArc((128-$outer), (128-$outer), (2*$outer), (2*$outer), ($start+$a), ($end-$start-2*$a))
    $path.AddArc((128-$inner), (128-$inner), (2*$inner), (2*$inner), ($end-$b), ($start-$end+2*$b))
    $path.CloseFigure()
    $base = [Color]::FromArgb(255, ($rgb -shr 16), (($rgb -shr 8) -band 255), ($rgb -band 255))
    $light = [Color]::FromArgb((255-((255-$base.R)* (1-$lift))),
        (255-((255-$base.G)*(1-$lift))), (255-((255-$base.B)*(1-$lift))))
    $brush = [LinearGradientBrush]::new($path.GetBounds(), $light, $base, [single]65)
    try { $g.FillPath($brush, $path) }
    finally { $brush.Dispose(); $path.Dispose() }
}

# Degrees clockwise from three o'clock. Each successive row subdivides its
# parent sectors. Negative endpoints mark empty space at the branch tips.
$families = @(
    @{ Start=-90; End=20; Color=0x248AFF; Cuts=@(@(48,78,110), @(28,48,66,78,103,110), @(15,28,40,48,-66,78,94,103,-110)) }
    @{ Start=20; End=88; Color=0x717BFF; Cuts=@(@(40,68), @(24,40,60,68), @(14,24,-40,53,60,-68)) }
    @{ Start=88; End=150; Color=0xA065FF; Cuts=@(@(21,62), @(21,47,62), @(-21,36,47,55,62)) }
    @{ Start=150; End=199; Color=0x34E2B0; Cuts=@(@(32,49), @(19,32,49), @(11,19,32,-49)) }
    @{ Start=199; End=270; Color=0x00C5EE; Cuts=@(@(19,50,71), @(19,38,50,71), @(12,19,-38,50,64,71)) }
)

function Draw-Icon($g, $size) {
    $bounds = [RectangleF]::new(0, 0, 256, 256)
    $rim = New-Tile 4 56
    $face = New-Tile 5.6 54.4
    $edge = [LinearGradientBrush]::new($bounds, [Color]::FromArgb(92,99,115), [Color]::FromArgb(8,9,14), [single]85)
    $fill = [LinearGradientBrush]::new($bounds, [Color]::FromArgb(43,46,55), [Color]::FromArgb(14,15,21), [single]65)
    try {
        $g.FillPath($edge, $rim)
        $g.FillPath($fill, $face)
    } finally { $edge.Dispose(); $fill.Dispose(); $face.Dispose(); $rim.Dispose() }

    # Keep each band legible in title bars and at fractional display scales.
    if ($size -le 24) { $radii = 36, 78, 115 }
    elseif ($size -le 48) { $radii = 34, 67, 93, 112 }
    else { $radii = 32, 61, 83, 100, 111 }
    $gap = [Math]::Max(2.8, 196.0 / $size)
    foreach ($f in $families) {
        for ($ring = 0; $ring -lt $radii.Count - 1; $ring++) {
            $outer = $radii[$ring+1] - $gap * 0.85
            $left = $f.Start
            $ends = if ($ring -eq 0) { $f.End - $left } else { $f.Cuts[$ring-1] }
            $index = 0
            foreach ($cut in $ends) {
                $right = $f.Start + [Math]::Abs($cut)
                if ($cut -gt 0) {
                    $lift = 0.17 + 0.065 * $ring + 0.12 * ($index % 2)
                    Draw-Slice $g $radii[$ring] $outer $left $right $gap $f.Color $lift
                }
                $left = $right
                $index++
            }
        }
    }
}

function Get-PngFrame([int]$size) {
    $canvas = [Bitmap]::new(1024, 1024, [PixelFormat]::Format32bppPArgb)
    $frame = [Bitmap]::new($size, $size, [PixelFormat]::Format32bppArgb)
    $source = [Graphics]::FromImage($canvas)
    $target = [Graphics]::FromImage($frame)
    $stream = [IO.MemoryStream]::new()
    try {
        $source.ScaleTransform(4, 4)
        $source.SmoothingMode = [SmoothingMode]::AntiAlias
        Draw-Icon $source $size
        $target.InterpolationMode = [InterpolationMode]::HighQualityBicubic
        $target.PixelOffsetMode = [PixelOffsetMode]::Half
        $target.DrawImage($canvas, 0, 0, $size, $size)
        $frame.Save($stream, [ImageFormat]::Png)
        return ,$stream.ToArray()
    } finally {
        $stream.Dispose(); $target.Dispose(); $source.Dispose()
        $frame.Dispose(); $canvas.Dispose()
    }
}

$sizes = 16, 20, 24, 32, 40, 48, 64, 80, 96, 128, 256
$frames = foreach ($size in $sizes) { Get-PngFrame $size }
$writer = [IO.BinaryWriter]::new([IO.File]::Create($OutputPath))
try {
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $dimension = [byte]($sizes[$i] % 256)
        $writer.Write([byte[]]@($dimension, $dimension, 0, 0))
        $writer.Write([uint16]1)
        $writer.Write([uint16]32)
        $writer.Write([uint32]$frames[$i].Length)
        $writer.Write([uint32]$offset)
        $offset += $frames[$i].Length
    }
    foreach ($frame in $frames) { $writer.Write([byte[]]$frame) }
} finally { $writer.Dispose() }
