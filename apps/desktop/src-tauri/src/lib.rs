mod app_updates;

use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager, RunEvent, State};
use uaw_core::acestep_install;
use uaw_core::agent::{AgentService, AgentTaskView, CreateAgentTaskInput};
use uaw_core::backups::{
    BackupExportResult, BackupImportPreview, BackupNotice, BackupService, BackupSummary,
    BackupTransferProgress, RestoreStageResult,
};
use uaw_core::cad::{CadInput, CadJobView, CadOverview, CadParameters, CadService};
use uaw_core::cadquery_install;
use uaw_core::catalog::{
    active_components, catalog_status, check_catalog, CatalogCheckResult, CatalogStatus,
};
use uaw_core::comfy::{ComfyJobView, ComfyService};
use uaw_core::components::{
    component_states, manage_component, ComponentInstallResult, ComponentSpec, ComponentState,
};
use uaw_core::distribution::{verify_distribution_directory, DistributionVerification};
use uaw_core::documents::{
    ConvertDocumentInput, CreateDocumentInput, DocumentContent, DocumentHistoryEntry, DocumentInfo,
    DocumentService, RestoreDocumentInput, SaveDocumentInput,
};
use uaw_core::engine_supervisor::{
    EngineCheck, EngineLifecycle, EngineRuntimeStatus, EngineSupervisor,
};
use uaw_core::external_engines::{ExternalEngineService, ModelConvertInput};
use uaw_core::hardware::{detect_engines_with_root, detect_hardware, EngineStatus, HardwareReport};
use uaw_core::hardware_profile::{
    load_selected_profile, recommend_hardware_profile, save_selected_profile, HardwareProfile,
    HardwareSetupView,
};
use uaw_core::image_models::{
    catalog_view_for_storage, download_model as download_image_model,
    prepare_generation_with_provenance, remove_model as remove_image_model, ImageGenerationRequest,
    ImageModelCatalogView, ImageModelDownloadResult,
};
use uaw_core::installer::install_ollama;
use uaw_core::local_models::{
    forget_model as local_model_forget, import_ollama_model, list_models as list_local_models,
    location as local_model_location, ollama_catalog_entries,
    open_directory as open_local_models_folder, scan_models as scan_local_models,
    set_hidden as set_local_model_hidden, LocalModelKind, LocalModelKindView, LocalModelView,
    ModelLocationView,
};
use uaw_core::mcp::{McpCallInput, McpServerView, McpService, SaveMcpServerInput};
use uaw_core::media::{FfmpegService, FrameExtractInput, MediaCapability, MediaConvertInput};
use uaw_core::music::{
    MusicAudioInput, MusicCreateInput, MusicJobView, MusicOverview, MusicService,
};
use uaw_core::music_engine::{MusicEngine, MusicEngineStatus};
use uaw_core::offline_packs::{
    export_offline_pack, install_offline_pack,
    offline_pack_candidates as list_offline_pack_candidates, preview_offline_pack,
    OfflinePackCandidate, OfflinePackExportResult, OfflinePackInstallResult, OfflinePackPreview,
    OfflinePackProgress,
};
use uaw_core::ollama_models::{
    catalog_view, list_installed_models, pull_model, ModelPullRegistry, OllamaModelCatalogView,
    OllamaModelPullResult,
};
use uaw_core::ollama_setup::{ensure_ollama, is_listening, OllamaEnsure};
use uaw_core::p1::{
    ConversationView, CreateConversationInput, GenerateTextInput, GenerateTextResult,
    GenerationSettings, MessageView, P1Service, ProviderView, SaveProviderInput, SendMessageInput,
    SendMessageResult,
};
use uaw_core::pc_control::{
    PcActionInput, PcActionResult, PcControlService, PcOpenSessionInput, PcOverview, PcSessionView,
};
use uaw_core::runtime_install::{RuntimeInstallProgress, RuntimeSetupResult, RuntimeSetupStatus};
use uaw_core::setup_center::{
    build_setup_plan, health_checks as setup_health_checks, run_setup_plan, SetupHealthCheck,
    SetupPlan, SetupProgress,
};
use uaw_core::storage_inventory::{
    clean_candidates as clean_storage_candidates, scan_inventory, CleanupReport, StorageInventory,
};
use uaw_core::storage_location::StorageLocation;
use uaw_core::storage_migration::{
    execute_move as execute_storage_move, execute_rollback as execute_storage_rollback,
    MigrationJournal, MigrationPlan,
};
use uaw_core::storage_space::StorageSpaceView;
use uaw_core::system_monitor::{sample_system_load, ServerMonitorInput, SystemLoadSample};
use uaw_core::tools::{
    InvokeToolInput, ToolAuditView, ToolGateway, ToolOutcome, ToolPermissionMode, ToolView,
};
use uaw_core::video::{
    download_model as download_video_model, remove_model as remove_video_model, VideoCreateInput,
    VideoImageInput, VideoModelDownloadResult, VideoService,
};
use uaw_core::{P0Application, P0Status};
use zeroize::Zeroize;

#[derive(Default)]
struct BackupTransferRegistry {
    cancellations: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

#[derive(Default)]
struct OfflinePackRegistry {
    cancellations: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl OfflinePackRegistry {
    fn register(&self, operation_id: &str) -> Result<Arc<AtomicBool>, String> {
        if operation_id.is_empty()
            || operation_id.len() > 128
            || !operation_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err("offline package operation identifier is invalid".to_owned());
        }
        let mut cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "offline package registry is unavailable".to_owned())?;
        if cancellations.contains_key(operation_id) {
            return Err("offline package operation is already running".to_owned());
        }
        let token = Arc::new(AtomicBool::new(false));
        cancellations.insert(operation_id.to_owned(), Arc::clone(&token));
        Ok(token)
    }

    fn cancel(&self, operation_id: &str) -> bool {
        let Ok(cancellations) = self.cancellations.lock() else {
            return false;
        };
        let Some(token) = cancellations.get(operation_id) else {
            return false;
        };
        token.store(true, Ordering::SeqCst);
        true
    }

    fn release(&self, operation_id: &str, token: &Arc<AtomicBool>) -> bool {
        let Ok(mut cancellations) = self.cancellations.lock() else {
            return false;
        };
        let matches = cancellations
            .get(operation_id)
            .is_some_and(|current| Arc::ptr_eq(current, token));
        if matches {
            cancellations.remove(operation_id);
        }
        matches
    }
}

impl BackupTransferRegistry {
    fn register(&self, operation_id: &str) -> Result<Arc<AtomicBool>, String> {
        if operation_id.is_empty()
            || operation_id.len() > 128
            || !operation_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err("backup transfer identifier is invalid".to_owned());
        }
        let mut cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "backup transfer registry is unavailable".to_owned())?;
        if cancellations.contains_key(operation_id) {
            return Err("backup transfer is already running".to_owned());
        }
        let token = Arc::new(AtomicBool::new(false));
        cancellations.insert(operation_id.to_owned(), Arc::clone(&token));
        Ok(token)
    }

    fn cancel(&self, operation_id: &str) -> bool {
        let Ok(cancellations) = self.cancellations.lock() else {
            return false;
        };
        let Some(token) = cancellations.get(operation_id) else {
            return false;
        };
        token.store(true, Ordering::SeqCst);
        true
    }

    fn release(&self, operation_id: &str, token: &Arc<AtomicBool>) -> bool {
        let Ok(mut cancellations) = self.cancellations.lock() else {
            return false;
        };
        let matches = cancellations
            .get(operation_id)
            .is_some_and(|current| Arc::ptr_eq(current, token));
        if matches {
            cancellations.remove(operation_id);
        }
        matches
    }
}

struct DesktopState {
    core: Mutex<P0Application>,
    p1: Arc<P1Service>,
    tools: Arc<ToolGateway>,
    documents: Arc<DocumentService>,
    agent: Arc<AgentService>,
    mcp: Arc<McpService>,
    media: Arc<FfmpegService>,
    comfy: Arc<ComfyService>,
    engines: Arc<EngineSupervisor>,
    external: Arc<ExternalEngineService>,
    model_pulls: Arc<ModelPullRegistry>,
    backups: Arc<BackupService>,
    backup_transfers: Arc<BackupTransferRegistry>,
    offline_packs: Arc<OfflinePackRegistry>,
    image_downloads: Arc<OfflinePackRegistry>,
    setup_runs: Arc<OfflinePackRegistry>,
    catalog_check_lock: Arc<Mutex<()>>,
    app_update_busy: Arc<AtomicBool>,
    pc_control: Arc<PcControlService>,
    music: Arc<MusicService>,
    music_engine: Arc<MusicEngine>,
    video: Arc<VideoService>,
    video_downloads: Arc<OfflinePackRegistry>,
    runtime_installs: Arc<OfflinePackRegistry>,
    cad: Arc<CadService>,
}

fn desktop_storage_root(state: &DesktopState) -> Result<std::path::PathBuf, String> {
    state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())
        .map(|application| application.storage_root().to_path_buf())
}

