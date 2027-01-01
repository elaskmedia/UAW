//! P9 «3D/CAD»: параметрические детали CadQuery, конвертация Blender и экспорт
//! FreeCADCmd. Каждый результат проверяется до публикации: STL/OBJ/GLB через
//! trimesh, STEP повторным импортом CadQuery, размеры сверяются с параметрами.

use crate::components::components;
use crate::db::Database;
use crate::external_engines::ExternalEngineService;
use crate::installer::ensure_free_space;
use crate::process::{
    external_path, mark_low_integrity_dir, prepare_sandbox_directory, run_bounded,
    sandboxed_environment, ProcessOutput, ProcessSpec, SandboxPolicy,
};
use crate::security::StorageRoot;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CADQUERY_VERSION: &str = "2.8.0";
pub const TRIMESH_VERSION: &str = "5.2.6";
pub const PARAMETRIC_LICENSE: &str = "Apache-2.0";
pub const CADQUERY_RUNTIME_DIR: &str = "engines/cadquery/venv";
pub const CAD_INPUTS_DIR: &str = "media/cad/inputs";
pub const CAD_JOBS_DIR: &str = "media/cad/jobs";
pub const CAD_INPUT_FORMATS: &[&str] = &["stl", "obj", "glb", "fcstd"];
pub const CAD_BLENDER_TARGETS: &[&str] = &["stl", "obj", "glb"];
pub const MAX_INPUT_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_STEP_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_MESH_BYTES: u64 = 256 * 1024 * 1024;
pub const MIN_FREE_BYTES: u64 = 200 * 1024 * 1024;
pub const EXTENT_TOLERANCE_MM: f64 = 0.15;
pub const VOLUME_TOLERANCE_RATIO: f64 = 0.01;

const BUILD_TIMEOUT: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(120);
const VERSION_TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: usize = 1024 * 1024;
const ENGINE_CACHE_TTL: Duration = Duration::from_secs(30);

/// Входные параметры параметрических деталей. Тег template задаёт шаблон,
/// остальные поля — размеры в миллиметрах.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "template", rename_all = "snake_case")]
pub enum CadParameters {
    MountingPlate {
        width: f64,
        depth: f64,
        thickness: f64,
        corner_radius: f64,
        hole_diameter: f64,
        hole_inset: f64,
    },
    LBracket {
        width: f64,
        depth: f64,
        height: f64,
        thickness: f64,
        base_hole_diameter: f64,
        wall_hole_diameter: f64,
        hole_inset: f64,
    },
}

impl CadParameters {
    pub fn template(&self) -> &'static str {
        match self {
            Self::MountingPlate { .. } => "mounting_plate",
            Self::LBracket { .. } => "l_bracket",
        }
    }

    /// Габариты готовой детали по осям X, Y, Z в миллиметрах.
    pub fn expected_extents(&self) -> [f64; 3] {
        match self {
            Self::MountingPlate {
                width,
                depth,
                thickness,
                ..
            } => [*width, *depth, *thickness],
            Self::LBracket {
                width,
                depth,
                height,
                ..
            } => [*width, *depth, *height],
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::MountingPlate {
                width,
                depth,
                thickness,
                ..
            } => format!("Монтажная пластина · {width}×{depth}×{thickness} мм"),
            Self::LBracket {
                width,
                depth,
                height,
                ..
            } => format!("Крепёжный кронштейн · {width}×{depth}×{height} мм"),
        }
    }

    /// Проверяет диапазоны и взаимную совместимость размеров. Возвращает
    /// нормализованные параметры: неиспользуемые отступы обнуляются.
    pub fn validate(self) -> Result<Self, String> {
        match self {
            Self::MountingPlate {
                width,
                depth,
                thickness,
                corner_radius,
                hole_diameter,
                hole_inset,
            } => {
                ensure_range("Ширина", width, 20.0, 500.0)?;
                ensure_range("Глубина", depth, 20.0, 500.0)?;
                ensure_range("Толщина", thickness, 1.0, 60.0)?;
                let half_min = width.min(depth) / 2.0;
                ensure_range(
                    "Радиус скругления",
                    corner_radius,
                    0.0,
                    (half_min - 0.5).max(0.0),
                )?;
                if !(hole_diameter == 0.0 || (2.0..=40.0).contains(&hole_diameter)) {
                    return Err(
                        "Диаметр отверстия должен быть 0 (без отверстий) или от 2 до 40 мм."
                            .to_owned(),
                    );
                }
                if hole_diameter == 0.0 {
                    return Ok(Self::MountingPlate {
                        width,
                        depth,
                        thickness,
                        corner_radius,
                        hole_diameter: 0.0,
                        hole_inset: 0.0,
                    });
                }
                let min_inset = hole_diameter / 2.0
                    + if corner_radius > 0.0 {
                        corner_radius
                    } else {
                        0.0
                    }
                    + 0.5;
                let max_inset = half_min - hole_diameter / 2.0 - 0.5;
                if max_inset < min_inset {
                    return Err("Отверстия такого диаметра не помещаются на пластине: увеличьте размеры, уменьшите диаметр или радиус скругления.".to_owned());
                }
                ensure_range(
                    "Отступ центра отверстия от края",
                    hole_inset,
                    min_inset,
                    max_inset,
                )?;
                Ok(Self::MountingPlate {
                    width,
                    depth,
                    thickness,
                    corner_radius,
                    hole_diameter,
                    hole_inset,
                })
            }
            Self::LBracket {
                width,
                depth,
                height,
                thickness,
                base_hole_diameter,
                wall_hole_diameter,
                hole_inset,
            } => {
                ensure_range("Ширина", width, 20.0, 500.0)?;
                ensure_range("Глубина основания", depth, 20.0, 500.0)?;
                ensure_range("Высота стойки", height, 20.0, 500.0)?;
                ensure_range("Толщина", thickness, 2.0, 60.0)?;
                let max_thickness = depth.min(height) / 2.0;
                if thickness > max_thickness {
                    return Err(format!(
                        "Толщина кронштейна должна быть не больше половины глубины и высоты (до {max_thickness} мм)."
                    ));
                }
                if !(base_hole_diameter == 0.0 || (2.0..=40.0).contains(&base_hole_diameter)) {
                    return Err(
                        "Диаметр отверстий основания должен быть 0 (без отверстий) или от 2 до 40 мм."
                            .to_owned(),
                    );
                }
                if !(wall_hole_diameter == 0.0 || (2.0..=40.0).contains(&wall_hole_diameter)) {
                    return Err(
                        "Диаметр отверстия стенки должен быть 0 (без отверстия) или от 2 до 40 мм."
                            .to_owned(),
                    );
                }
                let mut normalized_inset = 0.0;
                if base_hole_diameter > 0.0 {
                    let min_inset = base_hole_diameter / 2.0 + 0.5;
                    let max_inset =
                        (width / 2.0).min(depth - thickness) - base_hole_diameter / 2.0 - 0.5;
                    if max_inset < min_inset {
                        return Err("Два отверстия основания не помещаются при данных ширине, глубине и толщине.".to_owned());
                    }
                    ensure_range(
                        "Отступ отверстия основания от края",
                        hole_inset,
                        min_inset,
                        max_inset,
                    )?;
                    normalized_inset = hole_inset;
                }
                if wall_hole_diameter > 0.0 {
                    let max_wall = 40.0_f64.min(width - 1.0).min(height - thickness - 1.0);
                    if max_wall < 2.0 || wall_hole_diameter > max_wall {
                        return Err(format!(
                            "Отверстие стенки диаметром {wall_hole_diameter} мм не помещается: при данных ширине, высоте и толщине допустимо до {:.1} мм.",
                            max_wall.max(0.0)
                        ));
                    }
                }
                Ok(Self::LBracket {
                    width,
                    depth,
                    height,
                    thickness,
                    base_hole_diameter,
                    wall_hole_diameter,
                    hole_inset: normalized_inset,
                })
            }
        }
    }
}

