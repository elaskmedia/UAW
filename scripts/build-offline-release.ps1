param(
  [string]$OutputDirectory = "",
  [string]$CacheDirectory = "",
  [string]$SigningKey = "",
  [string]$OllamaInstaller = "",
  [ValidateSet("sd15-fp16", "interior-fp16")]
  [string]$ImageModelId = "sd15-fp16",
  [string]$ImageModelPath = "",
  [string]$ComponentStorageRoot = "",
  [string]$ComponentIds = "ffmpeg,comfyui",
  [switch]$SkipOllama,
  [switch]$SkipImageModel,
  [switch]$Archive
)

$ErrorActionPreference = "Stop"
$projectRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$expectedPrefix = $projectRoot.TrimEnd('\') + '\'
$tauriConfig = Get-Content -LiteralPath (Join-Path $projectRoot "apps\desktop\src-tauri\tauri.conf.json") -Raw -Encoding UTF8 | ConvertFrom-Json
$appVersion = [string]$tauriConfig.version
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $projectRoot "target\offline\UAW_${appVersion}_x64_offline" }
if (-not $CacheDirectory) { $CacheDirectory = Join-Path $projectRoot "target\offline-cache" }
if (-not $SigningKey) { $SigningKey = Join-Path $projectRoot "secrets\catalog-signing-key.json" }
$outputRoot = [System.IO.Path]::GetFullPath($OutputDirectory)
$cacheRoot = [System.IO.Path]::GetFullPath($CacheDirectory)
if (-not $outputRoot.StartsWith($expectedPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "OutputDirectory must stay inside the project: $outputRoot"
}
if (-not $cacheRoot.StartsWith($expectedPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "CacheDirectory must stay inside the project: $cacheRoot"
}
if (-not (Test-Path -LiteralPath $SigningKey -PathType Leaf)) {
  throw "Publisher signing key was not found: $SigningKey"
}

$installer = Join-Path $projectRoot "target\release\bundle\nsis\UAW_${appVersion}_x64-setup.exe"
if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) {
  throw "Release installer is missing. Run scripts\build-release.ps1 first."
}

New-Item -ItemType Directory -Force -Path $cacheRoot | Out-Null
if (Test-Path -LiteralPath $outputRoot) {
  Remove-Item -LiteralPath $outputRoot -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $outputRoot | Out-Null

$modelCatalog = @{
  "sd15-fp16" = @{
    file = "v1-5-pruned-emaonly-fp16.safetensors"
    url = "https://huggingface.co/Comfy-Org/stable-diffusion-1.5/resolve/main/v1-5-pruned-emaonly-fp16.safetensors"
    sha256 = "e9476a13728cd75d8279f6ec8bad753a66a1957ca375a1464dc63b37db6e3916"
    size = 2132696762
  }
  "interior-fp16" = @{
    file = "interiordesignsuperm_v2.safetensors"
    url = "https://huggingface.co/Comfy-Org/stable-diffusion-1.5/resolve/main/interiordesignsuperm_v2.safetensors"
    sha256 = "febd4483167b22ba467689dcc6289e63a6ebf484425be2c0a6e1b1f6ebbd7adf"
    size = 2132625644
  }
}

function Get-CheckedFile {
  param([string]$Path, [long]$Size, [string]$Sha256, [string]$Label)
  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "$Label file is missing: $Path" }
  $item = Get-Item -LiteralPath $Path
  if ($item.Length -ne $Size) { throw "$Label size mismatch: $($item.Length), expected $Size" }
  $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -ne $Sha256.ToLowerInvariant()) { throw "$Label SHA-256 mismatch: $actual" }
}