#[tauri::command]
async fn offline_pack_export(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    component_ids: Vec<String>,
    destination: String,
    operation_id: String,
) -> Result<OfflinePackExportResult, String> {
    let storage_root = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        core.storage_root().to_path_buf()
    };
    let registry = Arc::clone(&state.offline_packs);
    let cancel = registry.register(&operation_id)?;
    let worker_cancel = Arc::clone(&cancel);
    let worker_operation = operation_id.clone();
    let progress_app = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        export_offline_pack(
            &storage_root,
            &component_ids,
            Path::new(&destination),
            &worker_operation,
            &worker_cancel,
            |progress: OfflinePackProgress| {
                let _ = progress_app.emit("uaw://offline-pack-progress", &progress);
            },
        )
    })
    .await;
    registry.release(&operation_id, &cancel);
    joined.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn offline_pack_candidates(
    state: State<'_, DesktopState>,
) -> Result<Vec<OfflinePackCandidate>, String> {
    let storage_root = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        core.storage_root().to_path_buf()
    };
    tauri::async_runtime::spawn_blocking(move || list_offline_pack_candidates(&storage_root))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn offline_pack_preview(
    state: State<'_, DesktopState>,
    source: String,
) -> Result<OfflinePackPreview, String> {
    let storage_root = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        core.storage_root().to_path_buf()
    };
    tauri::async_runtime::spawn_blocking(move || {
        preview_offline_pack(&storage_root, Path::new(&source))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn offline_pack_install(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    source: String,
    operation_id: String,
) -> Result<OfflinePackInstallResult, String> {
    let storage_root = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        core.storage_root().to_path_buf()
    };
    let registry = Arc::clone(&state.offline_packs);
    let cancel = registry.register(&operation_id)?;
    let worker_cancel = Arc::clone(&cancel);
    let worker_operation = operation_id.clone();
    let progress_app = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        install_offline_pack(
            &storage_root,
            Path::new(&source),
            &worker_operation,
            &worker_cancel,
            |progress: OfflinePackProgress| {
                let _ = progress_app.emit("uaw://offline-pack-progress", &progress);
            },
        )
    })
    .await;
    registry.release(&operation_id, &cancel);
    let result = joined.map_err(|error| error.to_string())??;
    if result
        .components
        .iter()
        .any(|component| component.id == "comfyui")
    {
        let supervisor = Arc::clone(&state.engines);
        let _ = tauri::async_runtime::spawn_blocking(move || supervisor.start_comfyui()).await;
    }
    Ok(result)
}

#[tauri::command]
fn offline_pack_cancel(state: State<'_, DesktopState>, operation_id: String) -> bool {
    state.offline_packs.cancel(&operation_id)
}

#[tauri::command]
async fn p10_verify_distribution(directory: String) -> Result<DistributionVerification, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = Path::new(&directory);
        verify_distribution_directory(root, &root.join("manifest.signed.json"))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn backup_list(state: State<'_, DesktopState>) -> Result<Vec<BackupSummary>, String> {
    let service = Arc::clone(&state.backups);
    tauri::async_runtime::spawn_blocking(move || service.list())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn backup_create(state: State<'_, DesktopState>) -> Result<BackupSummary, String> {
    let service = Arc::clone(&state.backups);
    tauri::async_runtime::spawn_blocking(move || service.create())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn backup_export(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    backup_id: String,
    destination: String,
    password: Option<String>,
    operation_id: String,
) -> Result<BackupExportResult, String> {
    let service = Arc::clone(&state.backups);
    let registry = Arc::clone(&state.backup_transfers);
    let cancel = registry.register(&operation_id)?;
    let worker_cancel = Arc::clone(&cancel);
    let worker_operation = operation_id.clone();
    let progress_app = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let mut password = password;
        let result = service.export_backup(
            &backup_id,
            Path::new(&destination),
            password.as_deref(),
            &worker_operation,
            &worker_cancel,
            |progress: BackupTransferProgress| {
                let _ = progress_app.emit("uaw://backup-transfer-progress", &progress);
            },
        );
        if let Some(value) = password.as_mut() {
            value.zeroize();
        }
        result
    })
    .await;
    registry.release(&operation_id, &cancel);
    joined.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn backup_preview_import(
    state: State<'_, DesktopState>,
    source: String,
) -> Result<BackupImportPreview, String> {
    let service = Arc::clone(&state.backups);
    tauri::async_runtime::spawn_blocking(move || service.preview_import(Path::new(&source)))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn backup_import(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    source: String,
    password: Option<String>,
    operation_id: String,
) -> Result<BackupSummary, String> {
    let service = Arc::clone(&state.backups);
    let registry = Arc::clone(&state.backup_transfers);
    let cancel = registry.register(&operation_id)?;
    let worker_cancel = Arc::clone(&cancel);
    let worker_operation = operation_id.clone();
    let progress_app = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let mut password = password;
        let result = service.import_backup(
            Path::new(&source),
            password.as_deref(),
            &worker_operation,
            &worker_cancel,
            |progress: BackupTransferProgress| {
                let _ = progress_app.emit("uaw://backup-transfer-progress", &progress);
            },
        );
        if let Some(value) = password.as_mut() {
            value.zeroize();
        }
        result
    })
    .await;
    registry.release(&operation_id, &cancel);
    joined.map_err(|error| error.to_string())?
}

#[tauri::command]
fn backup_transfer_cancel(state: State<'_, DesktopState>, operation_id: String) -> bool {
    state.backup_transfers.cancel(&operation_id)
}

