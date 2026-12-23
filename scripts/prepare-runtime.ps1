param(
  [string]$OutputDirectory = "",
  [string]$CacheDirectory = ""
)

$ErrorActionPreference = "Stop"
$projectRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $projectRoot "target\runtime-bundle" }
if (-not $CacheDirectory) { $CacheDirectory = Join-Path $projectRoot "target\runtime-cache" }
$outputRoot = [System.IO.Path]::GetFullPath($OutputDirectory)
$cacheRoot = [System.IO.Path]::GetFullPath($CacheDirectory)
$expectedPrefix = $projectRoot.TrimEnd('\') + '\'
if (-not $outputRoot.StartsWith($expectedPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "OutputDirectory must stay inside the project: $outputRoot"
}
if (-not $cacheRoot.StartsWith($expectedPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "CacheDirectory must stay inside the project: $cacheRoot"
}

$pythonUrl = "https://www.python.org/ftp/python/3.13.7/python-3.13.7-embed-amd64.zip"
$expectedHash = "F6CCA216A359BE84797CABB54149CE5E062AFB16CC7567EB7FC51CACB2D86B65"
$archive = Join-Path $cacheRoot "python-3.13.7-embed-amd64.zip"

New-Item -ItemType Directory -Force -Path $cacheRoot | Out-Null
$validArchive = $false
if (Test-Path -LiteralPath $archive) {
  $currentHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
  $validArchive = $currentHash -eq $expectedHash
}
if (-not $validArchive) {
  $partial = "$archive.part"
  Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
  Write-Host "Downloading official portable Python 3.13.7..."
  & curl.exe -L --fail --max-time 180 $pythonUrl -o $partial
  if ($LASTEXITCODE -ne 0) { throw "Python download failed with exit code $LASTEXITCODE" }
  $downloadedHash = (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash
  if ($downloadedHash -ne $expectedHash) {
    Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
    throw "Python archive SHA-256 mismatch: $downloadedHash"
  }
  Move-Item -LiteralPath $partial -Destination $archive -Force
}

if (Test-Path -LiteralPath $outputRoot) {
  Remove-Item -LiteralPath $outputRoot -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $outputRoot | Out-Null
$pythonDirectory = Join-Path $outputRoot "python"
$orchestratorDirectory = Join-Path $outputRoot "orchestrator"
Expand-Archive -LiteralPath $archive -DestinationPath $pythonDirectory -Force

$sourceDirectory = Join-Path $projectRoot "apps\orchestrator\uaw_orchestrator"
$destinationDirectory = Join-Path $orchestratorDirectory "uaw_orchestrator"
Get-ChildItem -LiteralPath $sourceDirectory -Recurse -File | Where-Object {
  $_.FullName -notmatch '\\__pycache__\\' -and $_.Extension -ne '.pyc'
} | ForEach-Object {
  $relative = $_.FullName.Substring($sourceDirectory.Length).TrimStart('\')
  $target = Join-Path $destinationDirectory $relative
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
  Copy-Item -LiteralPath $_.FullName -Destination $target -Force
}

$pthFile = Get-ChildItem -LiteralPath $pythonDirectory -Filter "python*._pth" | Select-Object -First 1
if (-not $pthFile) { throw "The portable Python archive did not contain a ._pth file" }
$pthContent = Get-Content -LiteralPath $pthFile.FullName
if ($pthContent -notcontains "..\orchestrator") {
  Add-Content -LiteralPath $pthFile.FullName -Value "..\orchestrator" -Encoding ascii
}

Write-Host "Runtime bundle prepared: $outputRoot"
Get-ChildItem -LiteralPath $outputRoot -Recurse -File | Measure-Object Length -Sum | ForEach-Object {
  Write-Host ("Files: {0}; size: {1:N1} MiB" -f $_.Count, ($_.Sum / 1MB))
}
