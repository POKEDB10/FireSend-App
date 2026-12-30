# Packs FireSend for the Microsoft Store: build-msix.ps1 -Programs <folder with firesend.exe and firesend_desktop.exe> -Out <new folder>
# The package is not signed: the Store signs it. Needs the Windows SDK.
param([Parameter(Mandatory)][string]$Programs, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$tauri = Join-Path $repo 'frontend\src-tauri'
$sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $sdk) { throw 'The Windows SDK is missing.' }
if (Test-Path $Out) { throw "$Out exists already." }

# The Store takes no version that begins with 0 and keeps the fourth number for itself: 0.3.16 becomes 1.3.16.0, 1.0.0 becomes 2.0.0.0.
$own = [version](Get-Content "$tauri\tauri.conf.json" -Raw | ConvertFrom-Json).version
$version = '{0}.{1}.{2}.0' -f ($own.Major + 1), $own.Minor, $own.Build

$files = Join-Path $Out 'files'
$assets = (New-Item -ItemType Directory "$files\Assets").FullName
Add-Type -AssemblyName System.Drawing
$logo = [System.Drawing.Image]::FromFile("$tauri\icons\icon.png")
function Save-Picture([string]$name, [int]$width, [int]$height, [int]$size) {
  $picture = New-Object System.Drawing.Bitmap $width, $height
  $draw = [System.Drawing.Graphics]::FromImage($picture)
  $draw.InterpolationMode = 'HighQualityBicubic'; $draw.PixelOffsetMode = 'HighQuality'
  $draw.DrawImage($logo, [int](($width - $size) / 2), [int](($height - $size) / 2), $size, $size)
  $picture.Save("$assets\$name.png", [System.Drawing.Imaging.ImageFormat]::Png)
  $draw.Dispose(); $picture.Dispose()
}
foreach ($scale in 100, 200) {
  $by = $scale / 100
  Save-Picture "StoreLogo.scale-$scale" (50 * $by) (50 * $by) (50 * $by)
  Save-Picture "Square44x44Logo.scale-$scale" (44 * $by) (44 * $by) (44 * $by)
  Save-Picture "Square71x71Logo.scale-$scale" (71 * $by) (71 * $by) (48 * $by)
  Save-Picture "Square150x150Logo.scale-$scale" (150 * $by) (150 * $by) (96 * $by)
  Save-Picture "Square310x310Logo.scale-$scale" (310 * $by) (310 * $by) (192 * $by)
  Save-Picture "Wide310x150Logo.scale-$scale" (310 * $by) (150 * $by) (96 * $by)
}
# The taskbar, the start menu and the file manager take these.
foreach ($size in 16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256) {
  foreach ($form in '', '_altform-unplated', '_altform-lightunplated') { Save-Picture "Square44x44Logo.targetsize-$size$form" $size $size $size }
}
$logo.Dispose()

function Invoke-Sdk([string]$tool) {
  $answer = & (Join-Path $sdk.DirectoryName $tool) @args
  if ($LASTEXITCODE) { $answer | Write-Host; throw "$tool failed." }
}
Invoke-Sdk makepri.exe createconfig /cf "$Out\priconfig.xml" /dq en-US /o
# One resources.pri with everything: the split ones are for bundles.
$config = [xml](Get-Content "$Out\priconfig.xml" -Raw)
$config.resources.packaging | Where-Object { $_ } | ForEach-Object { [void]$config.resources.RemoveChild($_) }
$config.Save((Join-Path (Resolve-Path $Out) 'priconfig.xml'))
Invoke-Sdk makepri.exe new /pr $files /cf "$Out\priconfig.xml" /of "$files\resources.pri" /in POKEDB.FireSend /o

foreach ($exe in 'firesend.exe', 'firesend_desktop.exe') {
  $found = (Get-Item (Join-Path $Programs $exe)).VersionInfo.ProductVersion
  if ($found -ne "$own") { throw "$exe is version $found, not $own." }
  Copy-Item (Join-Path $Programs $exe) $files
}
Copy-Item "$repo\LICENSE" "$files\LICENSE.txt"
(Get-Content "$PSScriptRoot\AppxManifest.xml" -Raw).Replace('Version="VERSION"', "Version=`"$version`"") | Set-Content "$files\AppxManifest.xml" -Encoding UTF8

$package = Join-Path $Out "FireSend-$version-store.msix"
Invoke-Sdk makeappx.exe pack /d $files /p $package /o
Write-Output $package