#[tauri::command]
async fn backup_stage_restore(
    state: State<'_, DesktopState>,
    backup_id: String,
) -> Result<RestoreStageResult, String> {
    let service = Arc::clone(&state.backups);
    tauri::async_runtime::spawn_blocking(move || service.stage_restore(&backup_id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn backup_take_notice(
    state: State<'_, DesktopState>,
) -> Result<Option<BackupNotice>, String> {
    let service = Arc::clone(&state.backups);
    tauri::async_runtime::spawn_blocking(move || service.take_notice())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn backup_restart(app: tauri::AppHandle) -> Result<(), String> {
    app.restart();
}

#[tauri::command]
fn storage_location_view(
    state: State<'_, DesktopState>,
) -> Result<uaw_core::storage_location::StorageLocationView, String> {
    let active_root = desktop_storage_root(&state)?;
    uaw_core::storage_location::storage_location_view(&active_root)
}

#[tauri::command]
fn storage_space_view(state: State<'_, DesktopState>) -> Result<StorageSpaceView, String> {
    let location = active_storage_location(&state)?;
    Ok(uaw_core::storage_space::storage_space_view(
        &location.root,
        &location.program_dir,
    ))
}

#[tauri::command]
fn storage_location_set(
    state: State<'_, DesktopState>,
    path: Option<String>,
) -> Result<uaw_core::storage_location::StorageLocationView, String> {
    let requested = path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    let location = active_storage_location(&state)?;
    if let Some(journal) = uaw_core::storage_migration::status(&location) {
        if matches!(
            journal.phase.as_str(),
            uaw_core::storage_migration::PHASE_MIGRATING
                | uaw_core::storage_migration::PHASE_AWAITING_RESTART
                | uaw_core::storage_migration::PHASE_ROLLBACK_AWAITING_RESTART
        ) {
            return Err(
                "Перенос данных ещё не завершён. Перезапустите UAW, чтобы применить выбор."
                    .to_owned(),
            );
        }
    }
    uaw_core::storage_location::save_storage_root_override(requested.as_deref())?;
    let active_root = desktop_storage_root(&state)?;
    uaw_core::storage_location::storage_location_view(&active_root)
}

#[tauri::command]
fn storage_location_restart(app: tauri::AppHandle) -> Result<(), String> {
    app.restart();
}

/// Активный корень данных вместе с путями bootstrap-настроек.
fn active_storage_location(state: &State<'_, DesktopState>) -> Result<StorageLocation, String> {
    let active_root = desktop_storage_root(state)?;
    let mut location = uaw_core::storage_location::resolve_storage_location()?;
    location.root = active_root;
    Ok(location)
}

#[tauri::command]
fn storage_migration_plan(
    state: State<'_, DesktopState>,
    path: Option<String>,
) -> Result<MigrationPlan, String> {
    let location = active_storage_location(&state)?;
    let target = match path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => std::path::PathBuf::from(value),
        None => uaw_core::storage_migration::default_destination(&location.program_dir),
    };
    let ollama = uaw_core::storage_migration::ollama_models_source();
    Ok(uaw_core::storage_migration::plan_migration(
        &location,
        &target,
        ollama.as_deref(),
        is_listening(),
    ))
}

#[tauri::command]
async fn storage_migration_start(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    path: String,
) -> Result<MigrationJournal, String> {
    if std::env::var_os(uaw_core::storage_location::DATA_ROOT_ENV).is_some() {
        return Err(
            "Корень данных задан переменной окружения UAW_DATA_ROOT. Снимите её, чтобы переносить данные из настроек."
                .to_owned(),
        );
    }
    let location = active_storage_location(&state)?;
    let target = std::path::PathBuf::from(path.trim());
    if target.as_os_str().is_empty() {
        return Err("Укажите папку для данных UAW.".to_owned());
    }
    // Останавливаем управляемые движки, чтобы их файлы не менялись при копировании.
    let _ = state.engines.stop_comfyui();
    let _ = state.music_engine.stop();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        execute_storage_move(&location, &target, &mut |progress| {
            let _ = handle.emit("uaw://storage-migration-progress", progress);
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn storage_migration_status(
    state: State<'_, DesktopState>,
) -> Result<Option<MigrationJournal>, String> {
    let location = active_storage_location(&state)?;
    Ok(uaw_core::storage_migration::status(&location))
}

#[tauri::command]
async fn storage_migration_rollback(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<MigrationJournal, String> {
    if std::env::var_os(uaw_core::storage_location::DATA_ROOT_ENV).is_some() {
        return Err(
            "Корень данных задан переменной окружения UAW_DATA_ROOT. Откат переноса из настроек недоступен."
                .to_owned(),
        );
    }
    let location = active_storage_location(&state)?;
    let _ = state.engines.stop_comfyui();
    let _ = state.music_engine.stop();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        execute_storage_rollback(&location, &mut |progress| {
            let _ = handle.emit("uaw://storage-migration-progress", progress);
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn storage_migration_cleanup(
    state: State<'_, DesktopState>,
) -> Result<Option<MigrationJournal>, String> {
    let location = active_storage_location(&state)?;
    Ok(uaw_core::storage_migration::retry_cleanup(&location))
}

#[tauri::command]
fn storage_migration_ollama(state: State<'_, DesktopState>) -> Result<MigrationJournal, String> {
    let location = active_storage_location(&state)?;
    uaw_core::storage_migration::retry_ollama(&location)
}

#[tauri::command]
fn storage_migration_dismiss(state: State<'_, DesktopState>) -> Result<(), String> {
    let location = active_storage_location(&state)?;
    uaw_core::storage_migration::dismiss(&location)
}

#[tauri::command]
async fn storage_inventory_scan(
    state: State<'_, DesktopState>,
) -> Result<StorageInventory, String> {
    let root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || scan_inventory(&root))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn storage_inventory_clean(
    state: State<'_, DesktopState>,
    ids: Vec<String>,
) -> Result<CleanupReport, String> {
    let root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || clean_storage_candidates(&root, &ids))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn p0_status(state: State<'_, DesktopState>) -> Result<P0Status, String> {
    let mut application = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?;
    Ok(application.status())
}

#[tauri::command]
fn p0_health(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    let mut application = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?;
    application.health()
}

#[tauri::command]
fn p1_list_providers(state: State<'_, DesktopState>) -> Result<Vec<ProviderView>, String> {
    state.p1.list_providers()
}

#[tauri::command]
fn p1_save_provider(
    state: State<'_, DesktopState>,
    input: SaveProviderInput,
) -> Result<ProviderView, String> {
    state.p1.save_provider(input)
}

#[tauri::command]
fn p1_delete_provider(state: State<'_, DesktopState>, id: i64) -> Result<(), String> {
    state.p1.delete_provider(id)
}

#[tauri::command]
fn p1_test_provider(state: State<'_, DesktopState>, id: i64) -> Result<String, String> {
    state.p1.test_provider(id)
}

#[tauri::command]
async fn p1_ollama_ensure() -> Result<OllamaEnsure, String> {
    tauri::async_runtime::spawn_blocking(ensure_ollama)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn p1_ollama_install(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<OllamaEnsure, String> {
    let storage_root = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        core.storage_root().to_path_buf()
    };
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        install_ollama(&storage_root, |progress| {
            let _ = handle.emit("uaw://install-progress", &progress);
        })
    })
    .await
    .map_err(|error| error.to_string())??;
    tauri::async_runtime::spawn_blocking(ensure_ollama)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn p1_ollama_model_catalog(
    state: State<'_, DesktopState>,
) -> Result<OllamaModelCatalogView, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let ollama_running = is_listening();
        let installed_models = if ollama_running {
            list_installed_models().unwrap_or_default()
        } else {
            Vec::new()
        };
        let hardware = detect_hardware();
        let mut view = catalog_view(Some(&hardware), ollama_running, &installed_models);
        for mut entry in ollama_catalog_entries(&storage_root) {
            entry.installed =
                ollama_running && installed_models.iter().any(|name| name == &entry.id);
            if !view.entries.iter().any(|existing| existing.id == entry.id) {
                view.entries.push(entry);
            }
        }
        view
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
async fn p1_ollama_model_pull(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    model: String,
) -> Result<OllamaModelPullResult, String> {
    let registry = Arc::clone(&state.model_pulls);
    let token = registry.register(&model)?;
    let worker_token = Arc::clone(&token);
    let handle = app.clone();
    let worker_model = model.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        pull_model(&worker_model, worker_token, |progress| {
            let _ = handle.emit("uaw://model-pull-progress", progress);
            Ok(())
        })
    })
    .await;
    registry.release(&model, &token);
    joined.map_err(|error| error.to_string())?
}

#[tauri::command]
fn p1_ollama_model_pull_cancel(
    state: State<'_, DesktopState>,
    model: String,
) -> Result<bool, String> {
    Ok(state.model_pulls.cancel(&model))
}

#[tauri::command]
fn p1_available_models(state: State<'_, DesktopState>, id: i64) -> Result<Vec<String>, String> {
    state.p1.available_models(id)
}

#[tauri::command]
fn p1_list_conversations(state: State<'_, DesktopState>) -> Result<Vec<ConversationView>, String> {
    state.p1.list_conversations()
}

#[tauri::command]
fn p1_create_conversation(
    state: State<'_, DesktopState>,
    input: CreateConversationInput,
) -> Result<ConversationView, String> {
    state.p1.create_conversation(input)
}

#[tauri::command]
fn p1_update_conversation(
    state: State<'_, DesktopState>,
    id: i64,
    input: CreateConversationInput,
) -> Result<ConversationView, String> {
    state.p1.update_conversation(input, id)
}

#[tauri::command]
fn p1_delete_conversation(state: State<'_, DesktopState>, id: i64) -> Result<(), String> {
    state.p1.delete_conversation(id)
}

#[tauri::command]
fn p1_messages(
    state: State<'_, DesktopState>,
    conversation_id: i64,
) -> Result<Vec<MessageView>, String> {
    state.p1.messages(conversation_id)
}

#[tauri::command]
fn p1_generation_settings(state: State<'_, DesktopState>) -> Result<GenerationSettings, String> {
    state.p1.generation_settings()
}

#[tauri::command]
fn p1_save_generation_settings(
    state: State<'_, DesktopState>,
    settings: GenerationSettings,
) -> Result<GenerationSettings, String> {
    state.p1.save_generation_settings(settings)
}

#[tauri::command]
fn p1_cancel(state: State<'_, DesktopState>, conversation_id: i64) -> bool {
    state.p1.cancel(conversation_id)
}

#[tauri::command]
async fn p1_generate_text(
    state: State<'_, DesktopState>,
    input: GenerateTextInput,
) -> Result<GenerateTextResult, String> {
    let service = Arc::clone(&state.p1);
    tauri::async_runtime::spawn_blocking(move || service.generate_text(input))
        .await
        .map_err(|error| format!("text generation worker failed: {error}"))?
}

#[tauri::command]
fn p2_list_tools(state: State<'_, DesktopState>) -> Vec<ToolView> {
    state.tools.list_tools()
}

#[tauri::command]
fn p2_permission_mode(state: State<'_, DesktopState>) -> Result<ToolPermissionMode, String> {
    state.tools.permission_mode()
}

#[tauri::command]
fn p2_set_permission_mode(
    state: State<'_, DesktopState>,
    mode: ToolPermissionMode,
) -> Result<ToolPermissionMode, String> {
    state.tools.set_permission_mode(mode)
}

#[tauri::command]
fn p2_invoke_tool(
    state: State<'_, DesktopState>,
    input: InvokeToolInput,
) -> Result<ToolOutcome, String> {
    state.tools.invoke(input)
}

#[tauri::command]
fn p2_confirm_tool(
    state: State<'_, DesktopState>,
    approval_id: String,
    approve: bool,
) -> Result<ToolOutcome, String> {
    if !approve {
        return state.tools.confirm(&approval_id, false);
    }
    let description = state.tools.pending_description(&approval_id)?;
    if !native_confirm_operation(&description) {
        return state.tools.confirm(&approval_id, false);
    }
    state.tools.confirm(&approval_id, true)
}

#[cfg(windows)]
fn native_confirm_operation(description: &str) -> bool {
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SYSTEMMODAL, MB_YESNO,
    };
    let message: Vec<u16> = format!("{description}\n\nПодтвердите действие в UAW Core.")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let caption: Vec<u16> = "UAW — подтверждение опасной операции"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            caption.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SYSTEMMODAL,
        )
    };
    result == IDYES
}

#[cfg(not(windows))]
fn native_confirm_operation(_description: &str) -> bool {
    false
}

#[tauri::command]
fn p2_tool_history(state: State<'_, DesktopState>) -> Result<Vec<ToolAuditView>, String> {
    state.tools.history()
}

#[tauri::command]
fn p3_list_documents(state: State<'_, DesktopState>) -> Result<Vec<DocumentInfo>, String> {
    state.documents.list()
}

#[tauri::command]
fn p3_read_document(
    state: State<'_, DesktopState>,
    path: String,
) -> Result<DocumentContent, String> {
    state.documents.read(&path)
}

#[tauri::command]
fn p3_create_document(
    state: State<'_, DesktopState>,
    input: CreateDocumentInput,
) -> Result<DocumentContent, String> {
    state.documents.create(input)
}

#[tauri::command]
fn p3_convert_document(
    state: State<'_, DesktopState>,
    input: ConvertDocumentInput,
) -> Result<DocumentContent, String> {
    state.documents.convert(input)
}

#[tauri::command]
fn p3_save_document(
    state: State<'_, DesktopState>,
    input: SaveDocumentInput,
) -> Result<DocumentContent, String> {
    state.documents.save(input)
}

#[tauri::command]
fn p3_document_history(
    state: State<'_, DesktopState>,
    path: String,
) -> Result<Vec<DocumentHistoryEntry>, String> {
    state.documents.history(&path)
}

#[tauri::command]
fn p3_restore_document(
    state: State<'_, DesktopState>,
    input: RestoreDocumentInput,
) -> Result<DocumentContent, String> {
    state.documents.restore(input)
}

#[tauri::command]
fn p3_delete_document(state: State<'_, DesktopState>, path: String) -> Result<(), String> {
    state.documents.delete(&path)
}

#[tauri::command]
fn p2_list_mcp(state: State<'_, DesktopState>) -> Result<Vec<McpServerView>, String> {
    state.mcp.list()
}

#[tauri::command]
fn p2_save_mcp(
    state: State<'_, DesktopState>,
    input: SaveMcpServerInput,
) -> Result<McpServerView, String> {
    state.mcp.save(input)
}

#[tauri::command]
fn p2_delete_mcp(state: State<'_, DesktopState>, id: i64) -> Result<(), String> {
    state.mcp.delete(id)
}

#[tauri::command]
async fn p2_discover_mcp(
    state: State<'_, DesktopState>,
    id: i64,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.mcp);
    tauri::async_runtime::spawn_blocking(move || service.discover_tools(id))
        .await
        .map_err(|error| format!("MCP discovery worker failed: {error}"))?
}

#[tauri::command]
async fn p2_call_mcp(
    state: State<'_, DesktopState>,
    input: McpCallInput,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.mcp);
    tauri::async_runtime::spawn_blocking(move || service.call_tool(input))
        .await
        .map_err(|error| format!("MCP call worker failed: {error}"))?
}

#[tauri::command]
fn p2_cancel_mcp(state: State<'_, DesktopState>, server_id: i64) -> Result<usize, String> {
    state.mcp.cancel(server_id)
}

#[tauri::command]
fn p2_list_tasks(state: State<'_, DesktopState>) -> Result<Vec<AgentTaskView>, String> {
    state.agent.list()
}

#[tauri::command]
async fn p2_create_task(
    state: State<'_, DesktopState>,
    input: CreateAgentTaskInput,
) -> Result<AgentTaskView, String> {
    let service = Arc::clone(&state.agent);
    let planning_input = input.clone();
    let task = tauri::async_runtime::spawn_blocking(move || service.begin(input))
        .await
        .map_err(|error| format!("agent worker failed: {error}"))??;
    let worker = Arc::clone(&state.agent);
    let task_id = task.id;
    tauri::async_runtime::spawn_blocking(move || {
        let _ = worker.plan_and_execute(task_id, planning_input);
    });
    Ok(task)
}

#[tauri::command]
fn p2_confirm_task(
    state: State<'_, DesktopState>,
    id: i64,
    approve: bool,
) -> Result<AgentTaskView, String> {
    if approve
        && !native_confirm_operation(&format!("Подтвердить изменяющий шаг задачи агента #{id}?"))
    {
        return state.agent.confirm(id, false);
    }
    state.agent.confirm(id, approve)
}

#[tauri::command]
fn p2_cancel_task(state: State<'_, DesktopState>, id: i64) -> Result<(), String> {
    state.agent.cancel(id)
}

#[tauri::command]
fn p2_resume_task(state: State<'_, DesktopState>, id: i64) -> Result<AgentTaskView, String> {
    state.agent.resume(id)
}

#[tauri::command]
fn p2_retry_task_planning(
    state: State<'_, DesktopState>,
    id: i64,
) -> Result<AgentTaskView, String> {
    state.agent.retry_planning(id)
}

#[tauri::command]
async fn p4_hardware() -> Result<HardwareReport, String> {
    tauri::async_runtime::spawn_blocking(detect_hardware)
        .await
        .map_err(|error| format!("hardware worker failed: {error}"))
}

#[tauri::command]
async fn p4_hardware_setup(state: State<'_, DesktopState>) -> Result<HardwareSetupView, String> {
    let hardware = tauri::async_runtime::spawn_blocking(detect_hardware)
        .await
        .map_err(|error| format!("hardware worker failed: {error}"))?;
    let selected_profile = {
        let application = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        load_selected_profile(application.database())?
    };
    Ok(HardwareSetupView {
        advice: recommend_hardware_profile(&hardware),
        hardware,
        selected_profile,
    })
}

#[tauri::command]
fn p4_save_hardware_profile(
    state: State<'_, DesktopState>,
    profile: Option<HardwareProfile>,
) -> Result<(), String> {
    let application = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?;
    save_selected_profile(application.database(), profile)
}

fn resolve_setup_profile(
    state: &DesktopState,
    hardware: &HardwareReport,
    requested: Option<HardwareProfile>,
) -> Result<HardwareProfile, String> {
    if let Some(profile) = requested {
        return Ok(profile);
    }
    let selected = {
        let application = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        load_selected_profile(application.database())?
    };
    selected
        .or_else(|| recommend_hardware_profile(hardware).recommended_profile)
        .ok_or_else(|| {
            "Не удалось определить профиль оборудования. Выберите его вручную.".to_owned()
        })
}

#[tauri::command]
async fn p4_setup_plan(state: State<'_, DesktopState>) -> Result<SetupPlan, String> {
    let storage_root = desktop_storage_root(&state)?;
    let hardware = tauri::async_runtime::spawn_blocking(detect_hardware)
        .await
        .map_err(|error| format!("hardware worker failed: {error}"))?;
    let profile = resolve_setup_profile(&state, &hardware, None)?;
    tauri::async_runtime::spawn_blocking(move || {
        build_setup_plan(&storage_root, &hardware, profile)
    })
    .await
    .map_err(|error| format!("setup worker failed: {error}"))
}

#[tauri::command]
async fn p4_setup_run_base(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    profile: Option<HardwareProfile>,
    operation_id: String,
) -> Result<SetupPlan, String> {
    let storage_root = desktop_storage_root(&state)?;
    let hardware = tauri::async_runtime::spawn_blocking(detect_hardware)
        .await
        .map_err(|error| format!("hardware worker failed: {error}"))?;
    let profile = resolve_setup_profile(&state, &hardware, profile)?;
    let registry = Arc::clone(&state.setup_runs);
    let cancel = registry.register(&operation_id)?;
    let worker_operation = operation_id.clone();
    let worker_root = storage_root.clone();
    let progress_app = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        run_setup_plan(
            &worker_root,
            &hardware,
            profile,
            &worker_operation,
            |progress: SetupProgress| {
                let _ = progress_app.emit("uaw://setup-progress", &progress);
            },
        )
    })
    .await;
    registry.release(&operation_id, &cancel);
    let plan = joined.map_err(|error| error.to_string())??;
    if plan
        .items
        .iter()
        .any(|item| item.id == "comfyui" && item.installed)
    {
        let supervisor = Arc::clone(&state.engines);
        tauri::async_runtime::spawn_blocking(move || {
            supervisor.start_comfyui()?;
            let started = std::time::Instant::now();
            loop {
                let status = supervisor.refresh_comfy_status();
                match status.lifecycle {
                    EngineLifecycle::Running => return Ok::<(), String>(()),
                    EngineLifecycle::Error => return Err(status.detail),
                    _ if started.elapsed() >= std::time::Duration::from_secs(90) => {
                        return Err("ComfyUI не ответил за 90 секунд после установки.".to_owned())
                    }
                    _ => std::thread::sleep(std::time::Duration::from_millis(700)),
                }
            }
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("Проверка ComfyUI не прошла: {error}"))?;
    }
    Ok(plan)
}

#[tauri::command]
async fn p4_setup_health(state: State<'_, DesktopState>) -> Result<Vec<SetupHealthCheck>, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || setup_health_checks(&storage_root))
        .await
        .map_err(|error| format!("setup health worker failed: {error}"))
}

#[tauri::command]
fn p4_engines(state: State<'_, DesktopState>) -> Result<Vec<EngineStatus>, String> {
    let storage_root = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?
        .storage_root()
        .to_path_buf();
    Ok(detect_engines_with_root(
        Some(&storage_root),
        std::env::var("COMFYUI_URL").ok().as_deref(),
    ))
}

#[tauri::command]
async fn p4_engine_checks(state: State<'_, DesktopState>) -> Result<Vec<EngineCheck>, String> {
    let supervisor = Arc::clone(&state.engines);
    tauri::async_runtime::spawn_blocking(move || supervisor.check_installed_engines())
        .await
        .map_err(|error| format!("engine check worker failed: {error}"))
}

#[tauri::command]
fn p4_comfy_engine_status(state: State<'_, DesktopState>) -> EngineRuntimeStatus {
    state.engines.refresh_comfy_status()
}

#[tauri::command]
async fn p4_comfy_engine_start(
    state: State<'_, DesktopState>,
) -> Result<EngineRuntimeStatus, String> {
    let supervisor = Arc::clone(&state.engines);
    tauri::async_runtime::spawn_blocking(move || supervisor.start_comfyui())
        .await
        .map_err(|error| format!("ComfyUI start worker failed: {error}"))?
}

#[tauri::command]
async fn p4_comfy_engine_stop(
    state: State<'_, DesktopState>,
) -> Result<EngineRuntimeStatus, String> {
    let supervisor = Arc::clone(&state.engines);
    tauri::async_runtime::spawn_blocking(move || supervisor.stop_comfyui())
        .await
        .map_err(|error| format!("ComfyUI stop worker failed: {error}"))?
}

#[tauri::command]
async fn p4_comfy_engine_check(
    state: State<'_, DesktopState>,
) -> Result<EngineRuntimeStatus, String> {
    let supervisor = Arc::clone(&state.engines);
    tauri::async_runtime::spawn_blocking(move || supervisor.check_comfyui())
        .await
        .map_err(|error| format!("ComfyUI health worker failed: {error}"))?
}

#[tauri::command]
fn p5_components_catalog(state: State<'_, DesktopState>) -> Result<Vec<ComponentSpec>, String> {
    let storage_root = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?
        .storage_root()
        .to_path_buf();
    let result = active_components(&storage_root);
    Ok(result)
}

#[tauri::command]
fn p5_component_states(state: State<'_, DesktopState>) -> Result<Vec<ComponentState>, String> {
    let storage_root = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?
        .storage_root()
        .to_path_buf();
    let result = component_states(&storage_root);
    Ok(result)
}

#[tauri::command]
fn p5_catalog_status(state: State<'_, DesktopState>) -> Result<CatalogStatus, String> {
    let (storage_root, source_url) = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        (core.storage_root().to_path_buf(), core.catalog_source_url())
    };
    let result = catalog_status(&storage_root, source_url.as_deref());
    Ok(result)
}

#[tauri::command]
async fn p5_catalog_check(state: State<'_, DesktopState>) -> Result<CatalogCheckResult, String> {
    let (storage_root, source_url) = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        (core.storage_root().to_path_buf(), core.catalog_source_url())
    };
    let lock = Arc::clone(&state.catalog_check_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock
            .lock()
            .map_err(|_| "catalog-check-unavailable".to_owned())?;
        check_catalog(&storage_root, source_url.as_deref())
    })
    .await
    .map_err(|error| format!("catalog-check-worker-failed: {error}"))?
}