function Invoke-CachedDownload {
  param([string]$Url, [string]$Target, [long]$Size, [string]$Sha256, [string]$Label)
  if (Test-Path -LiteralPath $Target -PathType Leaf) {
    try { Get-CheckedFile -Path $Target -Size $Size -Sha256 $Sha256 -Label $Label; return }
    catch { Remove-Item -LiteralPath $Target -Force }
  }
  Write-Host "Downloading $Label..."
  & curl.exe -L --fail --retry 5 --retry-delay 2 -C - $Url -o $Target
  if ($LASTEXITCODE -ne 0) { throw "$Label download failed with exit code $LASTEXITCODE" }
  Get-CheckedFile -Path $Target -Size $Size -Sha256 $Sha256 -Label $Label
}

Copy-Item -LiteralPath $installer -Destination (Join-Path $outputRoot (Split-Path -Leaf $installer)) -Force

if (-not $SkipOllama) {
  $ollamaTarget = Join-Path $cacheRoot "OllamaSetup.exe"
  if ($OllamaInstaller) {
    Copy-Item -LiteralPath $OllamaInstaller -Destination $ollamaTarget -Force
  } elseif (-not (Test-Path -LiteralPath $ollamaTarget -PathType Leaf)) {
    Write-Host "Downloading official Ollama installer..."
    & curl.exe -L --fail --retry 5 --retry-delay 2 -C - "https://ollama.com/download/OllamaSetup.exe" -o $ollamaTarget
    if ($LASTEXITCODE -ne 0) { throw "Ollama download failed with exit code $LASTEXITCODE" }
  }
  $signature = Get-AuthenticodeSignature -LiteralPath $ollamaTarget
  if ($signature.Status -ne "Valid") { throw "Ollama installer Authenticode signature is not valid: $($signature.Status)" }
  Copy-Item -LiteralPath $ollamaTarget -Destination (Join-Path $outputRoot "OllamaSetup.exe") -Force
}

$modelIncluded = $false
if (-not $SkipImageModel) {
  $model = $modelCatalog[$ImageModelId]
  $cacheModel = Join-Path $cacheRoot $model.file
  if ($ImageModelPath) {
    Copy-Item -LiteralPath $ImageModelPath -Destination $cacheModel -Force
  }
  Invoke-CachedDownload -Url $model.url -Target $cacheModel -Size $model.size -Sha256 $model.sha256 -Label $model.file
  $modelsDirectory = Join-Path $outputRoot "models"
  New-Item -ItemType Directory -Force -Path $modelsDirectory | Out-Null
  Copy-Item -LiteralPath $cacheModel -Destination (Join-Path $modelsDirectory $model.file) -Force
  $modelIncluded = $true
}

$componentPackIncluded = $false
if ($ComponentStorageRoot) {
  $componentRoot = [System.IO.Path]::GetFullPath($ComponentStorageRoot)
  if (-not (Test-Path -LiteralPath $componentRoot -PathType Container)) {
    throw "Component storage root was not found: $componentRoot"
  }
  $componentPack = Join-Path $outputRoot "components.uawpack"
  Push-Location $projectRoot
  try {
    & cargo.exe run --quiet -p uaw-core --example export-offline-pack -- --storage-root $componentRoot --output $componentPack --components $ComponentIds
    if ($LASTEXITCODE -ne 0) { throw "Component pack export failed with exit code $LASTEXITCODE" }
  } finally {
    Pop-Location
  }
  if (-not (Test-Path -LiteralPath $componentPack -PathType Leaf)) {
    throw "Component pack was not created: $componentPack"
  }
  $componentPackIncluded = $true
}

$readme = @"
UAW $appVersion — офлайн-комплект

1. Запустите UAW_${appVersion}_x64-setup.exe и завершите установку.
2. Если в комплекте есть OllamaSetup.exe, запустите его и завершите установку.
3. Если в комплекте есть components.uawpack, откройте UAW, включите расширенный режим, перейдите в «Оборудование и движки» и импортируйте этот пакет. UAW проверит каждый файл и модель до установки.
4. Если модели нет внутри components.uawpack, но есть папка models, скопируйте её файл в engine-data\comfyui\models\checkpoints внутри папки данных UAW.
5. Проверьте комплект командой: cargo run -p uaw-core --example verify-release-manifest -- --directory . --manifest manifest.signed.json

