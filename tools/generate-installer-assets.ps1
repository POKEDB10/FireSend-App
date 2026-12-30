# Makes the icon of the setup from the app's picture. Its extra sizes are the logo in the setup window at each display scale.
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
$tauri = Join-Path (Split-Path -Parent $PSScriptRoot) "frontend/src-tauri"
$logo = [System.Drawing.Image]::FromFile((Join-Path $tauri "icons/icon.png"))
$sizes = 16, 20, 24, 32, 40, 48, 64, 88, 110, 132, 154, 176, 220, 256
$pictures = foreach ($size in $sizes) {
  $bitmap = New-Object System.Drawing.Bitmap $size, $size
  $g = [System.Drawing.Graphics]::FromImage($bitmap)
  $g.InterpolationMode = "HighQualityBicubic"; $g.PixelOffsetMode = "HighQuality"; $g.CompositingQuality = "HighQuality"
  $edge = New-Object System.Drawing.Imaging.ImageAttributes
  $edge.SetWrapMode("TileFlipXY")
  $g.DrawImage($logo, (New-Object System.Drawing.Rectangle 0, 0, $size, $size), 0, 0, $logo.Width, $logo.Height, "Pixel", $edge)
  $png = New-Object System.IO.MemoryStream
  $bitmap.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
  , $png.ToArray()
}
$out = New-Object System.IO.BinaryWriter ([System.IO.File]::Create((Join-Path $tauri "installer-assets/installer.ico")))
$out.Write([uint16]0); $out.Write([uint16]1); $out.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
  $side = [byte]($sizes[$i] % 256)
  $out.Write($side); $out.Write($side); $out.Write([uint16]0); $out.Write([uint16]1); $out.Write([uint16]32)
  $out.Write([uint32]$pictures[$i].Length); $out.Write([uint32]$offset)
  $offset += $pictures[$i].Length
}
foreach ($picture in $pictures) { $out.Write([byte[]]$picture) }
$out.Close()