#[tauri::command]
fn p10_app_update_status(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<app_updates::AppUpdateStatus, String> {
    let storage_root = desktop_storage_root(&state)?;
    Ok(app_updates::status(&app, &storage_root))
}

#[tauri::command]
async fn p10_app_update_check(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<app_updates::AppUpdateStatus, String> {
    if state.app_update_busy.load(Ordering::SeqCst) {
        return Err("app-update-busy".to_owned());
    }
    let storage_root = desktop_storage_root(&state)?;
    Ok(app_updates::check(&app, &storage_root).await)
}

#[tauri::command]
async fn p10_app_update_install(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<(), String> {
    if state
        .app_update_busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("app-update-busy".to_owned());
    }
    let storage_root = match desktop_storage_root(&state) {
        Ok(root) => root,
        Err(error) => {
            state.app_update_busy.store(false, Ordering::SeqCst);
            return Err(error);
        }
    };
    let result = app_updates::install(&app, &storage_root).await;
    state.app_update_busy.store(false, Ordering::SeqCst);
    result
}

#[tauri::command]
fn p5_system_load(state: State<'_, DesktopState>) -> Result<SystemLoadSample, String> {
    let storage_root = state
        .core
        .lock()
        .map_err(|_| "Core state is unavailable".to_owned())?
        .storage_root()
        .to_path_buf();
    let comfy = state.engines.refresh_comfy_status();
    Ok(sample_system_load(
        &storage_root,
        state.p1.active_local_generations(),
        ServerMonitorInput {
            comfy_endpoint: comfy.endpoint,
            comfy_status: comfy.lifecycle.as_str().to_owned(),
            comfy_pid: comfy.pid,
            last_generation: state
                .p1
                .last_generation_rate()
                .filter(|sample| sample.mode == uaw_core::p1::ChatMode::Local),
        },
    ))
}

#[tauri::command]
async fn p5_component_install(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    component: String,
    variant: Option<String>,
    action: Option<String>,
) -> Result<ComponentInstallResult, String> {
    let storage_root = {
        let core = state
            .core
            .lock()
            .map_err(|_| "Core state is unavailable".to_owned())?;
        core.storage_root().to_path_buf()
    };
    let handle = app.clone();
    let action = action.unwrap_or_else(|| "install".to_owned());
    let result = tauri::async_runtime::spawn_blocking(move || {
        manage_component(
            &storage_root,
            &component,
            variant.as_deref(),
            &action,
            |progress| {
                let _ = handle.emit("uaw://install-progress", &progress);
            },
        )
    })
    .await
    .map_err(|error| error.to_string())??;
    if result.id == "comfyui" {
        let supervisor = Arc::clone(&state.engines);
        let _ = tauri::async_runtime::spawn_blocking(move || supervisor.start_comfyui()).await;
    }
    Ok(result)
}

#[tauri::command]
async fn p5_image_model_catalog(
    state: State<'_, DesktopState>,
) -> Result<ImageModelCatalogView, String> {
    let storage_root = desktop_storage_root(&state)?;
    let hardware = tauri::async_runtime::spawn_blocking(detect_hardware)
        .await
        .map_err(|error| format!("hardware worker failed: {error}"))?;
    tauri::async_runtime::spawn_blocking(move || {
        catalog_view_for_storage(&storage_root, Some(&hardware))
    })
    .await
    .map_err(|error| format!("image model catalog worker failed: {error}"))
}

#[tauri::command]
async fn p5_image_model_download(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    model_id: String,
    operation_id: String,
) -> Result<ImageModelDownloadResult, String> {
    let storage_root = desktop_storage_root(&state)?;
    let registry = Arc::clone(&state.image_downloads);
    let cancel = registry.register(&operation_id)?;
    let worker_cancel = Arc::clone(&cancel);
    let progress_app = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        download_image_model(&storage_root, &model_id, &worker_cancel, |progress| {
            let _ = progress_app.emit("uaw://image-model-progress", &progress);
        })
    })
    .await;
    registry.release(&operation_id, &cancel);
    joined.map_err(|error| error.to_string())?
}