Интернет для этих шагов не требуется. Установщик UAW и манифест подписаны издателем.
Сторонние программы сохраняют собственные лицензии.
"@
[System.IO.File]::WriteAllText((Join-Path $outputRoot "README_OFFLINE.txt"), $readme, [System.Text.UTF8Encoding]::new($false))

$roles = @{}
$files = Get-ChildItem -LiteralPath $outputRoot -Recurse -File | Where-Object {
  $_.Name -notin @("manifest.payload.json", "manifest.signed.json")
} | Sort-Object FullName
$manifestFiles = @()
foreach ($file in $files) {
  $relative = $file.FullName.Substring($outputRoot.Length).TrimStart('\').Replace('\', '/')
  $role = if ($relative -like "UAW_*setup.exe") { "installer" }
    elseif ($relative -eq "OllamaSetup.exe") { "ollama-installer" }
    elseif ($relative -like "models/*") { "image-model" }
    elseif ($relative -like "*.uawpack") { "runtime" }
    elseif ($relative -eq "README_OFFLINE.txt") { "readme" }
    else { "license" }
  $manifestFiles += [ordered]@{
    path = $relative
    role = $role
    size_bytes = [long]$file.Length
    sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
  }
}
$now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
$hasOllama = @($manifestFiles | Where-Object { $_.role -eq "ollama-installer" }).Count -gt 0
$hasImageModel = @($manifestFiles | Where-Object { $_.role -eq "image-model" }).Count -gt 0
$hasComponents = @($manifestFiles | Where-Object { $_.role -eq "runtime" }).Count -gt 0
$componentSelection = (@($ComponentIds -split ',' | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ } | Sort-Object -Unique) -join ',')
if ($hasOllama -and $hasImageModel -and $hasComponents -and $componentSelection -eq "comfyui,ffmpeg") { $profile = "full" }
elseif (-not $hasOllama -and -not $hasImageModel -and -not $hasComponents) { $profile = "base" }
else { $profile = "custom" }
$payload = [ordered]@{
  schema_version = 1
  kind = "uaw-offline-distribution"
  app_version = $appVersion
  min_app_version = $appVersion
  created_at_unix_ms = $now
  signing_key_id = "uaw-catalog-2026-01"
  profile = $profile
  files = $manifestFiles
}
$payloadPath = Join-Path $outputRoot "manifest.payload.json"
$signedPath = Join-Path $outputRoot "manifest.signed.json"
[System.IO.File]::WriteAllText($payloadPath, ($payload | ConvertTo-Json -Depth 8), [System.Text.UTF8Encoding]::new($false))

Push-Location $projectRoot
try {
  & cargo.exe run --quiet -p uaw-core --example sign-release-manifest -- --key $SigningKey --input $payloadPath --output $signedPath
  if ($LASTEXITCODE -ne 0) { throw "Distribution signing failed with exit code $LASTEXITCODE" }
  & cargo.exe run --quiet -p uaw-core --example verify-release-manifest -- --directory $outputRoot --manifest $signedPath
  if ($LASTEXITCODE -ne 0) { throw "Distribution verification failed with exit code $LASTEXITCODE" }
} finally {
  Pop-Location
}

if ($Archive) {
  $archivePath = "$outputRoot.zip"
  Remove-Item -LiteralPath $archivePath -Force -ErrorAction SilentlyContinue
  Compress-Archive -LiteralPath (Get-ChildItem -LiteralPath $outputRoot | Select-Object -ExpandProperty FullName) -DestinationPath $archivePath -CompressionLevel Optimal
  $archiveHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
  Write-Host "Offline archive: $archivePath"
  Write-Host "SHA-256: $archiveHash"
}

Write-Host "Signed offline distribution: $outputRoot"
Write-Host "Profile: $($payload.profile); files: $($manifestFiles.Count)"