fn ensure_range(name: &str, value: f64, min: f64, max: f64) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("Параметр «{name}» должен быть конечным числом."));
    }
    if value < min - 1e-9 || value > max + 1e-9 {
        return Err(format!(
            "Параметр «{name}» должен быть в диапазоне от {min} до {max} мм."
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct CadTemplateView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub defaults: CadParameters,
    pub license: String,
    pub script_sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CadEngineView {
    pub id: String,
    pub name: String,
    pub role: String,
    pub license: String,
    pub required_version: String,
    pub installed: bool,
    pub compatible: bool,
    pub version: Option<String>,
    pub detail: String,
    pub executable: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CadOverview {
    pub engines: Vec<CadEngineView>,
    pub templates: Vec<CadTemplateView>,
    pub jobs: Vec<CadJobView>,
    pub input_formats: Vec<String>,
    pub blender_targets: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CadJobView {
    pub id: i64,
    pub kind: String,
    pub template: Option<String>,
    pub label: String,
    pub status: String,
    pub parameters: Value,
    pub provenance: Option<Value>,
    pub outputs: Option<Value>,
    pub validation: Option<Value>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub created_at_unix_ms: i64,
    pub started_at_unix_ms: Option<i64>,
    pub finished_at_unix_ms: Option<i64>,
    pub updated_at_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CadInput {
    pub relative_path: String,
    pub name: String,
    pub bytes: u64,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversionRequest {
    source: String,
    source_kind: String,
    target_kind: String,
}

pub fn templates() -> Vec<CadTemplateView> {
    let script_sha256 = sha256_bytes(CAD_BUILD_SCRIPT.as_bytes());
    vec![
        CadTemplateView {
            id: "mounting_plate".to_owned(),
            name: "Монтажная пластина".to_owned(),
            description: "Пластина со скруглёнными углами и четырьмя крепёжными отверстиями. Размеры задаются в миллиметрах.".to_owned(),
            defaults: CadParameters::MountingPlate {
                width: 80.0,
                depth: 50.0,
                thickness: 5.0,
                corner_radius: 6.0,
                hole_diameter: 5.0,
                hole_inset: 10.0,
            },
            license: PARAMETRIC_LICENSE.to_owned(),
            script_sha256: script_sha256.clone(),
        },
        CadTemplateView {
            id: "l_bracket".to_owned(),
            name: "Крепёжный кронштейн".to_owned(),
            description: "Г-образный кронштейн: основание с двумя отверстиями и вертикальная стенка с одним отверстием. Размеры задаются в миллиметрах.".to_owned(),
            defaults: CadParameters::LBracket {
                width: 60.0,
                depth: 40.0,
                height: 50.0,
                thickness: 5.0,
                base_hole_diameter: 4.0,
                wall_hole_diameter: 4.0,
                hole_inset: 10.0,
            },
            license: PARAMETRIC_LICENSE.to_owned(),
            script_sha256,
        },
    ]
}

#[derive(Debug, Deserialize)]
struct BuildReport {
    template: String,
    solids: u64,
    valid: bool,
    volume_mm3: f64,
    extents_mm: [f64; 3],
    units: String,
}

#[derive(Debug, Clone, Deserialize)]
struct MeshReport {
    vertices: u64,
    faces: u64,
    finite: bool,
    indices_valid: bool,
    watertight: bool,
    is_volume: bool,
    degenerate_faces: u64,
    euler_number: i64,
    volume_mm3: f64,
    extents_mm: [f64; 3],
}

#[derive(Debug, Clone, Deserialize)]
struct StepReport {
    header_ok: bool,
    solids: u64,
    volume_mm3: f64,
    extents_mm: [f64; 3],
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct ProbeReport {
    ok: bool,
    error: Option<String>,
    mesh: Option<MeshReport>,
    step: Option<StepReport>,
}

#[derive(Debug, Clone, Serialize)]
struct GeometrySummary {
    kind: String,
    units: String,
    vertices: Option<u64>,
    faces: Option<u64>,
    watertight: Option<bool>,
    is_volume: Option<bool>,
    degenerate_faces: Option<u64>,
    euler_number: Option<i64>,
    mesh_volume_mm3: Option<f64>,
    brep_volume_mm3: Option<f64>,
    extents_mm: [f64; 3],
    expected_extents_mm: Option<[f64; 3]>,
    step_solids: Option<u64>,
    step_volume_mm3: Option<f64>,
    step_valid: Option<bool>,
    tolerance_mm: f64,
    volume_tolerance_ratio: f64,
}

struct StagedFile {
    role: &'static str,
    file_name: String,
    source: PathBuf,
}

struct StagedOutput {
    files: Vec<StagedFile>,
    validation: Value,
}

struct JobFailure {
    code: &'static str,
    message: String,
}

impl JobFailure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    fn internal(error: impl std::fmt::Display) -> Self {
        Self::new("internal", format!("Внутренняя ошибка 3D-сервиса: {error}"))
    }
}

struct QueueJob {
    id: i64,
    kind: String,
    parameters_json: String,
}

pub struct CadService {
    storage: StorageRoot,
    external: ExternalEngineService,
    sandbox_temp: PathBuf,
    jobs: Mutex<Connection>,
    worker: Mutex<()>,
    engines: Mutex<Option<(Instant, Vec<CadEngineView>)>>,
}

impl CadService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        let external = ExternalEngineService::open(storage_root)?;
        for directory in [CAD_INPUTS_DIR, CAD_JOBS_DIR, "runtime/cad", "sandbox-tmp"] {
            storage
                .create_dir_all(Path::new(directory))
                .map_err(|error| format!("create CAD directory {directory}: {error}"))?;
        }
        let sandbox_temp = storage.canonical().join("sandbox-tmp");
        // A label failure is reported when a CAD job launches its sandboxed
        // helper and must not prevent the desktop application from opening.
        let _ = prepare_sandbox_directory(&sandbox_temp);
        let database_path = storage
            .resolve_for_write(Path::new("metadata/uaw.db"))
            .map_err(|error| error.to_string())?;
        Database::open(&database_path).map_err(|error| error.to_string())?;
        let connection = Connection::open(&database_path).map_err(|error| error.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")
            .map_err(|error| error.to_string())?;
        let now = now_ms();
        connection
            .execute(
                "UPDATE cad_jobs SET status='failed', error_code='interrupted', error=?1, \
                 finished_at_unix_ms=?2, updated_at_unix_ms=?2 WHERE status='running'",
                params![
                    "UAW был перезапущен во время расчёта. Задание можно повторить из истории.",
                    now
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(Self {
            storage,
            external,
            sandbox_temp,
            jobs: Mutex::new(connection),
            worker: Mutex::new(()),
            engines: Mutex::new(None),
        })
    }

    pub fn overview(&self, limit: u32, refresh_engines: bool) -> Result<CadOverview, String> {
        Ok(CadOverview {
            engines: self.engine_views(refresh_engines),
            templates: templates(),
            jobs: self.list_jobs(limit)?,
            input_formats: CAD_INPUT_FORMATS
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            blender_targets: CAD_BLENDER_TARGETS
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
        })
    }

    pub fn list_jobs(&self, limit: u32) -> Result<Vec<CadJobView>, String> {
        let limit = limit.clamp(1, 200) as i64;
        let connection = self
            .jobs
            .lock()
            .map_err(|_| "Cad queue lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare(
                "SELECT id, kind, template, label, status, parameters_json, provenance_json, \
                 outputs_json, validation_json, error, error_code, created_at_unix_ms, \
                 started_at_unix_ms, finished_at_unix_ms, updated_at_unix_ms \
                 FROM cad_jobs ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|error| error.to_string())?;
        let jobs = statement
            .query_map(params![limit], row_to_job)
            .map_err(|error| error.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        Ok(jobs)
    }

    pub fn get_job(&self, id: i64) -> Result<CadJobView, String> {
        let connection = self
            .jobs
            .lock()
            .map_err(|_| "Cad queue lock poisoned".to_owned())?;
        connection
            .query_row(
                "SELECT id, kind, template, label, status, parameters_json, provenance_json, \
                 outputs_json, validation_json, error, error_code, created_at_unix_ms, \
                 started_at_unix_ms, finished_at_unix_ms, updated_at_unix_ms \
                 FROM cad_jobs WHERE id=?1",
                params![id],
                row_to_job,
            )
            .optional()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "Задание 3D/CAD не найдено.".to_owned())
    }

    pub fn list_inputs(&self) -> Result<Vec<CadInput>, String> {
        let mut inputs = Vec::new();
        let Ok(directory) = self.storage.resolve_for_read(Path::new(CAD_INPUTS_DIR)) else {
            return Ok(inputs);
        };
        let Ok(entries) = fs::read_dir(&directory) else {
            return Ok(inputs);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let kind = Path::new(name)
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !CAD_INPUT_FORMATS.contains(&kind.as_str()) {
                continue;
            }
            let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            if bytes == 0 || bytes > MAX_INPUT_BYTES {
                continue;
            }
            inputs.push(CadInput {
                relative_path: format!("{CAD_INPUTS_DIR}/{name}"),
                name: name.to_owned(),
                bytes,
                kind,
            });
        }
        inputs.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(inputs)
    }

    pub fn import_model(&self, source_path: &str) -> Result<CadInput, String> {
        let source = PathBuf::from(source_path.trim());
        if !source.is_absolute() {
            return Err("Выберите файл модели через системный диалог.".to_owned());
        }
        let metadata = fs::metadata(&source)
            .map_err(|error| format!("Не удалось открыть файл модели: {error}"))?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_INPUT_BYTES {
            return Err("Файл модели должен быть непустым и не больше 100 МБ.".to_owned());
        }
        let kind = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !CAD_INPUT_FORMATS.contains(&kind.as_str()) {
            return Err("Поддерживаются STL, OBJ, GLB и документы FreeCAD FCStd.".to_owned());
        }
        let bytes = fs::read(&source)
            .map_err(|error| format!("Не удалось прочитать файл модели: {error}"))?;
        if !looks_like_model(&bytes, &kind) {
            return Err("Файл не прошёл проверку сигнатуры выбранного формата.".to_owned());
        }
        let hash = sha256_bytes(&bytes);
        let name = format!("{}.{}", &hash[..16], kind);
        let relative = format!("{CAD_INPUTS_DIR}/{name}");
        let destination = self
            .storage
            .resolve_for_write(Path::new(&relative))
            .map_err(|error| format!("Не удалось сохранить файл модели: {error}"))?;
        if !destination.is_file() {
            let mut file = self
                .storage
                .open_write_file(Path::new(&relative), false)
                .map_err(|error| format!("Не удалось сохранить файл модели: {error}"))?;
            file.write_all(&bytes)
                .and_then(|_| file.flush())
                .map_err(|error| error.to_string())?;
        }
        Ok(CadInput {
            relative_path: relative,
            name,
            bytes: bytes.len() as u64,
            kind,
        })
    }

    pub fn enqueue_parametric(&self, parameters: CadParameters) -> Result<CadJobView, String> {
        let parameters = parameters.validate()?;
        let engines = self.engine_views(false);
        let cadquery = engines
            .iter()
            .find(|engine| engine.id == "cadquery")
            .ok_or_else(|| "Состояние параметрического движка неизвестно.".to_owned())?;
        if !(cadquery.installed && cadquery.compatible) {
            return Err(cadquery.detail.clone());
        }
        ensure_free_space(
            self.storage.canonical(),
            MIN_FREE_BYTES,
            "расчёта и проверки 3D-детали",
        )?;
        let label = parameters.label();
        let parameters_json =
            serde_json::to_string(&parameters).map_err(|error| error.to_string())?;
        let provenance = json!({
            "engine": {
                "name": "CadQuery",
                "version": CADQUERY_VERSION,
                "cadquery_ocp": engine_ocp_version(cadquery),
                "tessellation_tolerance_mm": 0.05,
                "tessellation_angular_tolerance_rad": 0.2,
            },
            "validator": {"name": "trimesh", "version": TRIMESH_VERSION},
            "template": parameters.template(),
            "script_name": "cad_build.py",
            "script_sha256": sha256_bytes(CAD_BUILD_SCRIPT.as_bytes()),
            "probe_sha256": sha256_bytes(CAD_PROBE_SCRIPT.as_bytes()),
            "license": PARAMETRIC_LICENSE,
            "units": "mm",
            "local_only": true,
            "sandbox": "restricted-lua-low-integrity",
        });
        self.insert_job(
            "parametric",
            Some(parameters.template()),
            &label,
            &parameters_json,
            &provenance,
        )
    }

    pub fn enqueue_conversion(
        &self,
        source: &str,
        target_format: &str,
    ) -> Result<CadJobView, String> {
        let (relative, name, kind, bytes, sha256) = self.known_input(source)?;
        let target = target_format.trim().to_ascii_lowercase();
        let engines = self.engine_views(false);
        let (job_kind, engine_id, engine_name, license, label): (&str, &str, &str, &str, String) =
            if kind == "fcstd" {
                if target != "step" {
                    return Err("Документ FreeCAD FCStd экспортируется только в STEP.".to_owned());
                }
                let label = format!("FreeCADCmd · FCStd → STEP · {name}");
                ("freecad_step", "freecad", "FreeCADCmd", "LGPL-2.1", label)
            } else {
                if !CAD_BLENDER_TARGETS.contains(&target.as_str()) {
                    return Err(
                        "Blender-конвертация поддерживает форматы STL, OBJ и GLB.".to_owned()
                    );
                }
                if target == kind {
                    return Err("Выберите формат, отличный от формата исходного файла.".to_owned());
                }
                let label = format!(
                    "Blender · {} → {} · {name}",
                    kind.to_ascii_uppercase(),
                    target.to_ascii_uppercase()
                );
                ("blender_convert", "blender", "Blender", "GPL-3.0", label)
            };
        let engine = engines
            .iter()
            .find(|engine| engine.id == engine_id)
            .ok_or_else(|| format!("Состояние движка {engine_name} неизвестно."))?;
        if !(engine.installed && engine.compatible) {
            return Err(engine.detail.clone());
        }
        ensure_free_space(
            self.storage.canonical(),
            MIN_FREE_BYTES,
            "конвертации и проверки 3D-модели",
        )?;
        let request = ConversionRequest {
            source: relative.clone(),
            source_kind: kind.clone(),
            target_kind: target.clone(),
        };
        let parameters_json = serde_json::to_string(&request).map_err(|error| error.to_string())?;
        let provenance = json!({
            "engine": {"name": engine_name, "version": engine.version.clone()},
            "validator": if job_kind == "blender_convert" {
                json!({"name": "trimesh", "version": TRIMESH_VERSION})
            } else {
                json!({"name": "CadQuery/OCCT", "version": CADQUERY_VERSION})
            },
            "license": license,
            "source": {"relative_path": relative, "sha256": sha256, "bytes": bytes},
            "conversion": {"from": kind, "to": target},
            "units": "mm",
            "local_only": true,
            "sandbox": "restricted-lua-low-integrity",
        });
        self.insert_job(job_kind, None, &label, &parameters_json, &provenance)
    }

    pub fn cancel_job(&self, id: i64) -> Result<CadJobView, String> {
        let job = self.get_job(id)?;
        if matches!(job.status.as_str(), "completed" | "failed" | "cancelled") {
            return Ok(job);
        }
        let now = now_ms();
        {
            let connection = self
                .jobs
                .lock()
                .map_err(|_| "Cad queue lock poisoned".to_owned())?;
            connection
                .execute(
                    "UPDATE cad_jobs SET status='cancelled', error_code='cancelled', error=?1, \
                     finished_at_unix_ms=?2, updated_at_unix_ms=?2 \
                     WHERE id=?3 AND status IN ('queued','running')",
                    params![
                        "Отменено пользователем. Незавершённый результат не публикуется.",
                        now,
                        id
                    ],
                )
                .map_err(|error| error.to_string())?;
        }
        self.get_job(id)
    }

    pub fn retry_job(&self, id: i64) -> Result<CadJobView, String> {
        let job = self.get_job(id)?;
        match job.kind.as_str() {
            "parametric" => {
                let parameters: CadParameters = serde_json::from_value(job.parameters)
                    .map_err(|error| format!("Параметры задания повреждены: {error}"))?;
                self.enqueue_parametric(parameters)
            }
            "blender_convert" | "freecad_step" => {
                let request: ConversionRequest = serde_json::from_value(job.parameters)
                    .map_err(|error| format!("Параметры задания повреждены: {error}"))?;
                self.enqueue_conversion(&request.source, &request.target_kind)
            }
            other => Err(format!("Неизвестный вид задания: {other}")),
        }
    }

    /// Обрабатывает не больше одного задания из очереди. Вызывается фоновым
    /// потоком приложения и smoke-тестом.
    pub fn process_queue_once(&self) -> Result<(), String> {
        let Ok(_worker) = self.worker.try_lock() else {
            return Ok(());
        };
        let Some(job) = self.claim_next()? else {
            return Ok(());
        };
        if let Err(failure) = self.execute_job(&job) {
            self.finish_failed(job.id, &failure)?;
        }
        Ok(())
    }

    fn insert_job(
        &self,
        kind: &str,
        template: Option<&str>,
        label: &str,
        parameters_json: &str,
        provenance: &Value,
    ) -> Result<CadJobView, String> {
        let now = now_ms();
        let provenance_json = provenance.to_string();
        let id = {
            let connection = self
                .jobs
                .lock()
                .map_err(|_| "Cad queue lock poisoned".to_owned())?;
            connection
                .execute(
                    "INSERT INTO cad_jobs(kind, template, label, status, parameters_json, provenance_json, \
                     created_at_unix_ms, updated_at_unix_ms) VALUES(?1,?2,?3,'queued',?4,?5,?6,?6)",
                    params![kind, template, label, parameters_json, provenance_json, now],
                )
                .map_err(|error| error.to_string())?;
            connection.last_insert_rowid()
        };
        self.get_job(id)
    }

    fn claim_next(&self) -> Result<Option<QueueJob>, String> {
        let connection = self
            .jobs
            .lock()
            .map_err(|_| "Cad queue lock poisoned".to_owned())?;
        let candidate: Option<i64> = connection
            .query_row(
                "SELECT id FROM cad_jobs WHERE status='queued' ORDER BY id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        let Some(id) = candidate else {
            return Ok(None);
        };
        let now = now_ms();
        let changed = connection
            .execute(
                "UPDATE cad_jobs SET status='running', started_at_unix_ms=?1, updated_at_unix_ms=?1, \
                 error=NULL, error_code=NULL WHERE id=?2 AND status='queued'",
                params![now, id],
            )
            .map_err(|error| error.to_string())?;
        if changed == 0 {
            return Ok(None);
        }
        connection
            .query_row(
                "SELECT id, kind, parameters_json FROM cad_jobs WHERE id=?1",
                params![id],
                |row| {
                    Ok(QueueJob {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        parameters_json: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(|error| error.to_string())
    }

    fn execute_job(&self, job: &QueueJob) -> Result<(), JobFailure> {
        let workdir = self.create_workdir(job.id)?;
        let result = self.execute_job_in(job, &workdir);
        let _ = fs::remove_dir_all(external_path(&workdir));
        result
    }

    fn create_workdir(&self, job_id: i64) -> Result<PathBuf, JobFailure> {
        let workdir = self
            .sandbox_temp
            .join(format!("cad-job-{job_id}-{}", now_ms()));
        fs::create_dir_all(workdir.join("out")).map_err(|error| {
            JobFailure::internal(format!("cannot create job directory: {error}"))
        })?;
        mark_low_integrity_dir(&external_path(&workdir)).map_err(|error| {
            JobFailure::internal(format!("cannot label job directory: {error}"))
        })?;
        Ok(workdir)
    }

    fn execute_job_in(&self, job: &QueueJob, workdir: &Path) -> Result<(), JobFailure> {
        let out_dir = workdir.join("out");
        let staged = match job.kind.as_str() {
            "parametric" => self.run_parametric(workdir, &out_dir, &job.parameters_json)?,
            "blender_convert" => self.run_blender_convert(&out_dir, &job.parameters_json)?,
            "freecad_step" => self.run_freecad_step(&out_dir, &job.parameters_json)?,
            other => {
                return Err(JobFailure::new(
                    "invalid_request",
                    format!("Неизвестный вид задания: {other}"),
                ))
            }
        };
        self.publish(job.id, &staged)
    }

    fn run_parametric(
        &self,
        workdir: &Path,
        out_dir: &Path,
        parameters_json: &str,
    ) -> Result<StagedOutput, JobFailure> {
        let parameters: CadParameters = serde_json::from_str(parameters_json).map_err(|error| {
            JobFailure::new(
                "invalid_request",
                format!("Параметры детали повреждены: {error}"),
            )
        })?;
        let parameters = parameters
            .validate()
            .map_err(|error| JobFailure::new("invalid_request", error))?;
        let python = self.require_python()?;
        let build_script = self
            .write_runtime_script("runtime/cad/cad_build.py", CAD_BUILD_SCRIPT)
            .map_err(JobFailure::internal)?;
        let probe_script = self
            .write_runtime_script("runtime/cad/cad_probe.py", CAD_PROBE_SCRIPT)
            .map_err(JobFailure::internal)?;
        let request_path = workdir.join("request.json");
        fs::write(
            &request_path,
            serde_json::to_vec(&parameters).map_err(JobFailure::internal)?,
        )
        .map_err(|error| JobFailure::internal(format!("cannot write request: {error}")))?;
        let output = self
            .run_python(
                &python,
                &build_script,
                &[
                    external_path(&request_path).to_string_lossy().into_owned(),
                    external_path(out_dir).to_string_lossy().into_owned(),
                ],
                BUILD_TIMEOUT,
            )
            .map_err(|error| {
                JobFailure::new("engine", format!("CadQuery не запустился: {error}"))
            })?;
        check_python_success(&output, "CadQuery", "построения детали")?;
        let build: BuildReport =
            read_json_file(&out_dir.join("build-report.json")).map_err(|error| {
                JobFailure::new(
                    "engine",
                    format!("CadQuery не оставил отчёт о построении: {error}"),
                )
            })?;
        let stem = parameters.template();
        let step_path = out_dir.join(format!("{stem}.step"));
        let stl_path = out_dir.join(format!("{stem}.stl"));
        let report_path = out_dir.join("probe-report.json");
        let probe = self.run_probe(
            &python,
            &probe_script,
            Some(&stl_path),
            Some(&step_path),
            &report_path,
        )?;
        check_mesh_bytes(&stl_path, "STL").map_err(|error| JobFailure::new("validation", error))?;
        check_step_bytes(&step_path, "STEP")
            .map_err(|error| JobFailure::new("validation", error))?;
        let summary = validate_parametric(&parameters, &build, &probe)
            .map_err(|error| JobFailure::new("validation", error))?;
        Ok(StagedOutput {
            files: vec![
                StagedFile {
                    role: "step",
                    file_name: format!("{stem}.step"),
                    source: step_path,
                },
                StagedFile {
                    role: "stl",
                    file_name: format!("{stem}.stl"),
                    source: stl_path,
                },
            ],
            validation: serde_json::to_value(&summary).map_err(JobFailure::internal)?,
        })
    }

    fn run_blender_convert(
        &self,
        out_dir: &Path,
        parameters_json: &str,
    ) -> Result<StagedOutput, JobFailure> {
        let request: ConversionRequest =
            serde_json::from_str(parameters_json).map_err(|error| {
                JobFailure::new(
                    "invalid_request",
                    format!("Параметры конвертации повреждены: {error}"),
                )
            })?;
        let source = self
            .input_path(&request.source)
            .map_err(|error| JobFailure::new("component_missing", error))?;
        let stem = Path::new(&request.source)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("model");
        let file_name = format!("{stem}.{}", request.target_kind);
        let destination = out_dir.join(&file_name);
        let bytes = self
            .external
            .convert_blender(
                &source,
                &destination,
                &request.source_kind,
                &request.target_kind,
            )
            .map_err(|error| JobFailure::new("engine", error))?;
        if bytes > MAX_MESH_BYTES {
            return Err(JobFailure::new(
                "validation",
                format!("Результат конвертации слишком велик: {bytes} байт."),
            ));
        }
        let python = self.require_python()?;
        let probe_script = self
            .write_runtime_script("runtime/cad/cad_probe.py", CAD_PROBE_SCRIPT)
            .map_err(JobFailure::internal)?;
        let report_path = out_dir.join("probe-report.json");
        let probe = self.run_probe(
            &python,
            &probe_script,
            Some(&destination),
            None,
            &report_path,
        )?;
        let summary = validate_converted_mesh(&probe)
            .map_err(|error| JobFailure::new("validation", error))?;
        Ok(StagedOutput {
            files: vec![StagedFile {
                role: "mesh",
                file_name,
                source: destination,
            }],
            validation: serde_json::to_value(&summary).map_err(JobFailure::internal)?,
        })
    }

    fn run_freecad_step(
        &self,
        out_dir: &Path,
        parameters_json: &str,
    ) -> Result<StagedOutput, JobFailure> {
        let request: ConversionRequest =
            serde_json::from_str(parameters_json).map_err(|error| {
                JobFailure::new(
                    "invalid_request",
                    format!("Параметры экспорта повреждены: {error}"),
                )
            })?;
        let source = self
            .input_path(&request.source)
            .map_err(|error| JobFailure::new("component_missing", error))?;
        let stem = Path::new(&request.source)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("document");
        let file_name = format!("{stem}.step");
        let destination = out_dir.join(&file_name);
        self.external
            .export_step(&source, &destination)
            .map_err(|error| JobFailure::new("engine", error))?;
        check_step_bytes(&destination, "STEP")
            .map_err(|error| JobFailure::new("validation", error))?;
        let python = self.require_python()?;
        let probe_script = self
            .write_runtime_script("runtime/cad/cad_probe.py", CAD_PROBE_SCRIPT)
            .map_err(JobFailure::internal)?;
        let report_path = out_dir.join("probe-report.json");
        let probe = self.run_probe(
            &python,
            &probe_script,
            None,
            Some(&destination),
            &report_path,
        )?;
        let summary =
            validate_step_export(&probe).map_err(|error| JobFailure::new("validation", error))?;
        Ok(StagedOutput {
            files: vec![StagedFile {
                role: "step",
                file_name,
                source: destination,
            }],
            validation: serde_json::to_value(&summary).map_err(JobFailure::internal)?,
        })
    }

    fn publish(&self, job_id: i64, staged: &StagedOutput) -> Result<(), JobFailure> {
        if !self.job_is_running(job_id)? {
            return Err(JobFailure::new(
                "cancelled",
                "Отменено пользователем. Результат не опубликован.",
            ));
        }
        let directory = format!("{CAD_JOBS_DIR}/{job_id}");
        self.storage
            .create_dir_all(Path::new(&directory))
            .map_err(JobFailure::internal)?;
        let mut files = Vec::new();
        for file in &staged.files {
            let bytes = fs::read(&file.source).map_err(|error| {
                JobFailure::internal(format!("cannot read staged result: {error}"))
            })?;
            let relative = format!("{directory}/{}", file.file_name);
            self.write_storage_bytes(&relative, &bytes)?;
            files.push(json!({
                "role": file.role,
                "file_name": file.file_name,
                "relative_path": relative,
                "bytes": bytes.len(),
                "sha256": sha256_bytes(&bytes),
            }));
        }
        let report = serde_json::to_vec_pretty(&json!({
            "job_id": job_id,
            "validation": staged.validation,
        }))
        .map_err(JobFailure::internal)?;
        let report_relative = format!("{directory}/validation.json");
        self.write_storage_bytes(&report_relative, &report)?;
        files.push(json!({
            "role": "report",
            "file_name": "validation.json",
            "relative_path": report_relative,
            "bytes": report.len(),
            "sha256": sha256_bytes(&report),
        }));
        let outputs = json!({"files": files, "validation": staged.validation});
        let now = now_ms();
        let connection = self
            .jobs
            .lock()
            .map_err(|_| JobFailure::internal("Cad queue lock poisoned"))?;
        let changed = connection
            .execute(
                "UPDATE cad_jobs SET status='completed', outputs_json=?1, validation_json=?2, \
                 error=NULL, error_code=NULL, finished_at_unix_ms=?3, updated_at_unix_ms=?3 \
                 WHERE id=?4 AND status='running'",
                params![
                    outputs.to_string(),
                    staged.validation.to_string(),
                    now,
                    job_id
                ],
            )
            .map_err(JobFailure::internal)?;
        drop(connection);
        if changed == 0 {
            let _ = fs::remove_dir_all(self.storage.canonical().join(&directory));
            return Err(JobFailure::new(
                "cancelled",
                "Отменено пользователем. Результат не опубликован.",
            ));
        }
        Ok(())
    }

    fn job_is_running(&self, job_id: i64) -> Result<bool, JobFailure> {
        let connection = self
            .jobs
            .lock()
            .map_err(|_| JobFailure::internal("Cad queue lock poisoned"))?;
        let status: Option<String> = connection
            .query_row(
                "SELECT status FROM cad_jobs WHERE id=?1",
                params![job_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(JobFailure::internal)?;
        Ok(status.as_deref() == Some("running"))
    }

    fn finish_failed(&self, job_id: i64, failure: &JobFailure) -> Result<(), String> {
        let now = now_ms();
        let connection = self
            .jobs
            .lock()
            .map_err(|_| "Cad queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE cad_jobs SET status='failed', error=?1, error_code=?2, \
                 finished_at_unix_ms=?3, updated_at_unix_ms=?3 WHERE id=?4 AND status='running'",
                params![failure.message, failure.code, now, job_id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn write_storage_bytes(&self, relative: &str, bytes: &[u8]) -> Result<(), JobFailure> {
        let mut file = self
            .storage
            .open_write_file(Path::new(relative), false)
            .map_err(|error| JobFailure::internal(format!("cannot publish {relative}: {error}")))?;
        file.write_all(bytes)
            .and_then(|_| file.flush())
            .map_err(|error| JobFailure::internal(format!("cannot write {relative}: {error}")))
    }

    fn write_runtime_script(&self, relative: &str, contents: &str) -> Result<PathBuf, String> {
        let mut file = self
            .storage
            .open_write_file(Path::new(relative), false)
            .map_err(|error| error.to_string())?;
        file.write_all(contents.as_bytes())
            .and_then(|_| file.flush())
            .map_err(|error| error.to_string())?;
        Ok(self.storage.canonical().join(relative))
    }

    fn python_executable(&self) -> PathBuf {
        self.storage
            .canonical()
            .join(CADQUERY_RUNTIME_DIR)
            .join("Scripts")
            .join("python.exe")
    }

    fn require_python(&self) -> Result<PathBuf, JobFailure> {
        let python = self.python_executable();
        if !python.is_file() {
            return Err(JobFailure::new(
                "component_missing",
                format!(
                    "Параметрический движок CadQuery {CADQUERY_VERSION} не установлен. Подготовьте локальную среду {CADQUERY_RUNTIME_DIR} скриптом scripts/prepare-cadquery-runtime.ps1."
                ),
            ));
        }
        Ok(python)
    }

    fn run_python(
        &self,
        python: &Path,
        script: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<ProcessOutput, String> {
        prepare_sandbox_directory(&self.sandbox_temp)?;
        let mut env = sandboxed_environment(&self.sandbox_temp);
        env.insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
        let mut full_args = vec![
            "-I".to_owned(),
            "-B".to_owned(),
            external_path(script).to_string_lossy().into_owned(),
        ];
        full_args.extend(args.iter().cloned());
        run_bounded(
            &ProcessSpec {
                program: python.to_path_buf(),
                args: full_args,
                cwd: external_path(self.storage.canonical()),
                env,
                sandbox: SandboxPolicy::Restricted,
            },
            timeout,
            OUTPUT_LIMIT,
        )
        .map_err(|error| error.to_string())
    }

    fn run_probe(
        &self,
        python: &Path,
        probe_script: &Path,
        mesh_path: Option<&Path>,
        step_path: Option<&Path>,
        report_path: &Path,
    ) -> Result<ProbeReport, JobFailure> {
        let output = self
            .run_python(
                python,
                probe_script,
                &[
                    mesh_path
                        .map(|path| external_path(path).to_string_lossy().into_owned())
                        .unwrap_or_else(|| "-".to_owned()),
                    step_path
                        .map(|path| external_path(path).to_string_lossy().into_owned())
                        .unwrap_or_else(|| "-".to_owned()),
                    external_path(report_path).to_string_lossy().into_owned(),
                ],
                PROBE_TIMEOUT,
            )
            .map_err(|error| {
                JobFailure::new(
                    "engine",
                    format!("Проверка геометрии не запустилась: {error}"),
                )
            })?;
        let report: Option<ProbeReport> = fs::read(report_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        match report {
            Some(report) if report.ok => Ok(report),
            Some(report) => Err(JobFailure::new(
                "validation",
                format!(
                    "Проверка геометрии не выполнена: {}",
                    report
                        .error
                        .unwrap_or_else(|| "неизвестная причина".to_owned())
                ),
            )),
            None => {
                check_python_success(&output, "Проверка геометрии", "анализа результата")?;
                Err(JobFailure::new(
                    "validation",
                    "Проверка геометрии не оставила отчёт.",
                ))
            }
        }
    }

    fn known_input(&self, source: &str) -> Result<(String, String, String, u64, String), String> {
        let name = source
            .strip_prefix(&format!("{CAD_INPUTS_DIR}/"))
            .ok_or_else(|| "Выберите файл из списка импортированных моделей.".to_owned())?;
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err("Недопустимое имя импортированной модели.".to_owned());
        }
        let path = self.input_path(source)?;
        let kind = Path::new(name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let bytes = fs::metadata(&path)
            .map_err(|error| format!("Импортированная модель недоступна: {error}"))?
            .len();
        crate::local_models::validate_cad_file(&path, &kind)?;
        let sha256 = sha256_file(&path)?;
        Ok((source.to_owned(), name.to_owned(), kind, bytes, sha256))
    }

    fn input_path(&self, relative: &str) -> Result<PathBuf, String> {
        let name = relative
            .strip_prefix(&format!("{CAD_INPUTS_DIR}/"))
            .ok_or_else(|| {
                "Импортированный файл должен находиться в media/cad/inputs.".to_owned()
            })?;
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err("Недопустимое имя импортированной модели.".to_owned());
        }
        let path = self
            .storage
            .resolve_for_read(Path::new(relative))
            .map_err(|error| format!("Импортированная модель недоступна: {error}"))?;
        if !path.is_file() {
            return Err("Импортированная модель была удалена. Импортируйте файл снова.".to_owned());
        }
        Ok(path)
    }

    fn engine_views(&self, refresh: bool) -> Vec<CadEngineView> {
        {
            let Ok(cache) = self.engines.lock() else {
                return self.probe_engines();
            };
            if !refresh {
                if let Some((checked, views)) = cache.as_ref() {
                    if checked.elapsed() < ENGINE_CACHE_TTL {
                        return views.clone();
                    }
                }
            }
        }
        let views = self.probe_engines();
        if let Ok(mut cache) = self.engines.lock() {
            *cache = Some((Instant::now(), views.clone()));
        }
        views
    }

    fn probe_engines(&self) -> Vec<CadEngineView> {
        let mut views = Vec::new();
        let blender_version = pinned_version("blender");
        views.push(match self.external.blender_executable() {
            None => CadEngineView {
                id: "blender".to_owned(),
                name: "Blender".to_owned(),
                role: "Конвертация STL, OBJ и GLB в изолированном процессе".to_owned(),
                license: "GPL-3.0".to_owned(),
                required_version: blender_version,
                installed: false,
                compatible: false,
                version: None,
                detail: ExternalEngineService::blender_missing_message().to_owned(),
                executable: None,
            },
            Some(executable) => match self.external.blender_version() {
                Ok(version) => {
                    let compatible = version.version == blender_version;
                    CadEngineView {
                        id: "blender".to_owned(),
                        name: "Blender".to_owned(),
                        role: "Конвертация STL, OBJ и GLB в изолированном процессе".to_owned(),
                        license: "GPL-3.0".to_owned(),
                        required_version: blender_version.clone(),
                        installed: true,
                        compatible,
                        version: Some(version.version.clone()),
                        detail: if compatible {
                            format!(
                                "Blender {} готов: конвертация выполняется в restricted-песочнице.",
                                version.version
                            )
                        } else {
                            format!(
                                "Найден Blender {}. Каталог UAW закрепляет версию {blender_version}: установите её в разделе «Оборудование и движки».",
                                version.version
                            )
                        },
                        executable: Some(display_path(&executable)),
                    }
                }
                Err(error) => CadEngineView {
                    id: "blender".to_owned(),
                    name: "Blender".to_owned(),
                    role: "Конвертация STL, OBJ и GLB в изолированном процессе".to_owned(),
                    license: "GPL-3.0".to_owned(),
                    required_version: blender_version,
                    installed: true,
                    compatible: false,
                    version: None,
                    detail: format!("Blender найден, но проверка версии не удалась: {error}"),
                    executable: Some(display_path(&executable)),
                },
            },
        });
        let freecad_version = pinned_version("freecad");
        views.push(match self.external.freecad_executable() {
            None => CadEngineView {
                id: "freecad".to_owned(),
                name: "FreeCADCmd".to_owned(),
                role: "Экспорт документов FCStd в STEP".to_owned(),
                license: "LGPL-2.1".to_owned(),
                required_version: freecad_version,
                installed: false,
                compatible: false,
                version: None,
                detail: ExternalEngineService::freecad_missing_message().to_owned(),
                executable: None,
            },
            Some(executable) => match self.external.freecad_version() {
                Ok(version) => {
                    let compatible = version.version == freecad_version
                        || version.version.starts_with(&format!("{freecad_version}."));
                    CadEngineView {
                        id: "freecad".to_owned(),
                        name: "FreeCADCmd".to_owned(),
                        role: "Экспорт документов FCStd в STEP".to_owned(),
                        license: "LGPL-2.1".to_owned(),
                        required_version: freecad_version.clone(),
                        installed: true,
                        compatible,
                        version: Some(version.version.clone()),
                        detail: if compatible {
                            format!(
                                "FreeCADCmd {} готов: экспорт STEP выполняется в restricted-песочнице.",
                                version.version
                            )
                        } else {
                            format!(
                                "Найден FreeCADCmd {}. Каталог UAW закрепляет версию {freecad_version}: установите её в разделе «Оборудование и движки».",
                                version.version
                            )
                        },
                        executable: Some(display_path(&executable)),
                    }
                }
                Err(error) => CadEngineView {
                    id: "freecad".to_owned(),
                    name: "FreeCADCmd".to_owned(),
                    role: "Экспорт документов FCStd в STEP".to_owned(),
                    license: "LGPL-2.1".to_owned(),
                    required_version: freecad_version,
                    installed: true,
                    compatible: false,
                    version: None,
                    detail: format!("FreeCADCmd найден, но проверка версии не удалась: {error}"),
                    executable: Some(display_path(&executable)),
                },
            },
        });
        views.push(self.cadquery_view());
        views
    }

    fn cadquery_view(&self) -> CadEngineView {
        let required = format!("CadQuery {CADQUERY_VERSION} · trimesh {TRIMESH_VERSION}");
        let python = self.python_executable();
        let base = CadEngineView {
            id: "cadquery".to_owned(),
            name: "CadQuery".to_owned(),
            role: "Параметрические детали STEP/STL и проверка геометрии trimesh".to_owned(),
            license: PARAMETRIC_LICENSE.to_owned(),
            required_version: required,
            installed: false,
            compatible: false,
            version: None,
            detail: String::new(),
            executable: None,
        };
        if !python.is_file() {
            return CadEngineView {
                detail: format!(
                    "Параметрический движок не установлен. Подготовьте локальную среду {CADQUERY_RUNTIME_DIR} командой: pwsh -File scripts/prepare-cadquery-runtime.ps1"
                ),
                ..base
            };
        }
        match self.probe_python_versions(&python) {
            Ok(value) => {
                let cadquery = string_field(&value, "cadquery");
                let trimesh = string_field(&value, "trimesh");
                let ocp = string_field(&value, "cadquery_ocp");
                let numpy = string_field(&value, "numpy");
                let compatible = cadquery.as_deref() == Some(CADQUERY_VERSION)
                    && trimesh.as_deref() == Some(TRIMESH_VERSION);
                CadEngineView {
                    installed: true,
                    compatible,
                    version: Some(format!(
                        "CadQuery {} · OCP {} · trimesh {} · NumPy {}",
                        cadquery.as_deref().unwrap_or("?"),
                        ocp.as_deref().unwrap_or("?"),
                        trimesh.as_deref().unwrap_or("?"),
                        numpy.as_deref().unwrap_or("?")
                    )),
                    detail: if compatible {
                        "CadQuery и trimesh закреплённых версий готовы.".to_owned()
                    } else {
                        format!(
                            "Установлены другие версии: нужны CadQuery {CADQUERY_VERSION} и trimesh {TRIMESH_VERSION}. Подготовьте среду заново скриптом scripts/prepare-cadquery-runtime.ps1."
                        )
                    },
                    executable: Some(display_path(&python)),
                    ..base
                }
            }
            Err(error) => CadEngineView {
                installed: true,
                detail: format!("Среда CadQuery найдена, но проверка не удалась: {error}"),
                executable: Some(display_path(&python)),
                ..base
            },
        }
    }

    fn probe_python_versions(&self, python: &Path) -> Result<Value, String> {
        let script =
            self.write_runtime_script("runtime/cad/cad_versions.py", CAD_VERSIONS_SCRIPT)?;
        let output = self.run_python(python, &script, &[], VERSION_TIMEOUT)?;
        if output.timed_out {
            return Err("Python не ответил за 60 секунд".to_owned());
        }
        if !output.status.is_some_and(|status| status.success()) {
            return Err(tail_text(&output.stderr, 400));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text
            .lines()
            .rev()
            .find(|line| line.trim_start().starts_with('{'))
            .ok_or_else(|| "нет JSON с версиями".to_owned())?;
        serde_json::from_str(line.trim()).map_err(|error| error.to_string())
    }
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<CadJobView> {
    let parameters_json: String = row.get(5)?;
    let provenance_json: Option<String> = row.get(6)?;
    let outputs_json: Option<String> = row.get(7)?;
    let validation_json: Option<String> = row.get(8)?;
    Ok(CadJobView {
        id: row.get(0)?,
        kind: row.get(1)?,
        template: row.get(2)?,
        label: row.get(3)?,
        status: row.get(4)?,
        parameters: serde_json::from_str(&parameters_json).unwrap_or(Value::Null),
        provenance: provenance_json.and_then(|text| serde_json::from_str(&text).ok()),
        outputs: outputs_json.and_then(|text| serde_json::from_str(&text).ok()),
        validation: validation_json.and_then(|text| serde_json::from_str(&text).ok()),
        error: row.get(9)?,
        error_code: row.get(10)?,
        created_at_unix_ms: row.get(11)?,
        started_at_unix_ms: row.get(12)?,
        finished_at_unix_ms: row.get(13)?,
        updated_at_unix_ms: row.get(14)?,
    })
}

fn check_python_success(output: &ProcessOutput, name: &str, stage: &str) -> Result<(), JobFailure> {
    if output.timed_out {
        return Err(JobFailure::new(
            "timeout",
            format!(
                "{name}: превышен лимит времени на {stage}. Процесс остановлен, результат не опубликован."
            ),
        ));
    }
    if !output.status.is_some_and(|status| status.success()) {
        return Err(JobFailure::new(
            "engine",
            format!(
                "{name}: ошибка на этапе {stage}: {}",
                tail_text(&output.stderr, 800)
            ),
        ));
    }
    Ok(())
}

fn validate_parametric(
    parameters: &CadParameters,
    build: &BuildReport,
    probe: &ProbeReport,
) -> Result<GeometrySummary, String> {
    let template = parameters.template();
    let expected = parameters.expected_extents();
    if build.template != template {
        return Err(format!(
            "Отчёт CadQuery относится к шаблону {}, а не к {template}.",
            build.template
        ));
    }
    if build.units != "mm" {
        return Err("CadQuery вернул размеры не в миллиметрах.".to_owned());
    }
    if build.solids != 1 || !build.valid {
        return Err(format!(
            "Построенная деталь не прошла проверку BRep: тел {}, корректность {}.",
            build.solids, build.valid
        ));
    }
    if !build.volume_mm3.is_finite() || build.volume_mm3 <= 0.0 {
        return Err("Объём построенной детали не положителен.".to_owned());
    }
    compare_extents(&build.extents_mm, &expected, EXTENT_TOLERANCE_MM, "BRep")?;
    let mesh = probe
        .mesh
        .as_ref()
        .ok_or_else(|| "Проверка не вернула измерения сетки STL.".to_owned())?;
    check_mesh(mesh)?;
    compare_extents(
        &mesh.extents_mm,
        &expected,
        EXTENT_TOLERANCE_MM,
        "сетка STL",
    )?;
    if !volumes_match(mesh.volume_mm3, build.volume_mm3) {
        return Err(format!(
            "Объём сетки STL ({:.2} мм³) расходится с объёмом BRep ({:.2} мм³) больше чем на 1%.",
            mesh.volume_mm3, build.volume_mm3
        ));
    }
    let step = probe
        .step
        .as_ref()
        .ok_or_else(|| "Проверка не вернула измерения STEP.".to_owned())?;
    check_step(step, &expected)?;
    if !volumes_match(step.volume_mm3, build.volume_mm3) {
        return Err(format!(
            "Объём STEP ({:.2} мм³) расходится с объёмом BRep ({:.2} мм³) больше чем на 1%.",
            step.volume_mm3, build.volume_mm3
        ));
    }
    Ok(GeometrySummary {
        kind: "parametric".to_owned(),
        units: "mm".to_owned(),
        vertices: Some(mesh.vertices),
        faces: Some(mesh.faces),
        watertight: Some(mesh.watertight),
        is_volume: Some(mesh.is_volume),
        degenerate_faces: Some(mesh.degenerate_faces),
        euler_number: Some(mesh.euler_number),
        mesh_volume_mm3: Some(mesh.volume_mm3),
        brep_volume_mm3: Some(build.volume_mm3),
        extents_mm: mesh.extents_mm,
        expected_extents_mm: Some(expected),
        step_solids: Some(step.solids),
        step_volume_mm3: Some(step.volume_mm3),
        step_valid: Some(step.valid),
        tolerance_mm: EXTENT_TOLERANCE_MM,
        volume_tolerance_ratio: VOLUME_TOLERANCE_RATIO,
    })
}

fn validate_converted_mesh(probe: &ProbeReport) -> Result<GeometrySummary, String> {
    let mesh = probe
        .mesh
        .as_ref()
        .ok_or_else(|| "Проверка не вернула измерения сконвертированной сетки.".to_owned())?;
    check_mesh(mesh)?;
    for extent in mesh.extents_mm {
        if !extent.is_finite() || extent <= 0.0 || extent > 100_000.0 {
            return Err(format!(
                "Габариты сконвертированной сетки неразумны: {:?} мм. Возможно, неверные единицы или пустой результат.",
                mesh.extents_mm
            ));
        }
    }
    Ok(GeometrySummary {
        kind: "blender_convert".to_owned(),
        units: "mm".to_owned(),
        vertices: Some(mesh.vertices),
        faces: Some(mesh.faces),
        watertight: Some(mesh.watertight),
        is_volume: Some(mesh.is_volume),
        degenerate_faces: Some(mesh.degenerate_faces),
        euler_number: Some(mesh.euler_number),
        mesh_volume_mm3: Some(mesh.volume_mm3),
        brep_volume_mm3: None,
        extents_mm: mesh.extents_mm,
        expected_extents_mm: None,
        step_solids: None,
        step_volume_mm3: None,
        step_valid: None,
        tolerance_mm: 0.0,
        volume_tolerance_ratio: 0.0,
    })
}

fn validate_step_export(probe: &ProbeReport) -> Result<GeometrySummary, String> {
    let step = probe
        .step
        .as_ref()
        .ok_or_else(|| "Проверка не вернула измерения экспортированного STEP.".to_owned())?;
    if !step.header_ok || !step.valid || step.solids == 0 {
        return Err(format!(
            "STEP не прошёл проверку: заголовок {}, тел {}, корректность {}.",
            step.header_ok, step.solids, step.valid
        ));
    }
    if !step.volume_mm3.is_finite() || step.volume_mm3 <= 0.0 {
        return Err("Объём экспортированного STEP не положителен.".to_owned());
    }
    for extent in step.extents_mm {
        if !extent.is_finite() || extent <= 0.0 || extent > 100_000.0 {
            return Err(format!(
                "Габариты STEP неразумны: {:?} мм. Возможно, неверные единицы или пустой результат.",
                step.extents_mm
            ));
        }
    }
    Ok(GeometrySummary {
        kind: "freecad_step".to_owned(),
        units: "mm".to_owned(),
        vertices: None,
        faces: None,
        watertight: None,
        is_volume: None,
        degenerate_faces: None,
        euler_number: None,
        mesh_volume_mm3: None,
        brep_volume_mm3: Some(step.volume_mm3),
        extents_mm: step.extents_mm,
        expected_extents_mm: None,
        step_solids: Some(step.solids),
        step_volume_mm3: Some(step.volume_mm3),
        step_valid: Some(step.valid),
        tolerance_mm: 0.0,
        volume_tolerance_ratio: 0.0,
    })
}

fn check_mesh(mesh: &MeshReport) -> Result<(), String> {
    if !mesh.finite {
        return Err(
            "Сетка содержит нечисловые или бесконечные координаты (NaN/Infinity).".to_owned(),
        );
    }
    if !mesh.indices_valid {
        return Err("Индексы граней сетки выходят за пределы списка вершин.".to_owned());
    }
    if mesh.faces == 0 || mesh.vertices == 0 {
        return Err("Сетка пуста: нет вершин или граней.".to_owned());
    }
    if mesh.degenerate_faces > 0 {
        return Err(format!(
            "Сетка содержит {} вырожденных граней нулевой площади.",
            mesh.degenerate_faces
        ));
    }
    if !mesh.watertight {
        return Err(
            "Сетка не замкнута (не watertight): модель нельзя считать готовой к печати или конвертации."
                .to_owned(),
        );
    }
    if !mesh.is_volume {
        return Err("Сетка не описывает корректный объём: проверьте ориентацию граней.".to_owned());
    }
    if !mesh.volume_mm3.is_finite() || mesh.volume_mm3 <= 0.0 {
        return Err("Объём сетки не положителен.".to_owned());
    }
    for extent in mesh.extents_mm {
        if !extent.is_finite() || extent <= 0.0 {
            return Err("Габариты сетки должны быть конечными положительными числами.".to_owned());
        }
    }
    Ok(())
}

fn check_step(step: &StepReport, expected: &[f64; 3]) -> Result<(), String> {
    if !step.header_ok {
        return Err(
            "Файл STEP не содержит корректных заголовка и завершения ISO-10303-21.".to_owned(),
        );
    }
    if step.solids != 1 || !step.valid {
        return Err(format!(
            "STEP не прошёл повторный импорт: тел {}, корректность {}.",
            step.solids, step.valid
        ));
    }
    if !step.volume_mm3.is_finite() || step.volume_mm3 <= 0.0 {
        return Err("Объём STEP не положителен.".to_owned());
    }
    compare_extents(&step.extents_mm, expected, EXTENT_TOLERANCE_MM, "STEP")
}

fn compare_extents(
    actual: &[f64; 3],
    expected: &[f64; 3],
    tolerance: f64,
    label: &str,
) -> Result<(), String> {
    for index in 0..3 {
        if !actual[index].is_finite() || (actual[index] - expected[index]).abs() > tolerance {
            return Err(format!(
                "Габариты ({label}) не совпадают с параметрами: получено {:?} мм, ожидалось {:?} мм (ось {}). Возможны неверные единицы или потеря геометрии.",
                actual,
                expected,
                ["X", "Y", "Z"][index]
            ));
        }
    }
    Ok(())
}

fn volumes_match(actual: f64, expected: f64) -> bool {
    if !actual.is_finite() || !expected.is_finite() || expected <= 0.0 {
        return false;
    }
    (actual - expected).abs() / expected <= VOLUME_TOLERANCE_RATIO
}

fn check_mesh_bytes(path: &Path, label: &str) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|_| format!("Файл {label} не был создан."))?;
    if !metadata.is_file() || metadata.len() < 15 || metadata.len() > MAX_MESH_BYTES {
        return Err(format!(
            "Размер файла {label} вне допустимых пределов: {} байт.",
            metadata.len()
        ));
    }
    let header =
        read_prefix(path, 84).map_err(|error| format!("Не удалось прочитать {label}: {error}"))?;
    if header.starts_with(b"solid") {
        return Ok(());
    }
    if header.len() < 84 {
        return Err(format!("Файл {label} слишком короткий."));
    }
    let triangles = u32::from_le_bytes([header[80], header[81], header[82], header[83]]);
    let expected = 84u64 + 50u64 * u64::from(triangles);
    if triangles == 0 || expected != metadata.len() {
        return Err(format!(
            "Файл {label} повреждён: двоичный STL заявляет {triangles} треугольников ({expected} байт), файл содержит {} байт.",
            metadata.len()
        ));
    }
    Ok(())
}

fn check_step_bytes(path: &Path, label: &str) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|_| format!("Файл {label} не был создан."))?;
    if !metadata.is_file() || metadata.len() < 32 || metadata.len() > MAX_STEP_BYTES {
        return Err(format!(
            "Размер файла {label} вне допустимых пределов: {} байт.",
            metadata.len()
        ));
    }
    let bytes = fs::read(path).map_err(|error| format!("Не удалось прочитать {label}: {error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim_start();
    if !trimmed.starts_with("ISO-10303-21;") || !text.contains("END-ISO-10303-21;") {
        return Err(format!(
            "Файл {label} не является корректным STEP (нет заголовка или завершения ISO-10303-21)."
        ));
    }
    Ok(())
}

fn read_prefix(path: &Path, length: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut buffer = vec![0u8; length];
    let mut read = 0;
    while read < length {
        let count = file.read(&mut buffer[read..])?;
        if count == 0 {
            break;
        }
        read += count;
    }
    buffer.truncate(read);
    Ok(buffer)
}

pub(crate) fn looks_like_model(bytes: &[u8], kind: &str) -> bool {
    match kind {
        "fcstd" => bytes.starts_with(b"PK\x03\x04"),
        "glb" => bytes.starts_with(b"glTF"),
        "stl" => {
            if bytes.len() >= 84 {
                let triangles = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]);
                if triangles > 0 && 84u64 + 50u64 * u64::from(triangles) == bytes.len() as u64 {
                    return true;
                }
            }
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
            head.trim_start().starts_with("solid") && head.contains("facet")
        }
        "obj" => {
            let sample = &bytes[..bytes.len().min(4096)];
            !sample.contains(&0)
                && String::from_utf8_lossy(sample)
                    .lines()
                    .any(|line| line.trim_start().starts_with("v "))
        }
        _ => false,
    }
}

fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn pinned_version(component_id: &str) -> String {
    components()
        .into_iter()
        .find(|spec| spec.id == component_id)
        .map(|spec| spec.version)
        .unwrap_or_default()
}

fn display_path(path: &Path) -> String {
    external_path(path).to_string_lossy().into_owned()
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn engine_ocp_version(view: &CadEngineView) -> Option<String> {
    let version = view.version.as_deref()?;
    version
        .split(" · ")
        .find_map(|part| part.strip_prefix("OCP ").map(|rest| rest.trim().to_owned()))
}

fn tail_text(bytes: &[u8], limit: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= limit {
        trimmed.to_owned()
    } else {
        chars[chars.len() - limit..].iter().collect()
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn sha256_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
const CAD_VERSIONS_SCRIPT: &str = r#"import importlib.metadata as metadata
import json


def version(name):
    try:
        return metadata.version(name)
    except Exception:
        return None


print(json.dumps({
    "cadquery": version("cadquery"),
    "cadquery_ocp": version("cadquery-ocp"),
    "trimesh": version("trimesh"),
    "numpy": version("numpy"),
}))
"#;

const CAD_BUILD_SCRIPT: &str = r#"import json
import os
import sys


def fail(message):
    sys.stderr.write(str(message) + "\n")
    sys.exit(1)


try:
    import cadquery as cq
except Exception as error:
    fail("cadquery import failed: %s" % error)

if len(sys.argv) < 3:
    fail("usage: cad_build.py request.json output-dir")
request_path, output_dir = sys.argv[1], sys.argv[2]
with open(request_path, "r", encoding="utf-8") as handle:
    params = json.load(handle)
template = params.get("template")


def mounting_plate(p):
    w = float(p["width"])
    d = float(p["depth"])
    t = float(p["thickness"])
    r = float(p["corner_radius"])
    hole_diameter = float(p["hole_diameter"])
    inset = float(p["hole_inset"])
    part = cq.Workplane("XY").rect(w, d).extrude(t)
    if r > 0:
        part = part.edges("|Z").fillet(r)
    if hole_diameter > 0:
        points = [
            (-w / 2 + inset, -d / 2 + inset),
            (w / 2 - inset, -d / 2 + inset),
            (-w / 2 + inset, d / 2 - inset),
            (w / 2 - inset, d / 2 - inset),
        ]
        part = part.faces(">Z").workplane().pushPoints(points).hole(hole_diameter)
    return part


def l_bracket(p):
    w = float(p["width"])
    d = float(p["depth"])
    h = float(p["height"])
    t = float(p["thickness"])
    base_hole_diameter = float(p["base_hole_diameter"])
    wall_hole_diameter = float(p["wall_hole_diameter"])
    inset = float(p["hole_inset"])
    profile = [(-d / 2, 0), (d / 2, 0), (d / 2, t), (-d / 2 + t, t), (-d / 2 + t, h), (-d / 2, h)]
    part = cq.Workplane("YZ").polyline(profile).close().extrude(w / 2, both=True)
    if base_hole_diameter > 0:
        for x in (-w / 2 + inset, w / 2 - inset):
            cutter = cq.Solid.makeCylinder(
                base_hole_diameter / 2, t + 2, cq.Vector(x, d / 2 - inset, -1), cq.Vector(0, 0, 1)
            )
            part = part.cut(cutter)
    if wall_hole_diameter > 0:
        zc = t + (h - t) / 2
        cutter = cq.Solid.makeCylinder(
            wall_hole_diameter / 2, t + 2, cq.Vector(0, -d / 2 - 1, zc), cq.Vector(0, 1, 0)
        )
        part = part.cut(cutter)
    return part


builders = {"mounting_plate": mounting_plate, "l_bracket": l_bracket}
if template not in builders:
    fail("unknown template: %r" % (template,))
try:
    part = builders[template](params)
except Exception as error:
    fail("build failed: %s" % error)

solids = part.solids().vals()
report = {"template": template, "solids": len(solids), "valid": False, "volume_mm3": 0.0, "extents_mm": [0.0, 0.0, 0.0]}
if len(solids) == 1:
    shape = part.val()
    box = shape.BoundingBox()
    report["valid"] = bool(shape.isValid())
    report["volume_mm3"] = float(shape.Volume())
    report["extents_mm"] = [float(box.xlen), float(box.ylen), float(box.zlen)]

step_path = os.path.join(output_dir, template + ".step")
stl_path = os.path.join(output_dir, template + ".stl")
try:
    cq.exporters.export(part, step_path)
    cq.exporters.export(part, stl_path, tolerance=0.05, angularTolerance=0.2)
except Exception as error:
    fail("export failed: %s" % error)
report["units"] = "mm"
with open(os.path.join(output_dir, "build-report.json"), "w", encoding="utf-8") as handle:
    json.dump(report, handle)
print(json.dumps(report))
"#;

const CAD_PROBE_SCRIPT: &str = r#"import json
import sys

mesh_path, step_path, report_path = sys.argv[1], sys.argv[2], sys.argv[3]
report = {"ok": True}


def fail(message):
    report["ok"] = False
    report["error"] = str(message)
    with open(report_path, "w", encoding="utf-8") as handle:
        json.dump(report, handle)
    sys.exit(2)


if mesh_path != "-":
    try:
        import numpy as np
        import trimesh

        mesh = trimesh.load(mesh_path, force="mesh")
        mesh.merge_vertices(merge_tex=True, merge_norm=True)
        vertices = np.asarray(mesh.vertices, dtype=np.float64)
        faces = np.asarray(mesh.faces, dtype=np.int64)
        finite = bool(np.isfinite(vertices).all())
        indices_valid = bool(
            faces.size == 0 or (int(faces.min()) >= 0 and int(faces.max()) < len(vertices))
        )
        degenerate = int((~mesh.nondegenerate_faces()).sum()) if len(faces) else 0
        report["mesh"] = {
            "vertices": int(len(vertices)),
            "faces": int(len(faces)),
            "finite": finite,
            "indices_valid": indices_valid,
            "watertight": bool(mesh.is_watertight),
            "is_volume": bool(mesh.is_volume),
            "degenerate_faces": degenerate,
            "euler_number": int(mesh.euler_number),
            "volume_mm3": float(mesh.volume),
            "area_mm2": float(mesh.area),
            "extents_mm": [float(value) for value in mesh.extents],
            "bounds_mm": [[float(value) for value in row] for row in mesh.bounds],
        }
    except Exception as error:
        fail("mesh analysis failed: %s" % error)

if step_path != "-":
    try:
        import cadquery as cq

        workplane = cq.importers.importStep(step_path)
        solids = workplane.solids().vals()
        volume = float(sum(float(solid.Volume()) for solid in solids))
        compound = cq.Compound.makeCompound(solids) if solids else None
        box = compound.BoundingBox() if compound is not None else None
        report["step"] = {
            "header_ok": True,
            "solids": int(len(solids)),
            "volume_mm3": volume,
            "extents_mm": [float(box.xlen), float(box.ylen), float(box.zlen)]
            if box is not None
            else [0.0, 0.0, 0.0],
            "valid": bool(solids) and bool(all(bool(solid.isValid()) for solid in solids)),
        }
    except Exception as error:
        fail("step analysis failed: %s" % error)

with open(report_path, "w", encoding="utf-8") as handle:
    json.dump(report, handle)
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn bracket() -> CadParameters {
        CadParameters::LBracket {
            width: 60.0,
            depth: 40.0,
            height: 50.0,
            thickness: 5.0,
            base_hole_diameter: 4.0,
            wall_hole_diameter: 4.0,
            hole_inset: 10.0,
        }
    }

    fn plate() -> CadParameters {
        CadParameters::MountingPlate {
            width: 80.0,
            depth: 50.0,
            thickness: 5.0,
            corner_radius: 6.0,
            hole_diameter: 5.0,
            hole_inset: 10.0,
        }
    }

    fn mesh() -> MeshReport {
        MeshReport {
            vertices: 390,
            faces: 788,
            finite: true,
            indices_valid: true,
            watertight: true,
            is_volume: true,
            degenerate_faces: 0,
            euler_number: -4,
            volume_mm3: 25311.8,
            extents_mm: [60.0, 40.0, 50.0],
        }
    }

    fn step() -> StepReport {
        StepReport {
            header_ok: true,
            solids: 1,
            volume_mm3: 25311.5,
            extents_mm: [60.0, 40.0, 50.0],
            valid: true,
        }
    }

    fn build() -> BuildReport {
        BuildReport {
            template: "l_bracket".to_owned(),
            solids: 1,
            valid: true,
            volume_mm3: 25311.5,
            extents_mm: [60.0, 40.0, 50.0],
            units: "mm".to_owned(),
        }
    }

    fn probe() -> ProbeReport {
        ProbeReport {
            ok: true,
            error: None,
            mesh: Some(mesh()),
            step: Some(step()),
        }
    }

    #[test]
    fn template_defaults_are_valid_and_serialize_with_template_tag() {
        let templates = templates();
        assert_eq!(templates.len(), 2);
        for template in &templates {
            let normalized = template
                .defaults
                .clone()
                .validate()
                .unwrap_or_else(|error| panic!("{}: {error}", template.id));
            assert_eq!(normalized.template(), template.id);
            let value = serde_json::to_value(&normalized).unwrap();
            assert_eq!(value["template"], template.id.as_str());
            assert_eq!(template.script_sha256.len(), 64);
        }
    }

    fn plate_custom(
        width: f64,
        depth: f64,
        thickness: f64,
        corner_radius: f64,
        hole_diameter: f64,
        hole_inset: f64,
    ) -> CadParameters {
        CadParameters::MountingPlate {
            width,
            depth,
            thickness,
            corner_radius,
            hole_diameter,
            hole_inset,
        }
    }

    #[test]
    fn mounting_plate_rejects_impossible_parameters() {
        let cases = [
            (plate_custom(10.0, 50.0, 5.0, 6.0, 5.0, 10.0), "Ширина"),
            (plate_custom(80.0, 50.0, 0.5, 6.0, 5.0, 10.0), "Толщина"),
            (
                plate_custom(80.0, 50.0, 5.0, 6.0, 1.0, 10.0),
                "Диаметр отверстия",
            ),
            (plate_custom(80.0, 50.0, 5.0, 6.0, 5.0, 2.0), "Отступ"),
            (
                plate_custom(80.0, 50.0, 5.0, 40.0, 5.0, 10.0),
                "Радиус скругления",
            ),
            (
                plate_custom(f64::NAN, 50.0, 5.0, 6.0, 5.0, 10.0),
                "конечным числом",
            ),
        ];
        for (candidate, needle) in cases {
            let error = candidate.validate().unwrap_err();
            assert!(error.contains(needle), "unexpected error: {error}");
        }
    }

    #[test]
    fn mounting_plate_without_holes_ignores_inset() {
        let normalized = CadParameters::MountingPlate {
            width: 80.0,
            depth: 50.0,
            thickness: 5.0,
            corner_radius: 6.0,
            hole_diameter: 0.0,
            hole_inset: 999.0,
        }
        .validate()
        .unwrap();
        assert_eq!(
            normalized,
            CadParameters::MountingPlate {
                width: 80.0,
                depth: 50.0,
                thickness: 5.0,
                corner_radius: 6.0,
                hole_diameter: 0.0,
                hole_inset: 0.0,
            }
        );
    }

    #[test]
    fn l_bracket_rejects_thick_wall_and_holes_that_do_not_fit() {
        let thick = CadParameters::LBracket {
            width: 60.0,
            depth: 40.0,
            height: 50.0,
            thickness: 30.0,
            base_hole_diameter: 4.0,
            wall_hole_diameter: 4.0,
            hole_inset: 10.0,
        };
        assert!(thick.validate().unwrap_err().contains("половины"));

        let wall_hole = CadParameters::LBracket {
            width: 60.0,
            depth: 40.0,
            height: 50.0,
            thickness: 5.0,
            base_hole_diameter: 4.0,
            wall_hole_diameter: 49.0,
            hole_inset: 10.0,
        };
        assert!(wall_hole.validate().unwrap_err().contains("стенки"));

        let base_hole = CadParameters::LBracket {
            width: 60.0,
            depth: 40.0,
            height: 50.0,
            thickness: 5.0,
            base_hole_diameter: 4.0,
            wall_hole_diameter: 4.0,
            hole_inset: 1.0,
        };
        assert!(base_hole.validate().unwrap_err().contains("основания"));

        assert_eq!(bracket().validate().unwrap(), bracket());
    }

    #[test]
    fn parametric_validation_accepts_consistent_reports() {
        let summary = validate_parametric(&bracket(), &build(), &probe()).unwrap();
        assert_eq!(summary.kind, "parametric");
        assert_eq!(summary.extents_mm, [60.0, 40.0, 50.0]);
        assert_eq!(summary.expected_extents_mm, Some([60.0, 40.0, 50.0]));
        assert_eq!(summary.step_solids, Some(1));
        assert_eq!(summary.watertight, Some(true));
    }

    #[test]
    fn parametric_validation_rejects_open_degenerate_and_nan_mesh() {
        let mut open = probe();
        open.mesh.as_mut().unwrap().watertight = false;
        assert!(validate_parametric(&bracket(), &build(), &open)
            .unwrap_err()
            .contains("не замкнута"));

        let mut degenerate = probe();
        degenerate.mesh.as_mut().unwrap().degenerate_faces = 2;
        assert!(validate_parametric(&bracket(), &build(), &degenerate)
            .unwrap_err()
            .contains("вырожденных"));

        let mut not_finite = probe();
        not_finite.mesh.as_mut().unwrap().finite = false;
        assert!(validate_parametric(&bracket(), &build(), &not_finite)
            .unwrap_err()
            .contains("NaN"));

        let mut bad_indices = probe();
        bad_indices.mesh.as_mut().unwrap().indices_valid = false;
        assert!(validate_parametric(&bracket(), &build(), &bad_indices)
            .unwrap_err()
            .contains("Индексы"));
    }

    #[test]
    fn parametric_validation_rejects_wrong_units_and_volume_mismatch() {
        let mut inches = build();
        inches.extents_mm = [60.0 * 25.4, 40.0 * 25.4, 50.0 * 25.4];
        assert!(validate_parametric(&bracket(), &inches, &probe())
            .unwrap_err()
            .contains("не совпадают"));

        let mut wrong_step_volume = probe();
        wrong_step_volume.step.as_mut().unwrap().volume_mm3 = 20000.0;
        assert!(
            validate_parametric(&bracket(), &build(), &wrong_step_volume)
                .unwrap_err()
                .contains("STEP")
        );

        let mut two_solids = build();
        two_solids.solids = 2;
        assert!(validate_parametric(&bracket(), &two_solids, &probe())
            .unwrap_err()
            .contains("BRep"));

        let mut bad_step = probe();
        bad_step.step.as_mut().unwrap().solids = 2;
        assert!(validate_parametric(&bracket(), &build(), &bad_step)
            .unwrap_err()
            .contains("STEP"));
    }

    #[test]
    fn conversion_validation_requires_closed_volume() {
        let probe = ProbeReport {
            ok: true,
            error: None,
            mesh: Some(mesh()),
            step: None,
        };
        assert_eq!(
            validate_converted_mesh(&probe).unwrap().kind,
            "blender_convert"
        );
        let mut open = probe;
        open.mesh.as_mut().unwrap().is_volume = false;
        assert!(validate_converted_mesh(&open)
            .unwrap_err()
            .contains("объём"));
    }

    #[test]
    fn step_export_validation_requires_solids() {
        let probe = ProbeReport {
            ok: true,
            error: None,
            mesh: None,
            step: Some(step()),
        };
        assert_eq!(validate_step_export(&probe).unwrap().kind, "freecad_step");
        let mut empty = probe;
        empty.step.as_mut().unwrap().solids = 0;
        assert!(validate_step_export(&empty).unwrap_err().contains("STEP"));
    }

    #[test]
    fn stl_and_step_byte_checks_reject_corrupted_files() {
        let directory = tempdir().unwrap();
        let ascii = directory.path().join("ascii.stl");
        fs::write(&ascii, "solid cube\nfacet normal 0 0 1\nendsolid cube\n").unwrap();
        assert!(check_mesh_bytes(&ascii, "STL").is_ok());

        let garbage = directory.path().join("garbage.stl");
        fs::write(&garbage, vec![0xABu8; 120]).unwrap();
        assert!(check_mesh_bytes(&garbage, "STL").is_err());

        let binary = directory.path().join("binary.stl");
        let mut bytes = vec![0u8; 84 + 50];
        bytes[80..84].copy_from_slice(&1u32.to_le_bytes());
        fs::write(&binary, &bytes).unwrap();
        assert!(check_mesh_bytes(&binary, "STL").is_ok());

        let truncated = directory.path().join("truncated.stl");
        fs::write(&truncated, &bytes[..100]).unwrap();
        assert!(check_mesh_bytes(&truncated, "STL").is_err());

        let step_file = directory.path().join("ok.step");
        fs::write(
            &step_file,
            "ISO-10303-21;\nHEADER;\nENDSEC;\nDATA;\nENDSEC;\nEND-ISO-10303-21;\n",
        )
        .unwrap();
        assert!(check_step_bytes(&step_file, "STEP").is_ok());

        let not_step = directory.path().join("bad.step");
        fs::write(
            &not_step,
            "this is not a STEP file at all, just text padding",
        )
        .unwrap();
        assert!(check_step_bytes(&not_step, "STEP").is_err());
    }

    #[test]
    fn model_signatures_are_checked_before_import() {
        assert!(looks_like_model(b"PK\x03\x04rest", "fcstd"));
        assert!(looks_like_model(b"glTF\x02\x00\x00\x00", "glb"));
        assert!(looks_like_model(b"v 0 0 0\nv 1 0 0\nf 1 2 3\n", "obj"));
        assert!(looks_like_model(
            b"solid x\nfacet normal 0 0 1\nendsolid x\n",
            "stl"
        ));
        assert!(!looks_like_model(b"not a model", "glb"));
        assert!(!looks_like_model(b"MZ\x90\x00", "fcstd"));
        assert!(!looks_like_model(b"\x00\x01\x02", "obj"));
    }

    #[test]
    fn import_model_copies_verified_glb_into_inputs() {
        let directory = tempdir().unwrap();
        let service = CadService::open(directory.path()).unwrap();
        let source = directory.path().join("external.glb");
        let mut bytes = b"glTF".to_vec();
        bytes.extend_from_slice(&[2, 0, 0, 0, 100, 0, 0, 0]);
        fs::write(&source, &bytes).unwrap();
        let imported = service.import_model(&source.to_string_lossy()).unwrap();
        assert!(imported.name.ends_with(".glb"));
        assert_eq!(imported.kind, "glb");
        assert_eq!(imported.bytes, bytes.len() as u64);
        let listed = service.list_inputs().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].relative_path, imported.relative_path);
        assert!(service.enqueue_conversion("../outside.glb", "stl").is_err());
        assert!(service
            .enqueue_conversion("media/cad/inputs/../x.glb", "stl")
            .is_err());
    }

    #[test]
    fn queue_cancel_and_restart_recovery() {
        let directory = tempdir().unwrap();
        let service = CadService::open(directory.path()).unwrap();
        let parameters = serde_json::to_string(&plate()).unwrap();
        let provenance = serde_json::json!({"local_only": true});
        let queued = service
            .insert_job(
                "parametric",
                Some("mounting_plate"),
                "plate",
                &parameters,
                &provenance,
            )
            .unwrap();
        assert_eq!(queued.status, "queued");
        let cancelled = service.cancel_job(queued.id).unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.error_code.as_deref(), Some("cancelled"));
        assert!(service.claim_next().unwrap().is_none());

        let running = service
            .insert_job(
                "parametric",
                Some("mounting_plate"),
                "plate",
                &parameters,
                &provenance,
            )
            .unwrap();
        let claimed = service.claim_next().unwrap().unwrap();
        assert_eq!(claimed.id, running.id);
        assert_eq!(service.get_job(running.id).unwrap().status, "running");
        drop(service);

        let reopened = CadService::open(directory.path()).unwrap();
        let interrupted = reopened.get_job(running.id).unwrap();
        assert_eq!(interrupted.status, "failed");
        assert_eq!(interrupted.error_code.as_deref(), Some("interrupted"));
        assert!(interrupted.error.unwrap().contains("перезапущен"));
        assert!(reopened.claim_next().unwrap().is_none());
    }

    #[test]
    fn unavailable_sandbox_does_not_abort_cad_service_startup() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("sandbox-tmp"), b"not a directory").unwrap();
        CadService::open(directory.path()).expect("CAD service still opens");
    }
}