#[tauri::command]
fn p5_image_model_download_cancel(state: State<'_, DesktopState>, operation_id: String) -> bool {
    state.image_downloads.cancel(&operation_id)
}

#[tauri::command]
async fn p5_image_model_remove(
    state: State<'_, DesktopState>,
    model_id: String,
) -> Result<(), String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || remove_image_model(&storage_root, &model_id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_image_generate(
    state: State<'_, DesktopState>,
    request: ImageGenerationRequest,
) -> Result<ComfyJobView, String> {
    let storage_root = desktop_storage_root(&state)?;
    let hardware = tauri::async_runtime::spawn_blocking(detect_hardware)
        .await
        .map_err(|error| format!("hardware worker failed: {error}"))?;
    let prepared = tauri::async_runtime::spawn_blocking(move || {
        prepare_generation_with_provenance(&storage_root, Some(&hardware), &request)
    })
    .await
    .map_err(|error| error.to_string())??;
    let runtime = state.engines.refresh_comfy_status();
    if runtime.installed && runtime.pid.is_none() {
        let supervisor = Arc::clone(&state.engines);
        let _ = tauri::async_runtime::spawn_blocking(move || supervisor.start_comfyui()).await;
    }
    state.comfy.enqueue_image_job(
        Some(&prepared.label),
        prepared.workflow,
        prepared.parameters,
        prepared.provenance,
    )
}

#[tauri::command]
fn p4_media_capability(state: State<'_, DesktopState>) -> MediaCapability {
    state.media.capability()
}

#[tauri::command]
async fn p4_media_convert(
    state: State<'_, DesktopState>,
    input: MediaConvertInput,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.media);
    tauri::async_runtime::spawn_blocking(move || service.transcode(input))
        .await
        .map_err(|error| format!("media worker failed: {error}"))?
}

#[tauri::command]
async fn p4_extract_frames(
    state: State<'_, DesktopState>,
    input: FrameExtractInput,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.media);
    tauri::async_runtime::spawn_blocking(move || service.extract_frames(input))
        .await
        .map_err(|error| format!("media worker failed: {error}"))?
}

#[tauri::command]
fn p5_comfy_capability(state: State<'_, DesktopState>) -> serde_json::Value {
    state.comfy.capability()
}

#[tauri::command]
async fn p5_comfy_queue(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.queue())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_submit(
    state: State<'_, DesktopState>,
    workflow: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.submit(workflow))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_history(
    state: State<'_, DesktopState>,
    prompt_id: String,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.history(&prompt_id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_collect(
    state: State<'_, DesktopState>,
    prompt_id: String,
) -> Result<uaw_core::comfy::ComfyOutputCollection, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.collect_outputs(&prompt_id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_interrupt(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.interrupt())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_enqueue(
    state: State<'_, DesktopState>,
    workflow: serde_json::Value,
    label: Option<String>,
) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.enqueue_job(label.as_deref(), workflow))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_jobs(
    state: State<'_, DesktopState>,
    limit: Option<u32>,
) -> Result<Vec<ComfyJobView>, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.list_jobs(limit.unwrap_or(50)))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_job_cancel(
    state: State<'_, DesktopState>,
    id: i64,
) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.cancel_job(id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_job_retry(
    state: State<'_, DesktopState>,
    id: i64,
) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.retry_job(id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p5_comfy_job_collect(
    state: State<'_, DesktopState>,
    id: i64,
) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.comfy);
    tauri::async_runtime::spawn_blocking(move || service.collect_job(id))
        .await
        .map_err(|error| error.to_string())?
}

const MAX_COMFY_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;

#[tauri::command]
async fn p5_comfy_preview(
    state: State<'_, DesktopState>,
    relative_path: String,
) -> Result<String, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        comfy_preview_data_url(&storage_root, &relative_path)
    })
    .await
    .map_err(|error| format!("preview worker failed: {error}"))?
}

fn comfy_preview_data_url(storage_root: &Path, relative_path: &str) -> Result<String, String> {
    let normalized = relative_path.replace('\\', "/");
    if !normalized.starts_with("media/comfy/") {
        return Err("preview is available only for ComfyUI outputs".to_owned());
    }
    let extension = Path::new(&normalized)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return Err("unsupported preview image format".to_owned()),
    };
    let storage =
        uaw_core::security::StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
    let path = storage
        .resolve_for_read(Path::new(&normalized))
        .map_err(|error| error.to_string())?;
    let metadata = std::fs::metadata(&path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("preview path is not a file".to_owned());
    }
    if metadata.len() > MAX_COMFY_PREVIEW_BYTES {
        return Err("preview image is larger than 32 MB".to_owned());
    }
    let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
    Ok(format!("data:{mime};base64,{}", encode_base64(&bytes)))
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(TABLE[(first >> 2) as usize] as char);
        encoded.push(TABLE[(((first & 0b11) << 4) | (second >> 4)) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            TABLE[(((second & 0b1111) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            TABLE[(third & 0b11_1111) as usize] as char
        } else {
            '='
        });
    }
    encoded
}

#[tauri::command]
async fn p9_blender_convert(
    state: State<'_, DesktopState>,
    input: ModelConvertInput,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.external);
    tauri::async_runtime::spawn_blocking(move || service.blender_convert(input))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p9_freecad_step(
    state: State<'_, DesktopState>,
    input: ModelConvertInput,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.external);
    tauri::async_runtime::spawn_blocking(move || service.freecad_export_step(input))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn p9_cad_overview(
    state: State<'_, DesktopState>,
    limit: Option<u32>,
    refresh_engines: Option<bool>,
) -> Result<CadOverview, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || {
        service.overview(limit.unwrap_or(40), refresh_engines.unwrap_or(false))
    })
    .await
    .map_err(|error| format!("cad overview worker failed: {error}"))?
}

