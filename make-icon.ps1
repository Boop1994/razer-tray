# Generates the app icon set from assets\snake-source.jpg — the user-provided
# triple-snake emblem (blue->purple gradient on a flat white background).
#
#   assets\snake-1200.png         keyed master preview, 1200x1200, transparent
#   assets\razer-snake-256.png    master preview PNG
#   assets\icon.ico               16..256 multi-size icon (BMP DIB entries)
#   assets\tray_icon.rgba         32x32 raw RGBA for tray.rs include_bytes!
#
# White background -> alpha: per-pixel distance-from-white drives a soft alpha
# ramp (kills the JPEG noise floor on the flat background), and semi-transparent
# edge pixels are de-fringed so no white halo shows on dark taskbar themes.
#
# Run: powershell -ExecutionPolicy Bypass -File make-icon.ps1
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$repo = Split-Path -Parent $MyInvocation.MyCommand.Path
$assets = Join-Path $repo "assets"
New-Item -ItemType Directory -Force -Path $assets | Out-Null

$srcPath = Join-Path $assets "snake-source.jpg"

# ---- load + normalise to 32bppArgb ------------------------------------------
$src = New-Object System.Drawing.Bitmap($srcPath)
$bmp = New-Object System.Drawing.Bitmap($src.Width, $src.Height, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.DrawImage($src, 0, 0, $src.Width, $src.Height)
$g.Dispose()
$src.Dispose()

# ---- key out the white background (in place, BGRA order) --------------------
$rect = New-Object System.Drawing.Rectangle(0, 0, $bmp.Width, $bmp.Height)
$fmt = [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
$data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadWrite, $fmt)
$px = New-Object byte[] ($data.Stride * $bmp.Height)
[System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $px, 0, $px.Length)

$LO = 8    # at/below this distance-from-white: fully transparent
$HI = 40   # at/above this: fully opaque; between = soft ramp
for ($i = 0; $i -lt $px.Length; $i += 4) {
    $b = $px[$i]; $gr = $px[$i + 1]; $r = $px[$i + 2]
    $mn = [Math]::Min([Math]::Min($r, $gr), $b)
    $d = 255 - $mn
    $a = 0
    if ($d -gt $LO) {
        $a = if ($d -ge $HI) { 255 } else { [int](($d - $LO) * 255 / ($HI - $LO)) }
    }
    $px[$i + 3] = [byte]$a
    if ($a -gt 0 -and $a -lt 255) {
        # de-fringe: undo the white blend so edges don't glow on dark themes
        $t = $a / 255.0
        $px[$i]     = [byte][Math]::Max(0, [Math]::Min(255, [int](($b  - 255 * (1 - $t)) / $t)))
        $px[$i + 1] = [byte][Math]::Max(0, [Math]::Min(255, [int](($gr - 255 * (1 - $t)) / $t)))
        $px[$i + 2] = [byte][Math]::Max(0, [Math]::Min(255, [int](($r  - 255 * (1 - $t)) / $t)))
    }
}
[System.Runtime.InteropServices.Marshal]::Copy($px, 0, $data.Scan0, $px.Length)
$bmp.UnlockBits($data)

# NOTE: no badge. An earlier revision painted a near-black rounded square
# behind the emblem; the user reported the black background as unwanted
# (2026-12-29). The keyed emblem alone (blue->purple gradient on full
# transparency) is the icon everywhere now: tray, exe, desktop, Start menu.

# ---- keyed master preview ----------------------------------------------------
$bmp.Save((Join-Path $assets "snake-1200.png"), [System.Drawing.Imaging.ImageFormat]::Png)

# ---- helpers ----------------------------------------------------------------
function Get-Scaled([System.Drawing.Bitmap]$srcBmp, [int]$size) {
    $b = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $gg = [System.Drawing.Graphics]::FromImage($b)
    $gg.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $gg.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $gg.DrawImage($srcBmp, 0, 0, $size, $size)
    $gg.Dispose()
    return $b
}

# ICO entries want bottom-up 32bpp DIB + an (all-zero) AND mask.
# NOTE: functions must `return ,$bytes` — a bare byte[] return gets
# enumerated element-by-element into the pipeline.
function Get-DibBytes([System.Drawing.Bitmap]$b) {
    $s = $b.Width
    $ms = New-Object System.IO.MemoryStream
    $w = New-Object System.IO.BinaryWriter($ms)
    $w.Write([uint32]40); $w.Write([int]$s); $w.Write([int]($s * 2))
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]0)
    $w.Write([uint32]0); $w.Write([uint32]0); $w.Write([uint32]0); $w.Write([uint32]0)
    for ($y = $s - 1; $y -ge 0; $y--) {           # DIB rows are bottom-up
        for ($x = 0; $x -lt $s; $x++) {
            $c = $b.GetPixel($x, $y)
            $w.Write([byte]$c.B); $w.Write([byte]$c.G); $w.Write([byte]$c.R); $w.Write([byte]$c.A)
        }
    }
    $maskRow = [int](($s + 31) / 32) * 4
    $mask = New-Object byte[] ($maskRow * $s)     # fully opaque: AND mask all zero
    $w.Write($mask)
    $w.Flush()
    return , $ms.ToArray()
}

