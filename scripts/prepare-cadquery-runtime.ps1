<#
.SYNOPSIS
  Готовит локальную среду CadQuery + trimesh для параметрических 3D-деталей UAW.

.DESCRIPTION
  Скрипт запускается вручную. Приложение UAW никогда не скачивает Python-пакеты
  само: если среды нет, задание завершается понятной ошибкой с подсказкой.
  Среда создаётся в <корень данных UAW>\engines\cadquery\venv и содержит
  закреплённые версии CadQuery 2.8.0 (OCP/OCCT) и trimesh 5.2.6.

.EXAMPLE
  pwsh -File scripts/prepare-cadquery-runtime.ps1

.EXAMPLE
  pwsh -File scripts/prepare-cadquery-runtime.ps1 -Force
#>
param(
  [string]$StorageRoot = "",
  [string]$Python = "",
  [switch]$VerifyOnly,
  [switch]$Force
)

$ErrorActionPreference = "Stop"
$cadqueryVersion = "2.8.0"
$trimeshVersion = "5.2.6"

if (-not $StorageRoot) {
  if ($env:UAW_DATA_ROOT) { $StorageRoot = $env:UAW_DATA_ROOT }
  elseif ($env:LOCALAPPDATA) { $StorageRoot = Join-Path $env:LOCALAPPDATA "UAW" }
  else { throw "Укажите -StorageRoot или задайте переменную окружения LOCALAPPDATA." }
}
$root = [System.IO.Path]::GetFullPath($StorageRoot)
$venvDirectory = [System.IO.Path]::GetFullPath((Join-Path $root "engines\cadquery\venv"))
$pythonExe = Join-Path $venvDirectory "Scripts\python.exe"

function Get-RuntimeVersion {
  param([string]$PythonExe)
  if (-not (Test-Path -LiteralPath $PythonExe)) { return $null }
  $probe = & $PythonExe -I -B -c "import importlib.metadata as m, json, sys; print(json.dumps({'cadquery': m.version('cadquery'), 'trimesh': m.version('trimesh'), 'cadquery_ocp': m.version('cadquery-ocp'), 'numpy': m.version('numpy'), 'python': '.'.join(str(p) for p in sys.version_info[:3])}))" 2>$null
  if ($LASTEXITCODE -ne 0 -or -not $probe) { return $null }
  $text = ($probe | Select-Object -Last 1)
  try { return ($text | ConvertFrom-Json) } catch { return $null }
}

function Test-RuntimeVersion {
  param($Version)
  return ($null -ne $Version) -and ($Version.cadquery -eq $cadqueryVersion) -and ($Version.trimesh -eq $trimeshVersion)
}

function Find-BasePython {
  param([string]$Requested)
  $candidates = New-Object System.Collections.Generic.List[string]
  if ($Requested) {
    if (-not (Test-Path -LiteralPath $Requested)) { throw "Указанный Python не найден: $Requested" }
    $candidates.Add($Requested)
  } else {
    $launcher = Get-Command py.exe -ErrorAction SilentlyContinue
    if ($launcher) {
      foreach ($tag in @("-3.13", "-3.12", "-3")) {
        $resolved = & $launcher.Source $tag -c "import sys; print(sys.executable)" 2>$null
        if ($LASTEXITCODE -eq 0 -and $resolved) { $candidates.Add($resolved.Trim()) }
      }
    }
    foreach ($name in @("python.exe", "python3.exe", "python")) {
      $command = Get-Command $name -ErrorAction SilentlyContinue
      if ($command -and $command.Source) { $candidates.Add($command.Source) }
    }
  }
  foreach ($candidate in $candidates) {
    if (-not (Test-Path -LiteralPath $candidate)) { continue }
    $versionText = & $candidate -c "import sys; print(str(sys.version_info[0]) + '.' + str(sys.version_info[1]))" 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $versionText) { continue }
    $parts = $versionText.Trim().Split(".")
    if ($parts.Length -eq 2 -and [int]$parts[0] -eq 3 -and [int]$parts[1] -ge 10) { return $candidate }
  }
  throw "Не найден Python 3.10+ (проверено 3.13). Установите Python 3.13 x64 или передайте -Python <путь к python.exe>."
}

Write-Host "Корень данных UAW: $root"
Write-Host "Среда CadQuery: $venvDirectory"

if ($VerifyOnly) {
  $current = Get-RuntimeVersion $pythonExe
  if (Test-RuntimeVersion $current) {
    Write-Host "Среда готова: CadQuery $($current.cadquery), OCP $($current.cadquery_ocp), trimesh $($current.trimesh), NumPy $($current.numpy), Python $($current.python)."
    exit 0
  }
  throw "Среда CadQuery не готова или версии не совпадают. Запустите скрипт без -VerifyOnly (при необходимости с -Force)."
}

$current = Get-RuntimeVersion $pythonExe
if (Test-RuntimeVersion $current) {
  Write-Host "Среда уже готова: CadQuery $($current.cadquery), OCP $($current.cadquery_ocp), trimesh $($current.trimesh), NumPy $($current.numpy), Python $($current.python)."
  exit 0
}

if (Test-Path -LiteralPath $venvDirectory) {
  if (-not $Force) {
    throw "Среда в $venvDirectory уже существует, но версии не совпадают или повреждены. Повторите запуск с -Force, чтобы пересоздать её."
  }
  $expectedSuffix = "\engines\cadquery\venv"
  if (-not $venvDirectory.EndsWith($expectedSuffix, [System.StringComparison]::OrdinalIgnoreCase) -or -not $venvDirectory.StartsWith($root.TrimEnd("\") + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Отказ: неожиданный путь среды $venvDirectory"
  }
  Write-Host "Пересоздаём среду..."
  Remove-Item -LiteralPath $venvDirectory -Recurse -Force
}

$basePython = Find-BasePython $Python
Write-Host "Базовый Python: $basePython"
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $venvDirectory) | Out-Null
& $basePython -m venv $venvDirectory
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $pythonExe)) { throw "Не удалось создать виртуальную среду в $venvDirectory" }

Write-Host "Устанавливаем cadquery==$cadqueryVersion и trimesh==$trimeshVersion (это может занять несколько минут)..."
& $pythonExe -m pip install --disable-pip-version-check --only-binary=:all: "cadquery==$cadqueryVersion" "trimesh==$trimeshVersion"
if ($LASTEXITCODE -ne 0) { throw "pip install завершился с кодом $LASTEXITCODE" }

$installed = Get-RuntimeVersion $pythonExe
if (-not (Test-RuntimeVersion $installed)) {
  throw "Проверка после установки не пройдена: нужны CadQuery $cadqueryVersion и trimesh $trimeshVersion."
}
Write-Host "Готово: CadQuery $($installed.cadquery), OCP $($installed.cadquery_ocp), trimesh $($installed.trimesh), NumPy $($installed.numpy), Python $($installed.python)."
Write-Host "Вернитесь в UAW и нажмите «Обновить» на вкладке «3D и CAD»."