#[tauri::command]
async fn p9_cad_inputs(state: State<'_, DesktopState>) -> Result<Vec<CadInput>, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || service.list_inputs())
        .await
        .map_err(|error| format!("cad inputs worker failed: {error}"))?
}

#[tauri::command]
async fn p9_cad_import_model(
    state: State<'_, DesktopState>,
    source_path: String,
) -> Result<CadInput, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || service.import_model(&source_path))
        .await
        .map_err(|error| format!("cad import worker failed: {error}"))?
}

#[tauri::command]
async fn p9_cad_enqueue_parametric(
    state: State<'_, DesktopState>,
    parameters: CadParameters,
) -> Result<CadJobView, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || service.enqueue_parametric(parameters))
        .await
        .map_err(|error| format!("cad enqueue worker failed: {error}"))?
}

#[tauri::command]
async fn p9_cad_enqueue_conversion(
    state: State<'_, DesktopState>,
    source: String,
    target_format: String,
) -> Result<CadJobView, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || {
        service.enqueue_conversion(&source, &target_format)
    })
    .await
    .map_err(|error| format!("cad conversion worker failed: {error}"))?
}

#[tauri::command]
async fn p9_cad_cancel(state: State<'_, DesktopState>, id: i64) -> Result<CadJobView, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || service.cancel_job(id))
        .await
        .map_err(|error| format!("cad cancel worker failed: {error}"))?
}

#[tauri::command]
async fn p9_cad_retry(state: State<'_, DesktopState>, id: i64) -> Result<CadJobView, String> {
    let service = Arc::clone(&state.cad);
    tauri::async_runtime::spawn_blocking(move || service.retry_job(id))
        .await
        .map_err(|error| format!("cad retry worker failed: {error}"))?
}

#[tauri::command]
async fn p1_send_message(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    input: SendMessageInput,
) -> Result<SendMessageResult, String> {
    let conversation_id = input.conversation_id;
    let service = Arc::clone(&state.p1);
    let cancel = service.reserve_cancellation(conversation_id)?;
    let event_app = app.clone();
    let worker_service = Arc::clone(&service);
    let worker_cancel = Arc::clone(&cancel);
    let joined = tauri::async_runtime::spawn_blocking(move || {
        worker_service.send_message_with_cancellation(
            input,
            |delta| {
                event_app
                    .emit(
                        "uaw://chat-delta",
                        json!({"conversation_id": conversation_id, "delta": delta}),
                    )
                    .map_err(|error| format!("cannot emit chat delta: {error}"))
            },
            worker_cancel,
        )
    })
    .await;
    service.release_cancellation(conversation_id, &cancel);
    let result = joined.map_err(|error| format!("chat worker failed: {error}"))?;
    if let Err(error) = &result {
        let _ = app.emit(
            "uaw://chat-error",
            json!({"conversation_id": conversation_id, "error": error}),
        );
    }
    result
}

#[tauri::command]
fn p6_overview(state: State<'_, DesktopState>) -> Result<PcOverview, String> {
    state.pc_control.overview()
}

#[tauri::command]
fn p6_add_domain(state: State<'_, DesktopState>, value: String) -> Result<String, String> {
    state.pc_control.add_domain(&value)
}

#[tauri::command]
fn p6_remove_domain(state: State<'_, DesktopState>, value: String) -> Result<(), String> {
    state.pc_control.remove_domain(&value)
}

#[tauri::command]
fn p6_add_app(state: State<'_, DesktopState>, value: String) -> Result<String, String> {
    state.pc_control.add_app(&value)
}

#[tauri::command]
fn p6_remove_app(state: State<'_, DesktopState>, value: String) -> Result<(), String> {
    state.pc_control.remove_app(&value)
}

#[tauri::command]
async fn p6_open_session(
    state: State<'_, DesktopState>,
    input: PcOpenSessionInput,
) -> Result<PcSessionView, String> {
    let service = Arc::clone(&state.pc_control);
    tauri::async_runtime::spawn_blocking(move || service.open_session(input))
        .await
        .map_err(|error| format!("P6 session worker failed: {error}"))?
}

#[tauri::command]
async fn p6_observe(
    state: State<'_, DesktopState>,
    session_id: i64,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.pc_control);
    tauri::async_runtime::spawn_blocking(move || service.observe(session_id))
        .await
        .map_err(|error| format!("P6 observe worker failed: {error}"))?
}

#[tauri::command]
fn p6_propose_action(
    state: State<'_, DesktopState>,
    input: PcActionInput,
) -> Result<PcActionResult, String> {
    state.pc_control.propose_action(input)
}

#[tauri::command]
async fn p6_confirm_action(
    state: State<'_, DesktopState>,
    approval_id: String,
    approve: bool,
) -> Result<PcActionResult, String> {
    let service = Arc::clone(&state.pc_control);
    tauri::async_runtime::spawn_blocking(move || service.confirm_action(&approval_id, approve))
        .await
        .map_err(|error| format!("P6 approval worker failed: {error}"))?
}

#[tauri::command]
async fn p6_wait_text(
    state: State<'_, DesktopState>,
    session_id: i64,
    text: String,
    timeout_ms: u64,
) -> Result<serde_json::Value, String> {
    let service = Arc::clone(&state.pc_control);
    tauri::async_runtime::spawn_blocking(move || service.wait_text(session_id, &text, timeout_ms))
        .await
        .map_err(|error| format!("P6 wait worker failed: {error}"))?
}

#[tauri::command]
async fn p6_close_session(state: State<'_, DesktopState>, session_id: i64) -> Result<(), String> {
    let service = Arc::clone(&state.pc_control);
    tauri::async_runtime::spawn_blocking(move || service.close_session(session_id))
        .await
        .map_err(|error| format!("P6 close worker failed: {error}"))?
}

#[tauri::command]
async fn p6_panic_stop(state: State<'_, DesktopState>) -> Result<usize, String> {
    let service = Arc::clone(&state.pc_control);
    tauri::async_runtime::spawn_blocking(move || service.panic_stop())
        .await
        .map_err(|error| format!("P6 stop worker failed: {error}"))?
}

#[tauri::command]
fn p7_music_overview(
    state: State<'_, DesktopState>,
    limit: Option<u32>,
) -> Result<MusicOverview, String> {
    state.music.overview(limit.unwrap_or(40))
}

#[tauri::command]
fn p7_music_jobs(
    state: State<'_, DesktopState>,
    limit: Option<u32>,
) -> Result<Vec<MusicJobView>, String> {
    state.music.list_jobs(limit.unwrap_or(40))
}

#[tauri::command]
fn p7_music_inputs(state: State<'_, DesktopState>) -> Result<Vec<MusicAudioInput>, String> {
    state.music.list_inputs()
}

#[tauri::command]
fn p7_music_import_audio(
    state: State<'_, DesktopState>,
    source_path: String,
) -> Result<MusicAudioInput, String> {
    state.music.import_audio(&source_path)
}

#[tauri::command]
fn p7_music_enqueue(
    state: State<'_, DesktopState>,
    input: MusicCreateInput,
) -> Result<MusicJobView, String> {
    state.music.enqueue_job(input)
}

#[tauri::command]
fn p7_music_cancel(state: State<'_, DesktopState>, id: i64) -> Result<MusicJobView, String> {
    state.music.cancel_job(id)
}

#[tauri::command]
fn p7_music_retry(state: State<'_, DesktopState>, id: i64) -> Result<MusicJobView, String> {
    state.music.retry_job(id)
}

#[tauri::command]
fn p7_music_export(
    state: State<'_, DesktopState>,
    id: i64,
    format: String,
) -> Result<MusicJobView, String> {
    state.music.export_job(id, &format)
}

#[tauri::command]
fn p7_music_engine_status(state: State<'_, DesktopState>) -> MusicEngineStatus {
    state.music.engine_status()
}

#[tauri::command]
fn p7_music_engine_start(state: State<'_, DesktopState>) -> Result<MusicEngineStatus, String> {
    state.music.start_engine()
}

#[tauri::command]
fn p7_music_engine_stop(state: State<'_, DesktopState>) -> Result<MusicEngineStatus, String> {
    state.music.stop_engine()
}

#[tauri::command]
async fn runtime_setup_status(
    state: State<'_, DesktopState>,
    kind: String,
) -> Result<RuntimeSetupStatus, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || match kind.as_str() {
        acestep_install::ACESTEP_KIND => Ok(acestep_install::status(&storage_root)),
        cadquery_install::CADQUERY_KIND => Ok(cadquery_install::status(&storage_root)),
        other => Err(format!("unknown runtime setup kind: {other}")),
    })
    .await
    .map_err(|error| format!("runtime setup worker failed: {error}"))?
}

#[tauri::command]
async fn runtime_setup_install(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    kind: String,
    operation_id: String,
) -> Result<RuntimeSetupResult, String> {
    if kind != acestep_install::ACESTEP_KIND && kind != cadquery_install::CADQUERY_KIND {
        return Err(format!("unknown runtime setup kind: {kind}"));
    }
    let storage_root = desktop_storage_root(&state)?;
    let registry = Arc::clone(&state.runtime_installs);
    let cancel = registry.register(&operation_id)?;
    let token = Arc::clone(&cancel);
    if kind == acestep_install::ACESTEP_KIND {
        let _ = state.music_engine.stop();
    }
    let progress_app = app.clone();
    let worker_kind = kind.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let emit = |progress: RuntimeInstallProgress| {
            let _ = progress_app.emit("uaw://runtime-setup-progress", &progress);
        };
        if worker_kind == acestep_install::ACESTEP_KIND {
            acestep_install::install(&storage_root, &token, emit)
        } else {
            cadquery_install::install(&storage_root, &token, emit)
        }
    })
    .await;
    registry.release(&operation_id, &cancel);
    joined.map_err(|error| format!("runtime setup worker failed: {error}"))?
}

