# Installs the Store package the way Windows does and uses it: test-msix.ps1 -Package <file.msix> -Out <folder for pictures and logs>
# Only for a throwaway machine: it trusts a certificate it makes itself.
param([Parameter(Mandatory)][string]$Package, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Only on a throwaway machine of GitHub Actions.' }
$repo = Split-Path (Split-Path $PSScriptRoot)
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$script:bad = 0
function Test-That([string]$what, [scriptblock]$check) {
  try { $ok = [bool](& $check) } catch { $ok = $false; Write-Host "   $_" }
  if ($ok) { Write-Host "ok: $what" } else { Write-Host "FAILED: $what"; $script:bad++ }
}

# The Store signs the real one; here a certificate with the same name does.
$signed = Join-Path $Out 'signed.msix'
Copy-Item $Package $signed
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=F7019A46-92C4-42E7-845B-E9E6DE2EBBF7' -CertStoreLocation Cert:\CurrentUser\My
Export-Certificate $cert -FilePath "$Out\test.cer" | Out-Null
Import-Certificate "$Out\test.cer" -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null
Import-Certificate "$Out\test.cer" -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" | Select-Object -Last 1
& $signtool sign /fd SHA256 /sha1 $cert.Thumbprint $signed | Out-Null
if ($LASTEXITCODE) { throw 'signing failed' }
Add-AppxPackage $signed
$app = Get-AppxPackage POKEDB.FireSend
Test-That "installed: $($app.PackageFullName)" { $app.Status -eq 'Ok' }

$firesend = "$env:LOCALAPPDATA\Microsoft\WindowsApps\firesend.exe"
function Invoke-FireSend {
  # Text on standard error is no failure here; the exit code is.
  $ErrorActionPreference = 'Continue'
  $script:said = (& $firesend @args 2>&1 | ForEach-Object { "$_" }) -join "`n"
  $script:code = $LASTEXITCODE
  Write-Host "> firesend $($args[0]) -> $script:code"; $script:said -split "`n" | Select-Object -First 12 | ForEach-Object { Write-Host "   $_" }
  $script:code -eq 0
}
Test-That 'the command line starts by its name' { Invoke-FireSend --version }

$work = Join-Path $env:RUNNER_TEMP 'store-test'
$root = (New-Item -ItemType Directory "$work\server").FullName
$here = (New-Item -ItemType Directory "$work\here").FullName
$server = Start-Process python -ArgumentList "`"$repo\tools\sftp_test_server.py`"", '--port', '2299', '--root', "`"$root`"", '--username', 'tester', '--password', 'testpass' -PassThru -NoNewWindow -RedirectStandardOutput "$Out\server.txt" -RedirectStandardError "$Out\server-errors.txt"
Start-Sleep 5
$bytes = New-Object byte[] 20971520; (New-Object Random 7).NextBytes($bytes); [IO.File]::WriteAllBytes("$here\big.bin", $bytes)
New-Item -ItemType Directory "$here\site" | Out-Null
1..40 | ForEach-Object { Set-Content "$here\site\page$_.html" "page $_" }

Test-That 'a server is saved, by typing the answers' { python "$PSScriptRoot\add-server.py" $firesend box tester@127.0.0.1:2299 testpass | ForEach-Object { Write-Host "   $_" }; $LASTEXITCODE -eq 0 }
Test-That 'signing in with the saved password' { Invoke-FireSend ls box: }
Test-That 'upload' { Invoke-FireSend put "$here\big.bin" box:/ }
Test-That 'download' { Invoke-FireSend get box:/big.bin "$here\back.bin" }
Test-That 'the file came back as it was' { (Get-FileHash "$here\big.bin").Hash -eq (Get-FileHash "$here\back.bin").Hash }
Test-That 'a folder is synced' { (Invoke-FireSend sync "$here\site" box:/web/site) -and (Get-ChildItem "$root\web\site").Count -eq 40 }
Test-That 'the database is in the package''s own folder' { (Invoke-FireSend status) -and (Test-Path "$env:LOCALAPPDATA\Packages\$($app.PackageFamilyName)\LocalCache\Roaming\com.firesend.desktop\firesend-desktop.sqlite") }

New-Item -ItemType Directory -Force "$env:USERPROFILE\.cursor" | Out-Null
Test-That 'Cursor is set up, with a path that survives updates' { (Invoke-FireSend mcp install cursor) -and (Get-Content "$env:USERPROFILE\.cursor\mcp.json" -Raw | ConvertFrom-Json).mcpServers.firesend.command -eq $firesend }
Test-That 'an app it cannot reach is not called done' { -not (Invoke-FireSend mcp install vscode) -and $script:said -match 'by hand' -and -not (Test-Path "$env:APPDATA\Code\User\mcp.json") }
Test-That 'an assistant gets the saved server' {
  $ask = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}', '{"jsonrpc":"2.0","method":"notifications/initialized"}', '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"firesend_list_profiles","arguments":{}}}'
  $answer = ($ask | & $firesend mcp --stdio 2>$null) -join "`n"
  Write-Host "   $($answer.Substring(0, [Math]::Min(300, $answer.Length)))"
  $answer -match 'box'
}

function Save-Screen([string]$name) {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $all = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $picture = New-Object System.Drawing.Bitmap $all.Width, $all.Height
  $draw = [System.Drawing.Graphics]::FromImage($picture); $draw.CopyFromScreen($all.Location, [System.Drawing.Point]::Empty, $all.Size)
  $picture.Save("$Out\$name.png"); $draw.Dispose(); $picture.Dispose()
}
Start-Process explorer.exe "shell:AppsFolder\$($app.PackageFamilyName)!FireSend"
Start-Sleep 30
Test-That 'the app runs and has its window' { $p = @(Get-Process firesend_desktop); Write-Host "   $($p.Count) process, window: $($p[0].MainWindowTitle)"; $p.Count -eq 1 -and $p[0].MainWindowTitle -match 'FireSend' }
Save-Screen 'app'
Start-Process 'firesend://connect'
Start-Sleep 8
Test-That 'a firesend:// link goes to the running app' { @(Get-Process firesend_desktop).Count -eq 1 }
Save-Screen 'link'
Get-ChildItem "$env:LOCALAPPDATA\Packages\$($app.PackageFamilyName)\LocalCache" -Recurse -File -ErrorAction SilentlyContinue | Where-Object FullName -NotMatch 'EBWebView' | Select-Object -First 40 -ExpandProperty FullName | ForEach-Object { Write-Host "   private file: $_" }
Get-Process firesend_desktop -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep 2
$passwords = { @(cmdkey /list | Select-String FireSend).Count }
Test-That 'the password is in the password store of Windows' { (& $passwords) -gt 0 }
Test-That 'forgetting the server takes its password along' { (Invoke-FireSend remove box --yes) -and (& $passwords) -eq 0 }
Stop-Process $server -Force -ErrorAction SilentlyContinue
Remove-AppxPackage $app.PackageFullName
Test-That 'uninstalled, the command is gone' { -not (Test-Path $firesend) -and -not (Get-AppxPackage POKEDB.FireSend) }
if ($script:bad) { throw "$script:bad checks failed" }