# ---- 256 preview + multi-size ICO --------------------------------------------
$bmp256 = Get-Scaled $bmp 256
$bmp256.Save((Join-Path $assets "razer-snake-256.png"), [System.Drawing.Imaging.ImageFormat]::Png)

$sizes = @(16, 24, 32, 48, 64, 128, 256)
$blobs = @()
foreach ($s in $sizes) {
    $small = Get-Scaled $bmp $s
    $dib = Get-DibBytes $small
    $blobs += , @{ S = $s; D = $dib }
    Write-Host ("  size {0}: {1} bytes" -f $s, $dib.Length)
    $small.Dispose()
}
$icoMs = New-Object System.IO.MemoryStream
$icoW = New-Object System.IO.BinaryWriter($icoMs)
$icoW.Write([uint16]0); $icoW.Write([uint16]1); $icoW.Write([uint16]$blobs.Count)
$offset = 6 + 16 * $blobs.Count
foreach ($b in $blobs) {
    $s = $b.S
    $wbyte = if ($s -ge 256) { 0 } else { $s }
    $icoW.Write([byte]$wbyte); $icoW.Write([byte]$wbyte)   # width/height (0 = 256)
    $icoW.Write([byte]0); $icoW.Write([byte]0)             # colors / reserved
    $icoW.Write([uint16]1); $icoW.Write([uint16]32)        # planes / bit count
    $icoW.Write([uint32]$b.D.Length); $icoW.Write([uint32]$offset)
    $offset += $b.D.Length
}
foreach ($b in $blobs) { $icoW.Write($b.D) }
$icoW.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $assets "icon.ico"), $icoMs.ToArray())

# ---- raw RGBA for the tray (32x32, top-down) --------------------------------
$tray = Get-Scaled $bmp 32
$rgba = New-Object byte[] (32 * 32 * 4)
for ($y = 0; $y -lt 32; $y++) {
    for ($x = 0; $x -lt 32; $x++) {
        $c = $tray.GetPixel($x, $y)
        $i = ($y * 32 + $x) * 4
        $rgba[$i] = $c.R; $rgba[$i+1] = $c.G; $rgba[$i+2] = $c.B; $rgba[$i+3] = $c.A
    }
}
[System.IO.File]::WriteAllBytes((Join-Path $assets "tray_icon.rgba"), $rgba)
$tray.Dispose(); $bmp256.Dispose(); $bmp.Dispose()

Write-Host ("Wrote snake-1200.png ({0} bytes)" -f (Get-Item (Join-Path $assets "snake-1200.png")).Length)
Write-Host ("Wrote razer-snake-256.png ({0} bytes)" -f (Get-Item (Join-Path $assets "razer-snake-256.png")).Length)
Write-Host ("Wrote icon.ico ({0} bytes)" -f (Get-Item (Join-Path $assets "icon.ico")).Length)
Write-Host ("Wrote tray_icon.rgba ({0} bytes)" -f (Get-Item (Join-Path $assets "tray_icon.rgba")).Length)