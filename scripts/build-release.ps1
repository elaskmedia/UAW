param(
  [string]$SigningKey = "",
  [string]$SigningKeyPasswordFile = "",
  [string]$UpdateBaseUrl = "https://github.com/elaskmedia/UAW/releases/latest/download",
  [string]$ReleaseNotes = ""
)

$ErrorActionPreference = "Stop"
$projectRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))

if (-not $env:TAURI_SIGNING_PRIVATE_KEY -and -not $env:TAURI_SIGNING_PRIVATE_KEY_PATH) {
  if (-not $SigningKey) { $SigningKey = Join-Path $projectRoot "secrets\uaw-updater.key" }
  if (-not (Test-Path -LiteralPath $SigningKey -PathType Leaf)) {
    throw "Updater signing key was not found: $SigningKey. Set TAURI_SIGNING_PRIVATE_KEY/TAURI_SIGNING_PRIVATE_KEY_PATH or pass -SigningKey."
  }
  $env:TAURI_SIGNING_PRIVATE_KEY = [System.IO.File]::ReadAllText($SigningKey).Trim()
}
if (-not $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) {
  if (-not $SigningKeyPasswordFile) { $SigningKeyPasswordFile = Join-Path $projectRoot "secrets\uaw-updater.key.password" }
  if (Test-Path -LiteralPath $SigningKeyPasswordFile -PathType Leaf) {
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = [System.IO.File]::ReadAllText($SigningKeyPasswordFile).Trim()
  }
}

$uri = [System.Uri]$UpdateBaseUrl
$loopback = $uri.Host -in @("localhost", "127.0.0.1", "::1", "[::1]")
if (-not $UpdateBaseUrl -or ($uri.Scheme -ne "https" -and -not ($uri.Scheme -eq "http" -and $loopback))) {
  throw "UpdateBaseUrl must use HTTPS or loopback HTTP without credentials."
}
if ($uri.UserInfo -or $uri.Query -or $uri.Fragment) { throw "UpdateBaseUrl must not contain credentials, a query, or a fragment." }

& (Join-Path $PSScriptRoot "prepare-runtime.ps1")
if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "Runtime preparation failed" }
Push-Location (Join-Path $projectRoot "apps\desktop")
try {
  & npm.cmd run tauri -- build --config src-tauri/tauri.release.conf.json
  if ($LASTEXITCODE -ne 0) { throw "Tauri release build failed" }
} finally {
  Pop-Location
}

$tauriConfig = Get-Content -LiteralPath (Join-Path $projectRoot "apps\desktop\src-tauri\tauri.conf.json") -Raw -Encoding UTF8 | ConvertFrom-Json
$appVersion = [string]$tauriConfig.version
$bundleDirectory = Join-Path $projectRoot "target\release\bundle\nsis"
$installerName = "UAW_${appVersion}_x64-setup.exe"
$installer = Join-Path $bundleDirectory $installerName
$signaturePath = "$installer.sig"
if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) { throw "Release installer is missing: $installer" }
if (-not (Test-Path -LiteralPath $signaturePath -PathType Leaf)) { throw "Updater signature is missing: $signaturePath" }

$hash = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
$checksumLine = "$hash  $installerName`n"
[System.IO.File]::WriteAllText((Join-Path $bundleDirectory "SHA256SUMS.txt"), $checksumLine, [System.Text.Encoding]::ASCII)

if (-not $ReleaseNotes -and $env:UAW_RELEASE_NOTES) { $ReleaseNotes = $env:UAW_RELEASE_NOTES }
if (-not $ReleaseNotes) { $ReleaseNotes = "UAW $appVersion" }
$signature = [System.IO.File]::ReadAllText($signaturePath).Trim()
$baseUrl = $UpdateBaseUrl.TrimEnd('/')
$manifest = [ordered]@{
  version = $appVersion
  notes = $ReleaseNotes
  pub_date = [DateTimeOffset]::UtcNow.ToString("yyyy-MM-ddTHH:mm:ssZ")
  platforms = [ordered]@{
    "windows-x86_64" = [ordered]@{
      signature = $signature
      url = "$baseUrl/$installerName"
    }
  }
}
$manifestPath = Join-Path $bundleDirectory "latest.json"
$manifestJson = $manifest | ConvertTo-Json -Depth 6
[System.IO.File]::WriteAllText($manifestPath, $manifestJson + "`n", [System.Text.UTF8Encoding]::new($false))

Write-Host "Release installer: $installer"
Write-Host "SHA-256: $hash"
Write-Host "Updater signature: $signaturePath"
Write-Host "Updater manifest: $manifestPath"
