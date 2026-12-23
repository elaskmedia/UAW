$ErrorActionPreference = "Stop"
$projectRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
& (Join-Path $PSScriptRoot "prepare-runtime.ps1")
if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "Runtime preparation failed" }
Push-Location (Join-Path $projectRoot "apps\desktop")
try {
  & npm.cmd run tauri -- build --config src-tauri/tauri.release.conf.json
  if ($LASTEXITCODE -ne 0) { throw "Tauri release build failed" }
} finally {
  Pop-Location
}
$bundleDirectory = Join-Path $projectRoot "target\release\bundle\nsis"
$installer = Join-Path $bundleDirectory "UAW_0.1.0_x64-setup.exe"
$hash = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
$checksumLine = "$hash  UAW_0.1.0_x64-setup.exe`n"
[System.IO.File]::WriteAllText((Join-Path $bundleDirectory "SHA256SUMS.txt"), $checksumLine, [System.Text.Encoding]::ASCII)
Write-Host "Release installer: $installer"
Write-Host "SHA-256: $hash"
