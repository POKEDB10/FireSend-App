# Installs the setup over an earlier release, starts FireSend, removes it: test-setup.ps1 -Setup <file> [-Before <earlier setup>] -Out <folder>
# Only for a throwaway machine: it installs and removes the real product.
param([Parameter(Mandatory)][string]$Setup, [string]$Before, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Only on a throwaway machine of GitHub Actions.' }
New-Item -ItemType Directory -Force $Out | Out-Null
$script:bad = 0
function Test-That([string]$what, [scriptblock]$check) {
  try { $ok = [bool](& $check) } catch { $ok = $false; Write-Host "   $_" }
  if ($ok) { Write-Host "ok: $what" } else { Write-Host "FAILED: $what"; $script:bad++ }
}
function Invoke-Setup([string]$file, [string[]]$options) {
  $run = Start-Process $file -ArgumentList $options -PassThru
  if (-not $run.WaitForExit(180000)) { $run.Kill(); Write-Host '   no end after three minutes'; return $false }
  Write-Host "   $(Split-Path $file -Leaf) $options -> $($run.ExitCode)"; $run.ExitCode -eq 0
}
$folder = "$env:LOCALAPPDATA\FireSend Desktop"
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\FireSend Desktop'
$data = "$env:APPDATA\com.firesend.desktop\firesend-desktop.sqlite"
$version = (Get-Content (Join-Path (Split-Path $PSScriptRoot) 'frontend\src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json).version
if ($Before) {
  Test-That 'the earlier release installs' { (Invoke-Setup $Before '/S') -and (Test-Path "$folder\firesend.exe") }
  & "$folder\firesend.exe" profiles --json | Out-Null
  Start-Process "$folder\firesend_desktop.exe"; Start-Sleep 20
  Get-Process firesend_desktop -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null }; Start-Sleep 3
  Get-Process firesend_desktop -ErrorAction SilentlyContinue | Stop-Process -Force
  Write-Host "   earlier: $((Get-ItemProperty $entry).DisplayVersion), its data: $(Test-Path $data)"
}
$dataBefore = if (Test-Path $data) { (Get-Item $data).CreationTimeUtc }
Test-That 'the setup installs' { Invoke-Setup $Setup '/S' }
Test-That "version $version everywhere" { ((& "$folder\firesend.exe" --version) -match [regex]::Escape($version)) -and (Get-ItemProperty $entry).DisplayVersion -eq $version -and (Get-Item "$folder\firesend_desktop.exe").VersionInfo.ProductVersion -eq $version }
Test-That 'nothing half-installed is left' { -not (Get-ChildItem $folder -Recurse | Where-Object Name -Match 'firesend-(new|old)') }
if ($dataBefore) { Test-That 'the data of the earlier release stays' { (Get-Item $data).CreationTimeUtc -eq $dataBefore } }
Test-That 'the app is in the start menu' { Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\FireSend Desktop.lnk" }
Start-Process "$folder\firesend_desktop.exe"; Start-Sleep 20
Test-That 'the app has its window' { $p = @(Get-Process firesend_desktop); $p.Count -eq 1 -and $p[0].MainWindowTitle -match 'FireSend' }
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$all = [System.Windows.Forms.SystemInformation]::VirtualScreen
$picture = New-Object System.Drawing.Bitmap $all.Width, $all.Height
$draw = [System.Drawing.Graphics]::FromImage($picture); $draw.CopyFromScreen($all.Location, [System.Drawing.Point]::Empty, $all.Size)
$picture.Save((Join-Path (Resolve-Path $Out) 'installed.png')); $draw.Dispose(); $picture.Dispose()
Get-Process firesend_desktop -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 2
Test-That 'the uninstaller runs' { Invoke-Setup "$folder\uninstall.exe" '/S' }
Start-Sleep 5
Test-That 'the programs and the entry in Windows are gone' { -not (Test-Path "$folder\firesend_desktop.exe") -and -not (Test-Path "$folder\firesend.exe") -and -not (Test-Path $entry) }
Test-That 'the data stays, because nobody asked to delete it' { Test-Path $data }
if ($script:bad) { throw "$script:bad checks failed" }