#[tauri::command]
fn runtime_setup_cancel(state: State<'_, DesktopState>, operation_id: String) -> bool {
    state.runtime_installs.cancel(&operation_id)
}

#[tauri::command]
async fn runtime_setup_remove(
    state: State<'_, DesktopState>,
    kind: String,
) -> Result<RuntimeSetupStatus, String> {
    let storage_root = desktop_storage_root(&state)?;
    match kind.as_str() {
        acestep_install::ACESTEP_KIND => {
            let _ = state.music_engine.stop();
        }
        cadquery_install::CADQUERY_KIND => {}
        other => return Err(format!("unknown runtime setup kind: {other}")),
    }
    tauri::async_runtime::spawn_blocking(move || match kind.as_str() {
        acestep_install::ACESTEP_KIND => acestep_install::remove(&storage_root),
        _ => cadquery_install::remove(&storage_root),
    })
    .await
    .map_err(|error| format!("runtime setup worker failed: {error}"))?
}

#[tauri::command]
async fn p8_video_overview(
    state: State<'_, DesktopState>,
    limit: Option<u32>,
) -> Result<serde_json::Value, String> {
    let engine = state.engines.refresh_comfy_status();
    let media = state.media.capability();
    let service = Arc::clone(&state.video);
    let overview = tauri::async_runtime::spawn_blocking(move || {
        let hardware = detect_hardware();
        service.overview(limit.unwrap_or(40), Some(&hardware))
    })
    .await
    .map_err(|error| format!("video overview worker failed: {error}"))??;
    Ok(json!({"overview":overview,"engine":engine,"media":media}))
}

#[tauri::command]
async fn p8_video_model_download(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    model_id: String,
    operation_id: String,
) -> Result<VideoModelDownloadResult, String> {
    let storage_root = desktop_storage_root(&state)?;
    let registry = Arc::clone(&state.video_downloads);
    let cancel = registry.register(&operation_id)?;
    let token = Arc::clone(&cancel);
    let progress_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        download_video_model(&storage_root, &model_id, &token, |progress| {
            let _ = progress_app.emit("p8-video-model-progress", &progress);
        })
    })
    .await
    .map_err(|error| format!("video model worker failed: {error}"))?;
    registry.release(&operation_id, &cancel);
    result
}

#[tauri::command]
fn p8_video_model_download_cancel(state: State<'_, DesktopState>, operation_id: String) -> bool {
    state.video_downloads.cancel(&operation_id)
}

#[tauri::command]
async fn p8_video_model_remove(
    state: State<'_, DesktopState>,
    model_id: String,
) -> Result<(), String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || remove_video_model(&storage_root, &model_id))
        .await
        .map_err(|error| format!("video model worker failed: {error}"))?
}

#[tauri::command]
fn p8_video_inputs(state: State<'_, DesktopState>) -> Result<Vec<VideoImageInput>, String> {
    state.video.list_inputs()
}

#[tauri::command]
async fn p8_video_import_image(
    state: State<'_, DesktopState>,
    source_path: String,
) -> Result<VideoImageInput, String> {
    let service = Arc::clone(&state.video);
    tauri::async_runtime::spawn_blocking(move || service.import_image(&source_path))
        .await
        .map_err(|error| format!("video import worker failed: {error}"))?
}

#[tauri::command]
async fn p8_video_enqueue(
    state: State<'_, DesktopState>,
    input: VideoCreateInput,
) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.video);
    let job = tauri::async_runtime::spawn_blocking(move || service.enqueue_job(input))
        .await
        .map_err(|error| format!("video enqueue worker failed: {error}"))??;
    let runtime = state.engines.refresh_comfy_status();
    if runtime.installed && runtime.pid.is_none() && runtime.lifecycle != EngineLifecycle::Starting
    {
        let supervisor = Arc::clone(&state.engines);
        let _ = tauri::async_runtime::spawn_blocking(move || supervisor.start_comfyui()).await;
    }
    Ok(job)
}

#[tauri::command]
async fn p8_video_cancel(state: State<'_, DesktopState>, id: i64) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.video);
    tauri::async_runtime::spawn_blocking(move || service.cancel_job(id))
        .await
        .map_err(|error| format!("video cancel worker failed: {error}"))?
}

#[tauri::command]
async fn p8_video_retry(state: State<'_, DesktopState>, id: i64) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.video);
    tauri::async_runtime::spawn_blocking(move || service.retry_job(id))
        .await
        .map_err(|error| format!("video retry worker failed: {error}"))?
}

#[tauri::command]
async fn p8_video_export(state: State<'_, DesktopState>, id: i64) -> Result<ComfyJobView, String> {
    let service = Arc::clone(&state.video);
    tauri::async_runtime::spawn_blocking(move || service.export_job(id))
        .await
        .map_err(|error| format!("video export worker failed: {error}"))?
}

#[tauri::command]
fn local_models_location(
    state: State<'_, DesktopState>,
    kind: LocalModelKind,
) -> Result<ModelLocationView, String> {
    let storage_root = desktop_storage_root(&state)?;
    Ok(local_model_location(&storage_root, kind))
}

#[tauri::command]
async fn local_models_list(
    state: State<'_, DesktopState>,
    kind: LocalModelKind,
) -> Result<LocalModelKindView, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || list_local_models(&storage_root, kind))
        .await
        .map_err(|error| format!("local models list worker failed: {error}"))
}

#[tauri::command]
async fn local_models_scan(
    state: State<'_, DesktopState>,
    kind: LocalModelKind,
) -> Result<LocalModelKindView, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || scan_local_models(&storage_root, kind))
        .await
        .map_err(|error| format!("local models scan worker failed: {error}"))?
}

#[tauri::command]
async fn local_models_open(
    state: State<'_, DesktopState>,
    kind: LocalModelKind,
) -> Result<ModelLocationView, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let view = uaw_core::local_models::ensure_location(&storage_root, kind)?;
        for directory in &view.directories {
            open_local_models_folder(Path::new(&directory.path))?;
        }
        Ok(view)
    })
    .await
    .map_err(|error| format!("local models open worker failed: {error}"))?
}

#[tauri::command]
async fn local_models_set_hidden(
    state: State<'_, DesktopState>,
    id: String,
    hidden: bool,
) -> Result<Vec<LocalModelView>, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || set_local_model_hidden(&storage_root, &id, hidden))
        .await
        .map_err(|error| format!("local models hide worker failed: {error}"))?
}

#[tauri::command]
async fn local_models_forget(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<Vec<LocalModelView>, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || local_model_forget(&storage_root, &id))
        .await
        .map_err(|error| format!("local models forget worker failed: {error}"))?
}

#[tauri::command]
async fn local_models_import_ollama(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<LocalModelView, String> {
    let storage_root = desktop_storage_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || import_ollama_model(&storage_root, &id))
        .await
        .map_err(|error| format!("local model import worker failed: {error}"))?
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            configure_bundled_runtime(app.handle());
            if let Ok(location) = uaw_core::storage_location::resolve_storage_location() {
                let _ = uaw_core::storage_migration::reconcile_on_startup(&location);
            }
            let application = P0Application::start()
                .map_err(|error| std::io::Error::other(format!("cannot start core: {error}")))?;
            uaw_core::ollama_setup::set_models_dir(Some(
                uaw_core::storage_migration::ollama_models_dir(application.storage_root()),
            ));
            let p1 = Arc::new(
                P1Service::open(application.storage_root()).map_err(|error| {
                    std::io::Error::other(format!("cannot open P1 service: {error}"))
                })?,
            );
            let tools = Arc::new(ToolGateway::open(application.storage_root()).map_err(
                |error| std::io::Error::other(format!("cannot open tool gateway: {error}")),
            )?);
            let pc_control = Arc::new(PcControlService::open(application.storage_root()).map_err(
                |error| std::io::Error::other(format!("cannot open P6 control service: {error}")),
            )?);
            let music_engine = Arc::new(MusicEngine::open(application.storage_root()).map_err(
                |error| std::io::Error::other(format!("cannot open P7 music engine: {error}")),
            )?);
            let music = Arc::new(
                MusicService::open(application.storage_root(), Arc::clone(&music_engine)).map_err(
                    |error| std::io::Error::other(format!("cannot open P7 music service: {error}")),
                )?,
            );
            let documents = DocumentService::open(application.storage_root()).map_err(|error| {
                std::io::Error::other(format!("cannot open document service: {error}"))
            })?;
            let agent = Arc::new(
                AgentService::open(
                    application.storage_root(),
                    Arc::clone(&tools),
                    Arc::clone(&p1),
                )
                .map_err(|error| {
                    std::io::Error::other(format!("cannot open agent service: {error}"))
                })?,
            );
            let mcp = Arc::new(
                McpService::open(application.storage_root()).map_err(|error| {
                    std::io::Error::other(format!("cannot open MCP service: {error}"))
                })?,
            );
            let media = Arc::new(FfmpegService::open(application.storage_root()).map_err(
                |error| std::io::Error::other(format!("cannot open media service: {error}")),
            )?);
            let comfy = Arc::new(
                ComfyService::from_environment_with_storage(application.storage_root()).map_err(
                    |error| std::io::Error::other(format!("cannot open ComfyUI service: {error}")),
                )?,
            );
            let video = Arc::new(
                VideoService::open(
                    application.storage_root(),
                    Arc::clone(&comfy),
                    Arc::clone(&media),
                )
                .map_err(|error| {
                    std::io::Error::other(format!("cannot open P8 video service: {error}"))
                })?,
            );
            let engines = Arc::new(
                EngineSupervisor::open(application.storage_root(), Arc::clone(&comfy)).map_err(
                    |error| {
                        std::io::Error::other(format!("cannot open engine supervisor: {error}"))
                    },
                )?,
            );
            let external = Arc::new(
                ExternalEngineService::open(application.storage_root()).map_err(|error| {
                    std::io::Error::other(format!("cannot open external engine service: {error}"))
                })?,
            );
            let backups = Arc::new(BackupService::open(application.storage_root()).map_err(
                |error| std::io::Error::other(format!("cannot open backup service: {error}")),
            )?);
            let cad = Arc::new(
                CadService::open(application.storage_root()).map_err(|error| {
                    std::io::Error::other(format!("cannot open cad service: {error}"))
                })?,
            );
            let auto_start = Arc::clone(&engines);
            let queue_worker = Arc::clone(&comfy);
            let music_worker = Arc::clone(&music);
            let cad_worker = Arc::clone(&cad);
            let recovery_agent = Arc::clone(&agent);
            let catalog_root = application.storage_root().to_path_buf();
            let local_models_root = application.storage_root().to_path_buf();
            let catalog_source = application.catalog_source_url();
            let catalog_check_lock = Arc::new(Mutex::new(()));
            let background_catalog_lock = Arc::clone(&catalog_check_lock);
            let background_catalog_app = app.handle().clone();
            app.manage(DesktopState {
                core: Mutex::new(application),
                p1,
                tools,
                documents: Arc::new(documents),
                agent,
                mcp,
                media,
                comfy,
                engines,
                external,
                model_pulls: Arc::new(ModelPullRegistry::default()),
                backups,
                backup_transfers: Arc::new(BackupTransferRegistry::default()),
                offline_packs: Arc::new(OfflinePackRegistry::default()),
                image_downloads: Arc::new(OfflinePackRegistry::default()),
                setup_runs: Arc::new(OfflinePackRegistry::default()),
                catalog_check_lock,
                app_update_busy: Arc::new(AtomicBool::new(false)),
                pc_control,
                music,
                music_engine,
                video,
                video_downloads: Arc::new(OfflinePackRegistry::default()),
                runtime_installs: Arc::new(OfflinePackRegistry::default()),
                cad,
            });
            recovery_agent.recover_in_background();
            std::thread::Builder::new()
                .name("uaw-local-models".to_owned())
                .spawn(move || uaw_core::local_models::scan_all(&local_models_root))
                .map_err(|error| {
                    std::io::Error::other(format!("cannot start local models scan: {error}"))
                })?;
            std::thread::Builder::new()
                .name("uaw-comfy-queue".to_owned())
                .spawn(move || loop {
                    let _ = queue_worker.process_queue_once();
                    std::thread::sleep(std::time::Duration::from_secs(2));
                })
                .map_err(|error| {
                    std::io::Error::other(format!("cannot start ComfyUI queue worker: {error}"))
                })?;
            std::thread::Builder::new()
                .name("uaw-music-queue".to_owned())
                .spawn(move || loop {
                    let _ = music_worker.process_queue_once();
                    std::thread::sleep(std::time::Duration::from_secs(2));
                })
                .map_err(|error| {
                    std::io::Error::other(format!("cannot start music queue worker: {error}"))
                })?;
            std::thread::Builder::new()
                .name("uaw-cad-queue".to_owned())
                .spawn(move || loop {
                    let _ = cad_worker.process_queue_once();
                    std::thread::sleep(std::time::Duration::from_secs(1));
                })
                .map_err(|error| {
                    std::io::Error::other(format!("cannot start CAD queue worker: {error}"))
                })?;
            std::thread::spawn(move || {
                let _ = auto_start.start_comfyui();
            });
            if let Some(source_url) = catalog_source {
                std::thread::Builder::new()
                    .name("uaw-catalog-updates".to_owned())
                    .spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(5));
                        loop {
                            let result = background_catalog_lock.lock().ok().and_then(|_guard| {
                                check_catalog(&catalog_root, Some(source_url.as_str())).ok()
                            });
                            if let Some(result) = result {
                                if !result.updates.is_empty() {
                                    let names = result
                                        .updates
                                        .iter()
                                        .map(|item| item.name.clone())
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    let _ = background_catalog_app.emit(
                                        "uaw://update-available",
                                        json!({"components": names, "updates": result.updates}),
                                    );
                                }
                            }
                            std::thread::sleep(std::time::Duration::from_secs(6 * 60 * 60));
                        }
                    })
                    .map_err(|error| {
                        std::io::Error::other(format!(
                            "cannot start catalog update worker: {error}"
                        ))
                    })?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            p0_status,
            p0_health,
            p1_list_providers,
            p1_save_provider,
            p1_delete_provider,
            p1_test_provider,
            p1_available_models,
            p1_ollama_ensure,
            p1_ollama_install,
            p1_ollama_model_catalog,
            p1_ollama_model_pull,
            p1_ollama_model_pull_cancel,
            p1_list_conversations,
            p1_create_conversation,
            p1_update_conversation,
            p1_delete_conversation,
            p1_messages,
            p1_generation_settings,
            p1_save_generation_settings,
            p1_cancel,
            p1_send_message,
            p1_generate_text,
            p2_list_tools,
            p2_permission_mode,
            p2_set_permission_mode,
            p2_invoke_tool,
            p2_confirm_tool,
            p2_tool_history,
            p3_list_documents,
            p3_read_document,
            p3_create_document,
            p3_convert_document,
            p3_save_document,
            p3_document_history,
            p3_restore_document,
            p3_delete_document,
            p2_list_mcp,
            p2_save_mcp,
            p2_delete_mcp,
            p2_discover_mcp,
            p2_call_mcp,
            p2_cancel_mcp,
            p2_list_tasks,
            p2_create_task,
            p2_confirm_task,
            p2_cancel_task,
            p2_resume_task,
            p2_retry_task_planning,
            p4_hardware,
            p4_hardware_setup,
            p4_save_hardware_profile,
            p4_setup_plan,
            p4_setup_run_base,
            p4_setup_health,
            p4_engines,
            p4_engine_checks,
            p4_comfy_engine_status,
            p4_comfy_engine_start,
            p4_comfy_engine_stop,
            p4_comfy_engine_check,
            p4_media_capability,
            p4_media_convert,
            p4_extract_frames,
            p5_comfy_capability,
            p5_comfy_queue,
            p5_comfy_submit,
            p5_comfy_history,
            p5_comfy_collect,
            p5_comfy_interrupt,
            p5_comfy_enqueue,
            p5_comfy_jobs,
            p5_comfy_job_cancel,
            p5_comfy_job_retry,
            p5_comfy_job_collect,
            p5_comfy_preview,
            p5_components_catalog,
            p5_component_states,
            p5_component_install,
            p5_image_model_catalog,
            p5_image_model_download,
            p5_image_model_download_cancel,
            p5_image_model_remove,
            p5_image_generate,
            p5_catalog_status,
            p5_catalog_check,
            p10_app_update_status,
            p10_app_update_check,
            p10_app_update_install,
            p5_system_load,
            backup_list,
            backup_create,
            backup_export,
            backup_preview_import,
            backup_import,
            backup_transfer_cancel,
            backup_stage_restore,
            backup_take_notice,
            backup_restart,
            storage_location_view,
            storage_space_view,
            storage_location_set,
            storage_location_restart,
            storage_migration_plan,
            storage_migration_start,
            storage_migration_status,
            storage_migration_rollback,
            storage_migration_cleanup,
            storage_migration_ollama,
            storage_migration_dismiss,
            storage_inventory_scan,
            storage_inventory_clean,
            offline_pack_export,
            offline_pack_candidates,
            offline_pack_preview,
            offline_pack_install,
            offline_pack_cancel,
            p10_verify_distribution,
            p9_blender_convert,
            p9_freecad_step,
            p9_cad_overview,
            p9_cad_inputs,
            p9_cad_import_model,
            p9_cad_enqueue_parametric,
            p9_cad_enqueue_conversion,
            p9_cad_cancel,
            p9_cad_retry,
            p6_overview,
            p6_add_domain,
            p6_remove_domain,
            p6_add_app,
            p6_remove_app,
            p6_open_session,
            p6_observe,
            p6_propose_action,
            p6_confirm_action,
            p6_wait_text,
            p6_close_session,
            p6_panic_stop,
            p7_music_overview,
            p7_music_jobs,
            p7_music_inputs,
            p7_music_import_audio,
            p7_music_enqueue,
            p7_music_cancel,
            p7_music_retry,
            p7_music_export,
            p7_music_engine_status,
            p7_music_engine_start,
            p7_music_engine_stop,
            runtime_setup_status,
            runtime_setup_install,
            runtime_setup_cancel,
            runtime_setup_remove,
            p8_video_overview,
            p8_video_model_download,
            p8_video_model_download_cancel,
            p8_video_model_remove,
            p8_video_inputs,
            p8_video_import_image,
            p8_video_enqueue,
            p8_video_cancel,
            p8_video_retry,
            p8_video_export,
            local_models_location,
            local_models_list,
            local_models_scan,
            local_models_open,
            local_models_set_hidden,
            local_models_forget,
            local_models_import_ollama,
        ]);
    let app = builder
        .build(tauri::generate_context!())
        .expect("failed to build the UAW desktop shell");
    app.run(|app_handle, event| {
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
            let state = app_handle.state::<DesktopState>();
            state.engines.shutdown();
            state.music_engine.shutdown();
            if let Ok(mut application) = state.core.lock() {
                let _ = application.shutdown();
            };
        }
    });
}

fn configure_bundled_runtime(app: &tauri::AppHandle) {
    let Ok(resource_dir) = app.path().resource_dir() else {
        return;
    };
    let python = resource_dir.join("python").join("python.exe");
    if python.is_file() {
        std::env::set_var("UAW_PYTHON_EXECUTABLE", &python);
    }
    let orchestrator = resource_dir.join("orchestrator");
    if orchestrator.join("uaw_orchestrator").is_dir() {
        std::env::set_var("UAW_ORCHESTRATOR_SOURCE", &orchestrator);
    }
}
