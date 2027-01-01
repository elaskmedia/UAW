import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { APP_INFO, SUPPORT } from "./branding";
import { BrandMark, SplashScreen, type SplashPhase } from "./BrandAnimation";
import { HelpGuide } from "./HelpGuide";
import { Icon } from "./Icon";
import {
  OllamaModels,
  type OllamaModelCatalog,
  type OllamaModelEntry,
  type OllamaModelPullProgress,
} from "./OllamaModels";
import { SystemMonitor } from "./SystemMonitor";
import { LANGUAGES, useI18n } from "./i18n";
import { Select } from "./Select";
import { ResponseStyleControl } from "./ResponseStyleControl";
import { PcControl } from "./PcControl";
import { MusicStudio } from "./MusicStudio";
import { VideoStudio } from "./VideoStudio";
import { CadStudio } from "./CadStudio";
import { LocalModelsPanel, useLocalModels } from "./LocalModels";
import { RuntimeSetupCard } from "./RuntimeSetup";
import { DownloadRateLabel } from "./DownloadMetrics";
import { StorageSpaceSummary } from "./StorageSpace";
import { Workshop } from "./Workshop";
import { playNotificationSound, type NotificationTone } from "./notifications";
import { useDialogFocus } from "./useDialogFocus";
import uawLogo from "./assets/uaw-logo.png";

type Mode = "local" | "cloud";
type ProviderKind = "ollama" | "openai_compatible";

type OllamaEnsure = { installed: boolean; running: boolean; started: boolean; executable: string | null; detail: string };
type OllamaModelPullResult = { model: string; installed: boolean; total_bytes: number };
type InstallProgress = { component: string; phase: string; downloaded: number; total: number | null; message: string };
type ComponentVariant = { id: string; label: string; url: string; sha256: string; size_bytes: number };
type ComponentSpec = { id: string; name: string; description: string; version: string; homepage: string; note: string; variants: ComponentVariant[] };
type ComponentInstallResult = { id: string; version: string; path: string; executable: string | null; already_installed: boolean; bytes: number };
type ComponentState = { id: string; installed: boolean; present: boolean; version: string | null; variant: string | null; integrity: string; update_available: boolean; repair_available: boolean; rollback_available: boolean; previous_version: string | null; executable: string | null };
type ComponentAction = "install" | "repair" | "update" | "rollback";
type CatalogUpdate = { id: string; name: string; current_version: string | null; available_version: string; size_bytes: number };
type CatalogStatus = { source_configured: boolean; source_url: string | null; active_source: string; catalog_version: number; generated_at: string | null; checked_at_unix_ms: number | null; last_error: string | null; updates: CatalogUpdate[] };
type StorageLocationView = { active_root: string; program_dir: string; settings_file: string; manual_root: string | null; pending_root: string; source: "portable" | "legacy" | "manual" | "environment"; legacy_root: string | null; restart_required: boolean; warning: string | null };
type StorageMigrationEntry = { name: string; is_dir: boolean; bytes: number; files: number; done: boolean; cleaned: boolean };
type StorageMigrationOllama = { source: string; target: string; bytes: number; files: number; state: string };
type StorageMigrationJournal = { schema: number; direction: string; phase: string; source_root: string; target_root: string; previous_manual_root: string | null; target_preexisted: boolean; created_at_unix_ms: number; updated_at_unix_ms: number; total_bytes: number; total_files: number; copied_bytes: number; copied_files: number; entries: StorageMigrationEntry[]; ollama: StorageMigrationOllama | null; error: string | null; cleanup_errors: string[] };
type StorageMigrationPlan = { source_root: string; target_root: string; possible: boolean; reasons: string[]; entries: StorageMigrationEntry[]; total_bytes: number; total_files: number; free_bytes: number | null; target_not_empty: boolean; target_has_data: boolean; ollama_source: string; ollama_target: string; ollama_bytes: number; ollama_files: number; ollama_present: boolean; ollama_running: boolean; program_dir: string; default_target: string };
type StorageMigrationProgress = { phase: string; current: string; copied_bytes: number; total_bytes: number; copied_files: number; total_files: number };
type StorageCleanupCandidate = { id: string; category: string; bytes: number; files: number; modified_at_unix_ms: number; reason: string };
type StorageInventory = { root: string; generated_at_unix_ms: number; total_bytes: number; total_files: number; candidates: StorageCleanupCandidate[]; candidates_bytes: number; duplicates: { bytes: number; files: string[]; wasted_bytes: number }[]; duplicates_wasted_bytes: number };
type StorageCleanupReport = { removed: string[]; failed: string[]; freed_bytes: number; freed_files: number };
type CatalogCheckResult = { changed: boolean; catalog_version: number; generated_at: string; checked_at_unix_ms: number; updates: CatalogUpdate[] };
type AppUpdateStatus = { schema_version: number; current_version: string; source_url: string; checked_at_unix_ms: number | null; available_version: string | null; notes: string | null; last_error: string | null };
type AppUpdateProgress = { phase: "downloading" | "installing" | string; downloaded_bytes: number; total_bytes: number | null };

const catalogErrorKey = (reason: unknown) => {
  const text = String(reason);
  if (text.includes("catalog-source:not-configured") || text.includes("catalog-source:invalid")) return "updates.errorSource";
  if (text.includes("catalog-network") || text.includes("catalog-http")) return "updates.errorNetwork";
  if (text.includes("catalog-downgrade") || text.includes("catalog-conflict")) return "updates.errorSafety";
  return "updates.errorInvalid";
};

const appUpdateErrorKey = (reason: unknown) => {
  const text = String(reason).toLowerCase();
  if (text.includes("app-update-none")) return "appUpdate.errorNone";
  if (text.includes("app-update-busy")) return "appUpdate.errorBusy";
  if (text.includes("app-update-source") || text.includes("secure protocol") || text.includes("insecure transport") || text.includes("invalid url")) return "appUpdate.errorSource";
  if (text.includes("signature") || text.includes("signed version") || text.includes("signed for version") || text.includes("does not specify the version") || text.includes("version mismatch") || text.includes("minisign") || text.includes("public key")) return "appUpdate.errorSignature";
  if (text.includes("network") || text.includes("request") || text.includes("connect") || text.includes("timed out") || text.includes("download") || text.includes("404")) return "appUpdate.errorNetwork";
  return "appUpdate.errorInvalid";
};

const progressPercent = (value: InstallProgress | null) => (value && value.total ? Math.min(100, Math.round((value.downloaded / value.total) * 100)) : 0);

type Provider = {
  id: number;
  name: string;
  mode: Mode;
  kind: ProviderKind;
  base_url: string;
  default_model: string;
  enabled: boolean;
  has_api_key: boolean;
};

type Conversation = {
  id: number;
  title: string;
  mode: Mode;
  provider_id: number | null;
  provider_name: string | null;
  model: string;
  system_prompt: string;
  temperature: number;
  max_tokens: number;
  updated_at_unix_ms: number;
};

type Message = {
  id: number;
  conversation_id: number;
  role: "system" | "user" | "assistant";
  content: string;
  status: string;
  error: string | null;
  created_at_unix_ms: number;
};

type GenerationSettings = { temperature: number; max_tokens: number };
type Attachment = { name: string; text: string };
type View = "chat" | "providers" | "settings" | "workshop" | "tools" | "documents" | "setup" | "monitor" | "pc" | "music" | "video" | "cad";

function isWinterSeason(now = new Date()): boolean {
  const month = now.getMonth();
  const date = now.getDate();
  return month === 11 || month === 0 || (month === 1 && date === 1);
}

type ToolView = { name: string; description: string; permission: string };
type ToolPermissionMode = "read_only" | "confirm" | "auto_project";
type ToolOutcome = { status: string; approval_id: string | null; message: string; result: unknown };
type ToolAudit = { id: number; tool: string; target_path: string | null; status: string; detail: string | null; created_at_unix_ms: number };
type DocumentInfo = { path: string; format: string; bytes: number; modified_at_unix_ms: number };
type DocumentContent = { path: string; format: string; text: string; metadata: unknown; revision: string; modified_at_unix_ms: number };
type DocumentHistoryEntry = { revision: string; bytes: number; created_at_unix_ms: number };
type ProjectEntry = { name: string; directory: boolean; bytes: number };
type ProjectEditor = { path: string; original: string; isNew: boolean };
type McpServer = { id: number; name: string; command: string; args: string[]; enabled: boolean };
type AgentTask = { id: number; goal: string; status: string; plan: unknown; result: unknown; error: string | null; mode: string; provider_id: number | null; recovery_count: number; recovery_pending: boolean; checkpoints: unknown[]; created_at_unix_ms: number; updated_at_unix_ms: number };
type DataStatus = "available" | "partial" | "unavailable";
type HardwareReport = {
  os_name: string;
  architecture: string;
  cpu: string | null;
  cpu_cores: number | null;
  cpu_logical_threads: number | null;
  cpu_max_clock_mhz: number | null;
  cpu_source: string;
  cpu_status: DataStatus;
  ram_bytes: number | null;
  ram_available_bytes: number | null;
  ram_used_bytes: number | null;
  ram_source: string | null;
  ram_status: DataStatus;
  gpus: Array<{
    name: string | null;
    vendor_id: number | null;
    device_id: number | null;
    adapter_ram_bytes: number | null;
    shared_system_memory_bytes: number | null;
    memory_source: string | null;
    memory_status: DataStatus;
    kind: "integrated" | "discrete" | "software" | "unknown";
    driver_version: string | null;
    source: string;
  }>;
  gpu_source: string;
  gpu_status: DataStatus;
  disks: Array<{ device_id: string; free_bytes: number | null; total_bytes: number | null }>;
  physical_disks: Array<{
    device_id: string | null;
    model: string | null;
    size_bytes: number | null;
    interface_type: string | null;
    media_type: string | null;
  }>;
  storage_source: string;
  storage_status: DataStatus;
  detection_warnings: string[];
};
type HardwareProfile = "lite" | "balanced" | "performance" | "advanced";
type HardwareProfileAdvice = {
  schema_version: string;
  recommended_profile: HardwareProfile | null;
  basis: "measured" | "partial" | "insufficient";
  usable_gpu_memory_bytes: number | null;
  physical_gpu_count: number;
  software_adapter_count: number;
  reasons: string[];
};
type HardwareSetupView = {
  hardware: HardwareReport;
  advice: HardwareProfileAdvice;
  selected_profile: HardwareProfile | null;
};
type EngineStatus = { id: string; capability: string; available: boolean; installed: boolean; executable: string | null; detail: string };
type EngineLifecycle = "not_installed" | "stopped" | "starting" | "running" | "error";
type EngineRuntimeStatus = {
  id: string;
  lifecycle: EngineLifecycle;
  installed: boolean;
  executable: string | null;
  endpoint: string | null;
  pid: number | null;
  started_at_unix_ms: number | null;
  detail: string;
  log_tail: string[];
};
type EngineCheck = { id: string; installed: boolean; executable: string | null; version: string | null; detail: string };
type Toast = { id: number; tone: NotificationTone; title: string; message?: string };
type MediaCapability = { available: boolean; executable: string | null; version: string | null };
type ComfyCapability = { available: boolean; endpoint: string | null; scope: string };
type ComfyOutputFile = { relative_path: string; node_id: string; content_type: string; bytes: number };
type ComfyJob = {
  id: number;
  label: string;
  status: "queued" | "submitted" | "running" | "completed" | "failed" | "cancelled";
  prompt_id: string | null;
  outputs: { files?: ComfyOutputFile[]; warnings?: string[] } | null;
  error: string | null;
  attempts: number;
  created_at_unix_ms: number;
  started_at_unix_ms: number | null;
  finished_at_unix_ms: number | null;
  updated_at_unix_ms: number;
};
type BackupSummary = {
  id: string;
  created_at_unix_ms: number;
  size_bytes: number;
  app_version: string;
  valid: boolean;
};
type BackupNotice = { backup_id: string; occurred_at_unix_ms: number; ok: boolean };
type BackupExportResult = { path: string; file_name: string; size_bytes: number; encrypted: boolean };
type BackupImportPreview = {
  encrypted: boolean;
  size_bytes: number;
  created_at_unix_ms: number | null;
  app_version: string | null;
};
type BackupTransferStage = "preparing" | "transferring" | "validating" | "finishing";
type BackupTransferProgress = {
  operation_id: string;
  stage: BackupTransferStage;
  completed_bytes: number;
  total_bytes: number;
};
type BackupTransferDialog =
  | { kind: "export"; backup: BackupSummary; protect: boolean; password: string; confirmation: string }
  | { kind: "import"; source: string; file_name: string; preview: BackupImportPreview; password: string };

type BackupErrorKind = "cancelled" | "passwordRequired" | "passwordOrDamaged" | "invalidFile" | "unsupported" | "destination" | null;

type OfflinePackCandidate = { id: string; name: string; version: string; variant: string; size_bytes: number; skipped_count: number };
type OfflinePackProgressStage = "scanning" | "packing" | "extracting" | "activating" | "finishing";
type OfflinePackProgress = { operation_id: string; stage: OfflinePackProgressStage; completed_bytes: number; total_bytes: number; component_id: string | null };
type OfflinePackExportResult = { path: string; file_name: string; size_bytes: number; sha256: string; skipped_count: number };
type OfflinePackPreviewComponent = { id: string; name: string; version: string; variant: string; size_bytes: number; installed: boolean; installed_version: string | null; installed_integrity: string };
type OfflinePackPreviewModel = { id: string; name: string; file_name: string; size_bytes: number; installed: boolean; integrity: string };
type OfflinePackPreview = { size_bytes: number; unpacked_size_bytes: number; created_at_unix_ms: number; app_version: string; components: OfflinePackPreviewComponent[]; models: OfflinePackPreviewModel[]; skipped_count: number };
type OfflinePackInstallResult = { components: Array<{ id: string; name: string; version: string; variant: string; size_bytes: number; path: string; executable: string | null }>; models: Array<{ id: string; name: string; file_name: string; size_bytes: number; path: string }>; unpacked_size_bytes: number };
type OfflinePackDialog =
  | { kind: "export"; candidates: OfflinePackCandidate[]; selected: string[] }
  | { kind: "import"; source: string; file_name: string; preview: OfflinePackPreview };
type OfflinePackErrorKind = "cancelled" | "invalid" | "unsupported" | "integrity" | "destination" | "untracked" | null;

type SetupPlanItem = { id: string; name: string; kind: string; variant: string | null; version: string; size_bytes: number; installed: boolean; integrity: string; action: string; reason: string };
type SetupPlan = { schema_version: string; profile: HardwareProfile; items: SetupPlanItem[]; estimated_download_bytes: number; all_ready: boolean; warnings: string[] };
type SetupProgress = { operation_id: string; item_id: string; phase: string; downloaded_bytes: number; total_bytes: number | null; message: string };
type SetupHealthCheck = { id: string; label: string; ok: boolean; detail: string };
type ImageModelView = {
  id: string; name: string; description: string; file_name: string; homepage: string; license: string; sha256: string;
  size_bytes: number; min_ram_bytes: number; recommended_vram_bytes: number; recommended_width: number; recommended_height: number;
  installed: boolean; integrity: string; compatible: boolean; resource_state: string; resource_note: string; recommended: boolean;
};
type ImageModelCatalogView = { schema_version: string; recommended_id: string; models: ImageModelView[] };
type ImageModelDownloadProgress = { model_id: string; phase: string; downloaded_bytes: number; total_bytes: number; message: string };
type ImageModelDownloadResult = { model_id: string; file_name: string; path: string; size_bytes: number; sha256: string; already_installed: boolean };
type DistributionVerification = { manifest: { app_version: string; profile: string }; root: string; verified_files: number; verified_bytes: number };

function classifyBackupError(reason: unknown): BackupErrorKind {
  const value = String(reason);
  if (value.startsWith("backup-cancelled:")) return "cancelled";
  if (value.startsWith("backup-password-required:")) return "passwordRequired";
  if (value.startsWith("backup-password-or-damaged:")) return "passwordOrDamaged";
  if (value.startsWith("backup-invalid-file:")) return "invalidFile";
  if (value.startsWith("backup-unsupported-version:")) return "unsupported";
  if (value.startsWith("backup-destination-error:")) return "destination";
  return null;
}

function createBackupOperationId() {
  return `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

function classifyOfflinePackError(reason: unknown): OfflinePackErrorKind {
  const value = String(reason);
  if (value.startsWith("offline-pack-cancelled:")) return "cancelled";
  if (value.startsWith("offline-pack-invalid:")) return "invalid";
  if (value.startsWith("offline-pack-unsupported:")) return "unsupported";
  if (value.startsWith("offline-pack-integrity:")) return "integrity";
  if (value.startsWith("offline-pack-destination-error:")) return "destination";
  if (value.startsWith("offline-pack-component-untracked:")) return "untracked";
  return null;
}

function createOfflinePackOperationId() {
  return `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

type ProviderForm = {
  id?: number;
  name: string;
  mode: Mode;
  kind: ProviderKind;
  base_url: string;
  default_model: string;
  api_key: string;
  enabled: boolean;
};

const emptyProvider = (mode: Mode): ProviderForm => ({
  name: mode === "local" ? "Ollama" : "OpenAI-compatible",
  mode,
  kind: mode === "local" ? "ollama" : "openai_compatible",
  base_url: mode === "local" ? "http://127.0.0.1:11434" : "https://api.openai.com/v1",
  default_model: mode === "local" ? "qwen2.5:1.5b" : "gpt-4.1-mini",
  api_key: "",
  enabled: true,
});

const TEXT_EXTENSIONS = new Set([
  "txt", "md", "markdown", "csv", "json", "jsonl", "xml", "yaml", "yml", "log",
  "html", "htm", "css", "js", "jsx", "ts", "tsx", "py", "rs", "toml", "ini", "sql",
]);

const CLOUD_PRESETS: Record<string, { name: string; base_url: string; model: string; keyUrl: string }> = {
  openai: { name: "OpenAI", base_url: "https://api.openai.com/v1", model: "gpt-4.1-mini", keyUrl: "https://platform.openai.com/api-keys" },
  openrouter: { name: "OpenRouter", base_url: "https://openrouter.ai/api/v1", model: "openai/gpt-4o-mini", keyUrl: "https://openrouter.ai/keys" },
  deepseek: { name: "DeepSeek", base_url: "https://api.deepseek.com/v1", model: "deepseek-chat", keyUrl: "https://platform.deepseek.com/api_keys" },
  groq: { name: "Groq", base_url: "https://api.groq.com/openai/v1", model: "llama-3.3-70b-versatile", keyUrl: "https://console.groq.com/keys" },
};

const PERMISSION_MODES: ToolPermissionMode[] = ["confirm", "auto_project", "read_only"];

const ensureArray = <T,>(value: unknown): T[] => Array.isArray(value) ? value as T[] : [];

function App() {
  const { t, locale, setLocale, language, localeTag } = useI18n();
  const formatSize = (bytes: number) => (bytes >= 1073741824 ? `${(bytes / 1073741824).toFixed(1)} ${t("unit.gb")}` : `${Math.round(bytes / 1048576)} ${t("unit.mb")}`);
  const formatBackupSize = (bytes: number) => {
    const value = bytes === 0 ? 0 : bytes < 1048576 ? Math.max(0.1, bytes / 1024) : bytes < 1073741824 ? bytes / 1048576 : bytes / 1073741824;
    const unit = bytes < 1048576 ? t("unit.kb") : bytes < 1073741824 ? t("unit.mb") : t("unit.gb");
    return `${new Intl.NumberFormat(localeTag, { maximumFractionDigits: 1, minimumFractionDigits: 1 }).format(value)} ${unit}`;
  };
  const formatBackupDate = (timestamp: number) => new Intl.DateTimeFormat(localeTag, { dateStyle: "medium", timeStyle: "short" }).format(new Date(timestamp));
  const backupErrorText = (reason: unknown) => {
    const kind = classifyBackupError(reason);
    if (kind === "passwordRequired") return t("backup.errorPasswordRequired");
    if (kind === "passwordOrDamaged") return t("backup.errorPasswordOrDamaged");
    if (kind === "invalidFile") return t("backup.errorInvalidFile");
    if (kind === "unsupported") return t("backup.errorUnsupported");
    if (kind === "destination") return t("backup.errorDestination");
    return `${t("backup.error")} ${String(reason)}`;
  };
  const backupPercent = (progress: BackupTransferProgress | null) => {
    if (!progress || progress.stage === "preparing" || progress.total_bytes <= 0) return 0;
    if (progress.stage === "finishing") return 100;
    return Math.max(0, Math.min(100, Math.round((progress.completed_bytes / progress.total_bytes) * 100)));
  };
  const offlinePackErrorText = (reason: unknown) => {
    const kind = classifyOfflinePackError(reason);
    if (kind === "invalid") return t("offlinePack.errorInvalid");
    if (kind === "unsupported") return t("offlinePack.errorUnsupported");
    if (kind === "integrity") return t("offlinePack.errorIntegrity");
    if (kind === "destination") return t("offlinePack.errorDestination");
    if (kind === "untracked") return t("offlinePack.errorUntracked");
    return `${t("offlinePack.error")} ${String(reason)}`;
  };
  const offlinePackPercent = (progress: OfflinePackProgress | null) => {
    if (!progress) return 0;
    if (progress.stage === "finishing" || progress.stage === "activating") return 100;
    if (progress.total_bytes <= 0) return 0;
    return Math.max(0, Math.min(100, Math.round((progress.completed_bytes / progress.total_bytes) * 100)));
  };
  const gibibytes = (bytes: number | null) => bytes === null ? t("common.unavailable") : `${(bytes / 1024 / 1024 / 1024).toFixed(1)} ${t("unit.gib")}`;
  const hardwareStatusLabel: Record<DataStatus, string> = {
    available: t("status.available"), partial: t("status.partial"), unavailable: t("status.unavailable"),
  };
  const gpuKindLabel = (kind: "integrated" | "discrete" | "software" | "unknown") => t(`hw.gpu${kind[0].toUpperCase()}${kind.slice(1)}`);
  const hardwareProfileLabel: Record<HardwareProfile, string> = {
    lite: t("profile.lite"), balanced: t("profile.balanced"), performance: t("profile.performance"), advanced: t("profile.advanced"),
  };
  const adviceBasisLabel: Record<HardwareProfileAdvice["basis"], string> = {
    measured: t("basis.measured"), partial: t("basis.partial"), insufficient: t("basis.insufficient"),
  };
  const engineLifecycleLabel = (status: EngineLifecycle) => t(`engines.lifecycle.${status}`);
  const taskStatusLabel = (status: string) => t(`tasks.status.${status}`);
  const taskHasSteps = (task: AgentTask) => {
    const plan = task.plan as { steps?: unknown } | null;
    return Array.isArray(plan?.steps) && plan.steps.length > 0;
  };
  const taskPendingDetail = (task: AgentTask) => {
    const checkpoint = [...task.checkpoints].reverse().find((item) => (item as { status?: string })?.status === "awaiting_confirmation") as { input?: { tool?: string; path?: string | null } } | undefined;
    return checkpoint?.input?.tool ? `${checkpoint.input.tool}${checkpoint.input.path ? ` · ${checkpoint.input.path}` : ""}` : "";
  };
  const comfyJobStatusLabel = (status: ComfyJob["status"]) => t(`comfyQueue.status.${status}`);
  const permissionModeLabel = (mode: ToolPermissionMode) => t(`permissions.mode.${mode}`);
  const permissionBadgeLabel = (permission: string) => permission === "allow"
    ? t("permissions.badge.allow")
    : permission === "deny" ? t("permissions.badge.deny") : t("permissions.badge.confirm");
  const [view, setView] = useState<View>("chat");
  const [theme, setTheme] = useState(() => localStorage.getItem("uaw-theme") ?? "dark");
  const [winterSeason, setWinterSeason] = useState(() => isWinterSeason());
  const [providers, setProviders] = useState<Provider[]>([]);
  const [conversations, setConversations] = useState<Conversation[]>([]);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [messages, setMessages] = useState<Message[]>([]);
  const [newMode, setNewMode] = useState<Mode>("local");
  const [providerId, setProviderId] = useState<number | null>(null);
  const [input, setInput] = useState("");
  const [attachments, setAttachments] = useState<Attachment[]>([]);
  const [streaming, setStreaming] = useState(false);
  const [streamingText, setStreamingText] = useState("");
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [globalGeneration, setGlobalGeneration] = useState<GenerationSettings>({ temperature: 0.7, max_tokens: 2048 });
  const [editModel, setEditModel] = useState("");
  const [editSystem, setEditSystem] = useState("");
  const [editTemperature, setEditTemperature] = useState(0.7);
  const [editMaxTokens, setEditMaxTokens] = useState(2048);
  const [providerForm, setProviderForm] = useState<ProviderForm>(emptyProvider("local"));
  const [modelsByProvider, setModelsByProvider] = useState<Record<number, string[]>>({});
  const [tools, setTools] = useState<ToolView[]>([]);
  const [permissionMode, setPermissionMode] = useState<ToolPermissionMode>("confirm");
  const [toolAudit, setToolAudit] = useState<ToolAudit[]>([]);
  const [toolName, setToolName] = useState("project.list");
  const [toolPath, setToolPath] = useState("");
  const [toolContent, setToolContent] = useState("");
  const [toolResult, setToolResult] = useState("");
  const [pendingTool, setPendingTool] = useState<ToolOutcome | null>(null);
  const [documents, setDocuments] = useState<DocumentInfo[]>([]);
  const [documentPath, setDocumentPath] = useState("report.docx");
  const [documentTitle, setDocumentTitle] = useState(() => t("docs.defaultTitle"));
  const [documentText, setDocumentText] = useState("");
  const [openedDocument, setOpenedDocument] = useState<DocumentContent | null>(null);
  const [documentHistory, setDocumentHistory] = useState<DocumentHistoryEntry[]>([]);
  const [projectEntries, setProjectEntries] = useState<ProjectEntry[]>([]);
  const [projectFolder, setProjectFolder] = useState("");
  const [projectBusy, setProjectBusy] = useState<string | null>(null);
  const [projectNote, setProjectNote] = useState<string | null>(null);
  const [projectError, setProjectError] = useState<string | null>(null);
  const [projectCreate, setProjectCreate] = useState<"folder" | null>(null);
  const [projectNewName, setProjectNewName] = useState("");
  const [projectEditor, setProjectEditor] = useState<ProjectEditor | null>(null);
  const [projectFileName, setProjectFileName] = useState("");
  const [projectContent, setProjectContent] = useState("");
  const [mcpServers, setMcpServers] = useState<McpServer[]>([]);
  const [mcpName, setMcpName] = useState("");
  const [mcpCommand, setMcpCommand] = useState("");
  const [mcpArgs, setMcpArgs] = useState("");
  const [mcpResult, setMcpResult] = useState("");
  const [tasks, setTasks] = useState<AgentTask[]>([]);
  const [taskGoal, setTaskGoal] = useState("");
  const [hardware, setHardware] = useState<HardwareReport | null>(null);
  const [hardwareAdvice, setHardwareAdvice] = useState<HardwareProfileAdvice | null>(null);
  const [selectedHardwareProfile, setSelectedHardwareProfile] = useState<HardwareProfile | null>(null);
  const [hardwareProfileChoice, setHardwareProfileChoice] = useState<HardwareProfile | "auto">("auto");
  const [setupPlan, setSetupPlan] = useState<SetupPlan | null>(null);
  const [setupProgress, setSetupProgress] = useState<SetupProgress | null>(null);
  const [setupHealth, setSetupHealth] = useState<SetupHealthCheck[]>([]);
  const [imageModelCatalog, setImageModelCatalog] = useState<ImageModelCatalogView | null>(null);
  const [imageModelProgress, setImageModelProgress] = useState<Record<string, ImageModelDownloadProgress>>({});
  const [imageModelBusy, setImageModelBusy] = useState<string | null>(null);
  const [imageModelCancelRequested, setImageModelCancelRequested] = useState(false);
  const [imagePrompt, setImagePrompt] = useState("");
  const [imageNegativePrompt, setImageNegativePrompt] = useState("");
  const [imageSize, setImageSize] = useState("512x512");
  const [imageSteps, setImageSteps] = useState("20");
  const [imageCfg, setImageCfg] = useState("7");
  const [imageSeed, setImageSeed] = useState(() => String(Date.now() % 1_000_000_000));
  const [hideSoftwareAdapters, setHideSoftwareAdapters] = useState(true);
  const [engines, setEngines] = useState<EngineStatus[]>([]);
  const [engineChecks, setEngineChecks] = useState<EngineCheck[]>([]);
  const [comfyRuntime, setComfyRuntime] = useState<EngineRuntimeStatus | null>(null);
  const [mediaCapability, setMediaCapability] = useState<MediaCapability | null>(null);
  const [mediaSource, setMediaSource] = useState("input.mp4");
  const [mediaDestination, setMediaDestination] = useState("output.mp3");
  const [mediaResult, setMediaResult] = useState("");
  const [comfyCapability, setComfyCapability] = useState<ComfyCapability | null>(null);
  const [comfyWorkflow, setComfyWorkflow] = useState('{"1":{"class_type":"UNETLoader","inputs":{}}}');
  const [comfyLabel, setComfyLabel] = useState("");
  const [comfyJobs, setComfyJobs] = useState<ComfyJob[]>([]);
  const [modelSource, setModelSource] = useState("input.glb");
  const [modelDestination, setModelDestination] = useState("output.stl");
  const [modelResult, setModelResult] = useState("");
  const [advanced, setAdvanced] = useState(() => localStorage.getItem("uaw-advanced") === "1");
  const [notificationsEnabled, setNotificationsEnabled] = useState(() => localStorage.getItem("uaw-notify-enabled") !== "0");
  const [notificationSound, setNotificationSound] = useState(() => localStorage.getItem("uaw-notify-sound") !== "0");
  const [highContrast, setHighContrast] = useState(() => localStorage.getItem("uaw-high-contrast") === "1");
  const [reduceTransparency, setReduceTransparency] = useState(() => localStorage.getItem("uaw-reduce-transparency") === "1");
  const [calmMotion, setCalmMotion] = useState(() => localStorage.getItem("uaw-calm-motion") === "1");
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [overlay, setOverlay] = useState<"support" | "about" | "help" | null>(null);
  const [queueOpen, setQueueOpen] = useState(false);
  const [wizardBusy, setWizardBusy] = useState<string | null>(null);
  const [wizardNote, setWizardNote] = useState<string | null>(null);
  const [ollamaMissing, setOllamaMissing] = useState(false);
  const [modelCatalog, setModelCatalog] = useState<OllamaModelCatalog | null>(null);
  const appLocalImageModels = useLocalModels("image");
  const [selectedLocalModel, setSelectedLocalModel] = useState<string | null>(null);
  const [modelPullProgress, setModelPullProgress] = useState<Record<string, OllamaModelPullProgress>>({});
  const [modelBusy, setModelBusy] = useState<string | null>(null);
  const [installProgress, setInstallProgress] = useState<InstallProgress | null>(null);
  const [componentCatalog, setComponentCatalog] = useState<ComponentSpec[]>([]);
  const [componentStates, setComponentStates] = useState<ComponentState[]>([]);
  const [catalogStatus, setCatalogStatus] = useState<CatalogStatus | null>(null);
  const [appUpdateStatus, setAppUpdateStatus] = useState<AppUpdateStatus | null>(null);
  const [appUpdateProgress, setAppUpdateProgress] = useState<AppUpdateProgress | null>(null);
  const [storageLocation, setStorageLocation] = useState<StorageLocationView | null>(null);
  const [storageMigrationPlan, setStorageMigrationPlan] = useState<StorageMigrationPlan | null>(null);
  const [storageMigrationJournal, setStorageMigrationJournal] = useState<StorageMigrationJournal | null>(null);
  const [storageMigrationProgress, setStorageMigrationProgress] = useState<StorageMigrationProgress | null>(null);
  const [storageMigrationRequest, setStorageMigrationRequest] = useState<string | null>(null);
  const [storageRollbackConfirm, setStorageRollbackConfirm] = useState(false);
  const [storageInventory, setStorageInventory] = useState<StorageInventory | null>(null);
  const [storageInventorySelection, setStorageInventorySelection] = useState<Record<string, boolean>>({});
  const [storageInventoryConfirm, setStorageInventoryConfirm] = useState(false);
  const [storageInventoryReport, setStorageInventoryReport] = useState<StorageCleanupReport | null>(null);
  const [componentChoice, setComponentChoice] = useState<Record<string, string>>({});
  const [componentBusy, setComponentBusy] = useState<string | null>(null);
  const [componentBusyAction, setComponentBusyAction] = useState<ComponentAction | null>(null);
  const [componentNotes, setComponentNotes] = useState<Record<string, string>>({});
  const [backups, setBackups] = useState<BackupSummary[]>([]);
  const [backupDialog, setBackupDialog] = useState<BackupTransferDialog | null>(null);
  const [backupDialogError, setBackupDialogError] = useState<string | null>(null);
  const [backupProgress, setBackupProgress] = useState<BackupTransferProgress | null>(null);
  const [backupCancelRequested, setBackupCancelRequested] = useState(false);
  const [offlinePackDialog, setOfflinePackDialog] = useState<OfflinePackDialog | null>(null);
  const [offlinePackError, setOfflinePackError] = useState<string | null>(null);
  const [offlinePackProgress, setOfflinePackProgress] = useState<OfflinePackProgress | null>(null);
  const [offlinePackCancelRequested, setOfflinePackCancelRequested] = useState(false);
  const [distributionCheck, setDistributionCheck] = useState<DistributionVerification | null>(null);
  const [cloudPreset, setCloudPreset] = useState("openai");
  const [cloudKey, setCloudKey] = useState("");
  const [cloudModel, setCloudModel] = useState("");
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [splashPhase, setSplashPhase] = useState<SplashPhase>("visible");
  const selectedIdRef = useRef<number | null>(null);
  const backupOperationRef = useRef<string | null>(null);
  const offlinePackOperationRef = useRef<string | null>(null);
  const imageModelOperationRef = useRef<string | null>(null);
  const tasksRef = useRef<AgentTask[]>([]);
  const toastIdRef = useRef(0);
  const tRef = useRef(t);
  const overlayRef = useRef<HTMLDivElement>(null);
  const backupDialogRef = useRef<HTMLDivElement>(null);
  const offlinePackDialogRef = useRef<HTMLDivElement>(null);
  const queueAnchorRef = useRef<HTMLDivElement>(null);
  const queueTriggerRef = useRef<HTMLButtonElement>(null);

  const active = useMemo(() => conversations.find((item) => item.id === selectedId) ?? null, [conversations, selectedId]);
  const modeProviders = useMemo(() => providers.filter((item) => item.enabled && item.mode === newMode), [providers, newMode]);
  const hasEnabledProvider = useMemo(() => providers.some((item) => item.enabled), [providers]);
  const closeOverlay = useCallback(() => setOverlay(null), []);

  useDialogFocus(overlay === "support" || overlay === "about", closeOverlay, overlayRef);
  useDialogFocus(backupDialog !== null, closeBackupDialog, backupDialogRef);
  useDialogFocus(offlinePackDialog !== null, closeOfflinePackDialog, offlinePackDialogRef);

  useEffect(() => {
    tRef.current = t;
  }, [t]);

  useEffect(() => {
    localStorage.setItem("uaw-notify-enabled", notificationsEnabled ? "1" : "0");
    localStorage.setItem("uaw-notify-sound", notificationSound ? "1" : "0");
  }, [notificationsEnabled, notificationSound]);

  useEffect(() => {
    const root = document.documentElement;
    root.dataset.contrast = highContrast ? "high" : "normal";
    root.dataset.transparency = reduceTransparency ? "off" : "on";
    root.dataset.motion = calmMotion ? "reduced" : "full";
    localStorage.setItem("uaw-high-contrast", highContrast ? "1" : "0");
    localStorage.setItem("uaw-reduce-transparency", reduceTransparency ? "1" : "0");
    localStorage.setItem("uaw-calm-motion", calmMotion ? "1" : "0");
  }, [highContrast, reduceTransparency, calmMotion]);

  useEffect(() => {
    if (!queueOpen) return;
    const closeOutside = (event: PointerEvent) => {
      if (!queueAnchorRef.current?.contains(event.target as Node)) setQueueOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setQueueOpen(false);
      queueTriggerRef.current?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeOnEscape);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape);
    };
  }, [queueOpen]);

  const notify = useCallback((tone: NotificationTone, title: string, message?: string) => {
    if (localStorage.getItem("uaw-notify-enabled") === "0") return;
    const id = ++toastIdRef.current;
    setToasts((current) => [...current.slice(-3), { id, tone, title, message }]);
    if (localStorage.getItem("uaw-notify-sound") !== "0") playNotificationSound(tone);
    window.setTimeout(() => {
      setToasts((current) => current.filter((toast) => toast.id !== id));
    }, 6500);
  }, []);

  const dismissToast = useCallback((id: number) => {
    setToasts((current) => current.filter((toast) => toast.id !== id));
  }, []);

  const applyTasks = useCallback((next: AgentTask[], notifyChanges = true) => {
    const previous = new Map(tasksRef.current.map((task) => [task.id, task]));
    if (notifyChanges && tasksRef.current.length > 0) {
      next.forEach((task) => {
        const before = previous.get(task.id);
        if (!before || before.status === task.status) return;
        if (task.status === "completed") notify("success", tRef.current("notify.taskCompleteTitle"), task.goal);
        else if (task.status === "failed") notify("error", tRef.current("notify.taskFailedTitle"), task.error ?? task.goal);
        else if (task.status === "awaiting_confirmation") notify("attention", tRef.current("notify.taskAttentionTitle"), task.goal);
      });
    }
    tasksRef.current = next;
    setTasks(next);
  }, [notify]);

  useEffect(() => {
    localStorage.setItem("uaw-advanced", advanced ? "1" : "0");
  }, [advanced]);

  useEffect(() => {
    selectedIdRef.current = selectedId;
    setStreamingText("");
  }, [selectedId]);

  useEffect(() => {
    void invoke<DocumentInfo[]>("p3_list_documents").then((items) => setDocuments(ensureArray<DocumentInfo>(items))).catch(() => undefined);
    void invoke<McpServer[]>("p2_list_mcp").then((items) => setMcpServers(ensureArray<McpServer>(items))).catch(() => undefined);
    void invoke<AgentTask[]>("p2_list_tasks").then((items) => applyTasks(ensureArray<AgentTask>(items), false)).catch(() => undefined);
    void invoke<EngineStatus[]>("p4_engines").then((items) => setEngines(ensureArray<EngineStatus>(items))).catch(() => undefined);
    void invoke<MediaCapability>("p4_media_capability").then(setMediaCapability).catch(() => undefined);
    void invoke<ComfyCapability>("p5_comfy_capability").then(setComfyCapability).catch(() => undefined);
    void invoke<ComfyJob[]>("p5_comfy_jobs", { limit: 30 }).then((items) => setComfyJobs(ensureArray<ComfyJob>(items))).catch(() => undefined);
    void invoke<EngineRuntimeStatus>("p4_comfy_engine_status").then(setComfyRuntime).catch(() => undefined);
    void invoke<ComponentSpec[]>("p5_components_catalog").then((items) => setComponentCatalog(ensureArray<ComponentSpec>(items))).catch(() => undefined);
    void invoke<ComponentState[]>("p5_component_states").then((items) => setComponentStates(Array.isArray(items) ? items : [])).catch(() => undefined);
    void invoke<CatalogStatus>("p5_catalog_status").then(setCatalogStatus).catch(() => undefined);
    void invoke<AppUpdateStatus>("p10_app_update_status").then(setAppUpdateStatus).catch(() => undefined);
  }, [applyTasks]);

  useEffect(() => {
    const refresh = () => {
      void invoke<AgentTask[]>("p2_list_tasks").then((items) => applyTasks(ensureArray<AgentTask>(items))).catch(() => undefined);
      void invoke<ComfyJob[]>("p5_comfy_jobs", { limit: 30 }).then((items) => setComfyJobs(ensureArray<ComfyJob>(items))).catch(() => undefined);
      void invoke<EngineRuntimeStatus>("p4_comfy_engine_status").then((status) => {
        setComfyRuntime(status);
        void invoke<ComfyCapability>("p5_comfy_capability").then(setComfyCapability).catch(() => undefined);
      }).catch(() => undefined);
    };
    let timer: number | undefined;
    const tick = () => {
      if (!document.hidden) refresh();
      timer = window.setTimeout(tick, 3000);
    };
    const onVisibility = () => {
      if (document.hidden) return;
      if (timer !== undefined) window.clearTimeout(timer);
      refresh();
      timer = window.setTimeout(tick, 3000);
    };
    timer = window.setTimeout(tick, 3000);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      if (timer !== undefined) window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [applyTasks]);

  useEffect(() => {
    if (view !== "setup" || splashPhase === "visible") return;
    void refreshEngineState(true);
  }, [view, splashPhase]);

  useEffect(() => {
    if (view !== "documents") return;
    void loadProjectEntries(projectFolder);
    // Refresh when the section is opened; navigation loads folders explicitly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view]);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("uaw-theme", theme);
  }, [theme]);

  useEffect(() => {
    const updateSeason = () => setWinterSeason(isWinterSeason());
    updateSeason();
    const timer = window.setInterval(updateSeason, 60_000);
    window.addEventListener("focus", updateSeason);
    document.addEventListener("visibilitychange", updateSeason);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", updateSeason);
      document.removeEventListener("visibilitychange", updateSeason);
    };
  }, []);

  useEffect(() => {
    document.documentElement.dataset.season = winterSeason ? "winter" : "none";
  }, [winterSeason]);

  useEffect(() => {
    let disposed = false;
    let leaveTimer = 0;
    let minimumTimer = 0;
    const minimum = new Promise<void>((resolve) => {
      minimumTimer = window.setTimeout(resolve, 1500);
    });
    void Promise.all([bootstrap(), minimum]).finally(() => {
      if (disposed) return;
      setSplashPhase("leaving");
      leaveTimer = window.setTimeout(() => setSplashPhase("hidden"), 340);
    });
    let unlistenDelta: (() => void) | undefined;
    let unlistenError: (() => void) | undefined;
    let unlistenInstall: (() => void) | undefined;
    let unlistenModelPull: (() => void) | undefined;
    let unlistenUpdate: (() => void) | undefined;
    let unlistenAppUpdate: (() => void) | undefined;
    let unlistenSetup: (() => void) | undefined;
    let unlistenImageModel: (() => void) | undefined;
    void listen<{ conversation_id: number; delta: string }>("uaw://chat-delta", (event) => {
      if (event.payload.conversation_id === selectedIdRef.current) {
        setStreamingText((current) => current + event.payload.delta);
      }
    }).then((fn) => { unlistenDelta = fn; });
    void listen<{ conversation_id: number; error: string }>("uaw://chat-error", (event) => {
      if (event.payload.conversation_id === selectedIdRef.current) {
        setError(event.payload.error);
      }
    }).then((fn) => { unlistenError = fn; });
    void listen<InstallProgress>("uaw://install-progress", (event) => {
      setInstallProgress(event.payload);
    }).then((fn) => { unlistenInstall = fn; });
    void listen<OllamaModelPullProgress>("uaw://model-pull-progress", (event) => {
      setModelPullProgress((current) => ({ ...current, [event.payload.model]: event.payload }));
    }).then((fn) => { unlistenModelPull = fn; });
    void listen<SetupProgress>("uaw://setup-progress", (event) => {
      setSetupProgress(event.payload);
    }).then((fn) => { unlistenSetup = fn; });
    void listen<ImageModelDownloadProgress>("uaw://image-model-progress", (event) => {
      setImageModelProgress((current) => ({ ...current, [event.payload.model_id]: event.payload }));
    }).then((fn) => { unlistenImageModel = fn; });
    void listen<{ components?: string; updates?: CatalogUpdate[] }>("uaw://update-available", (event) => {
      notify(
        "update",
        tRef.current("updates.availableTitle"),
        tRef.current("updates.availableText", { components: event.payload.components ?? "" }),
      );
      void invoke<CatalogStatus>("p5_catalog_status").then(setCatalogStatus).catch(() => undefined);
      void invoke<ComponentSpec[]>("p5_components_catalog").then((items) => setComponentCatalog(ensureArray<ComponentSpec>(items))).catch(() => undefined);
      void invoke<ComponentState[]>("p5_component_states").then((items) => setComponentStates(Array.isArray(items) ? items : [])).catch(() => undefined);
    }).then((fn) => { unlistenUpdate = fn; });
    void listen<AppUpdateProgress>("uaw://app-update-progress", (event) => {
      setAppUpdateProgress(event.payload);
    }).then((fn) => { unlistenAppUpdate = fn; });
    return () => {
      disposed = true;
      window.clearTimeout(minimumTimer);
      window.clearTimeout(leaveTimer);
      unlistenDelta?.(); unlistenError?.(); unlistenInstall?.(); unlistenModelPull?.(); unlistenUpdate?.(); unlistenAppUpdate?.(); unlistenSetup?.(); unlistenImageModel?.();
    };
  }, [notify]);

  useEffect(() => {
    if (splashPhase !== "hidden") return;
    void refreshModelCatalog().catch(() => undefined);
  }, [splashPhase]);

  useEffect(() => {
    if (splashPhase !== "hidden") return;
    let cancelled = false;
    void invoke<BackupNotice | null>("backup_take_notice").then((notice) => {
      if (!notice || cancelled) return;
      if (notice.ok) notify("success", t("backup.noticeRestoredTitle"), t("backup.noticeRestoredText"));
      else notify("error", t("backup.noticeFailedTitle"), t("backup.noticeFailedText"));
    }).catch(() => undefined);
    return () => { cancelled = true; };
  }, [splashPhase, notify]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<BackupTransferProgress>("uaw://backup-transfer-progress", (event) => {
      if (!disposed && event.payload.operation_id === backupOperationRef.current) {
        setBackupProgress(event.payload);
      }
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<OfflinePackProgress>("uaw://offline-pack-progress", (event) => {
      if (!disposed && event.payload.operation_id === offlinePackOperationRef.current) {
        setOfflinePackProgress(event.payload);
      }
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!backupDialog) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && backupOperationRef.current === null) {
        setBackupDialog(null);
        setBackupDialogError(null);
        setBackupProgress(null);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [backupDialog]);

  useEffect(() => {
    if (!offlinePackDialog) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && offlinePackOperationRef.current === null) {
        setOfflinePackDialog(null);
        setOfflinePackError(null);
        setOfflinePackProgress(null);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [offlinePackDialog]);

  useEffect(() => {
    if (view === "settings") {
      void refreshBackups();
      void invoke<CatalogStatus>("p5_catalog_status").then(setCatalogStatus).catch(() => undefined);
      void invoke<StorageLocationView>("storage_location_view").then(setStorageLocation).catch(() => setStorageLocation(null));
      void invoke<StorageMigrationJournal | null>("storage_migration_status").then((journal) => { if (journal) setStorageMigrationJournal(journal); }).catch(() => undefined);
    }
    if (view === "setup") {
      void refreshSetupCenter();
    }
    // Refresh only when the settings page opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<StorageMigrationProgress>("uaw://storage-migration-progress", (event) => {
      if (!disposed) setStorageMigrationProgress(event.payload);
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch(() => undefined);
    return () => { disposed = true; unlisten?.(); };
  }, []);

  useEffect(() => {
    if (!active) return;
    setEditModel(active.model);
    setEditSystem(active.system_prompt);
    setEditTemperature(active.temperature);
    setEditMaxTokens(active.max_tokens);
  }, [active?.id, active?.model, active?.system_prompt, active?.temperature, active?.max_tokens]);

  async function bootstrap() {
    try {
      const [providerItems, conversationItems, generation, toolItems, auditItems, storedPermissionMode] = await Promise.all([
        invoke<Provider[]>("p1_list_providers"),
        invoke<Conversation[]>("p1_list_conversations"),
        invoke<GenerationSettings>("p1_generation_settings"),
        invoke<ToolView[]>("p2_list_tools"),
        invoke<ToolAudit[]>("p2_tool_history"),
        invoke<ToolPermissionMode>("p2_permission_mode"),
      ]);
      const providerList = ensureArray<Provider>(providerItems);
      const conversationList = ensureArray<Conversation>(conversationItems);
      const toolList = ensureArray<ToolView>(toolItems);
      const audit = ensureArray<ToolAudit>(auditItems);
      setProviders(providerList);
      setConversations(conversationList);
      setGlobalGeneration(generation);
      setTools(toolList);
      setToolAudit(audit);
      setPermissionMode(storedPermissionMode);
      const firstLocal = providerList.find((item) => item.enabled && item.mode === "local");
      const firstAny = providerList.find((item) => item.enabled);
      if (firstLocal) { setProviderId(firstLocal.id); setNewMode("local"); }
      else if (firstAny) { setProviderId(firstAny.id); setNewMode(firstAny.mode); }
      if (conversationList.length > 0) await selectConversation(conversationList[0].id);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function refreshBackups(reportError = true) {
    try {
      setBackups(ensureArray<BackupSummary>(await invoke("backup_list")));
    } catch (reason) {
      if (reportError) setError(String(reason));
    }
  }

  async function openOfflinePackExport() {
    if (busyAction !== null || offlinePackOperationRef.current !== null) return;
    setError(null);
    setNotice(null);
    setOfflinePackError(null);
    setOfflinePackProgress(null);
    setOfflinePackCancelRequested(false);
    setBusyAction("offline-pack-scan");
    try {
      const candidates = ensureArray<OfflinePackCandidate>(await invoke("offline_pack_candidates"));
      setOfflinePackDialog({
        kind: "export",
        candidates,
        selected: candidates.map((item) => item.id),
      });
    } catch (reason) {
      setError(offlinePackErrorText(reason));
    } finally {
      setBusyAction(null);
    }
  }

  async function chooseOfflinePackImport() {
    if (busyAction !== null || offlinePackOperationRef.current !== null) return;
    setError(null);
    setNotice(null);
    setOfflinePackError(null);
    setOfflinePackProgress(null);
    setBusyAction("offline-pack-preview");
    try {
      const selected = await open({
        title: t("offlinePack.importTitle"),
        multiple: false,
        directory: false,
        filters: [{ name: t("offlinePack.fileFilter"), extensions: ["uawpack"] }],
      });
      if (typeof selected !== "string") return;
      const preview = await invoke<OfflinePackPreview>("offline_pack_preview", { source: selected });
      const fileName = selected.split(/[\\/]/).pop() ?? selected;
      setOfflinePackDialog({ kind: "import", source: selected, file_name: fileName, preview });
    } catch (reason) {
      setError(offlinePackErrorText(reason));
    } finally {
      setBusyAction(null);
    }
  }

  async function verifyOfflineDistribution() {
    if (busyAction !== null) return;
    setError(null); setNotice(null); setDistributionCheck(null);
    try {
      const selected = await open({ title: t("offlinePack.verifyTitle"), multiple: false, directory: true });
      if (typeof selected !== "string") return;
      setBusyAction("distribution-verify");
      const result = await invoke<DistributionVerification>("p10_verify_distribution", { directory: selected });
      setDistributionCheck(result);
      setNotice(t("offlinePack.verified", { version: result.manifest.app_version, count: result.verified_files }));
      notify("success", t("offlinePack.verifiedTitle"), result.manifest.profile);
    } catch (reason) {
      setError(`${t("offlinePack.verifyFailed")} ${String(reason)}`);
      notify("error", t("offlinePack.verifyFailedTitle"), String(reason));
    } finally { setBusyAction(null); }
  }

  function closeOfflinePackDialog() {
    if (offlinePackOperationRef.current !== null) return;
    setOfflinePackDialog(null);
    setOfflinePackError(null);
    setOfflinePackProgress(null);
    setOfflinePackCancelRequested(false);
  }

  async function cancelOfflinePackOperation() {
    const operationId = offlinePackOperationRef.current;
    if (!operationId || offlinePackCancelRequested) return;
    setOfflinePackCancelRequested(true);
    try {
      const accepted = await invoke<boolean>("offline_pack_cancel", { operationId });
      if (!accepted) setOfflinePackCancelRequested(false);
    } catch {
      setOfflinePackCancelRequested(false);
    }
  }

  async function submitOfflinePackDialog() {
    const dialog = offlinePackDialog;
    if (!dialog || offlinePackOperationRef.current !== null) return;
    setOfflinePackError(null);

    if (dialog.kind === "export") {
      if (dialog.selected.length === 0) {
        setOfflinePackError(t("offlinePack.selectRequired"));
        return;
      }
      let destination: string | null;
      try {
        const stamp = new Date().toISOString().slice(0, 10);
        destination = await save({
          title: t("offlinePack.exportTitle"),
          defaultPath: `uaw-components-${stamp}.uawpack`,
          filters: [{ name: t("offlinePack.fileFilter"), extensions: ["uawpack"] }],
        });
      } catch (reason) {
        setOfflinePackError(String(reason));
        return;
      }
      if (!destination) return;

      const operationId = createOfflinePackOperationId();
      offlinePackOperationRef.current = operationId;
      setBusyAction("offline-pack-export");
      setOfflinePackCancelRequested(false);
      setOfflinePackProgress({
        operation_id: operationId,
        stage: "scanning",
        completed_bytes: 0,
        total_bytes: 0,
        component_id: null,
      });
      try {
        const result = await invoke<OfflinePackExportResult>("offline_pack_export", {
          componentIds: dialog.selected,
          destination,
          operationId,
        });
        setOfflinePackDialog(null);
        setOfflinePackProgress(null);
        const text = t("offlinePack.exportedText", { file: result.file_name, size: formatBackupSize(result.size_bytes) });
        setNotice(text);
        notify("success", t("offlinePack.exportedTitle"), result.file_name);
      } catch (reason) {
        if (classifyOfflinePackError(reason) === "cancelled") {
          setOfflinePackDialog(null);
          setOfflinePackProgress(null);
          setNotice(t("offlinePack.cancelledText"));
        } else {
          setOfflinePackError(offlinePackErrorText(reason));
        }
      } finally {
        offlinePackOperationRef.current = null;
        setBusyAction(null);
        setOfflinePackCancelRequested(false);
      }
      return;
    }

    const operationId = createOfflinePackOperationId();
    offlinePackOperationRef.current = operationId;
    setBusyAction("offline-pack-install");
    setOfflinePackCancelRequested(false);
    setOfflinePackProgress({
      operation_id: operationId,
      stage: "extracting",
      completed_bytes: 0,
      total_bytes: dialog.preview.unpacked_size_bytes,
      component_id: null,
    });
    try {
      const result = await invoke<OfflinePackInstallResult>("offline_pack_install", {
        source: dialog.source,
        operationId,
      });
      setOfflinePackDialog(null);
      setOfflinePackProgress(null);
      await refreshEngineState(false, true);
      try {
        const states = await invoke<ComponentState[]>("p5_component_states");
        setComponentStates(ensureArray<ComponentState>(states));
      } catch {
        // The installed component state will refresh on the next page update.
      }
      const text = t("offlinePack.installedText", { count: result.components.length });
      setNotice(text);
      notify("success", t("offlinePack.installedTitle"), text);
    } catch (reason) {
      if (classifyOfflinePackError(reason) === "cancelled") {
        setOfflinePackDialog(null);
        setOfflinePackProgress(null);
        setNotice(t("offlinePack.cancelledText"));
      } else {
        setOfflinePackError(offlinePackErrorText(reason));
        await refreshEngineState(false, false);
      }
    } finally {
      offlinePackOperationRef.current = null;
      setBusyAction(null);
      setOfflinePackCancelRequested(false);
    }
  }

  function openExportDialog(backup: BackupSummary) {
    if (busyAction !== null || !backup.valid) return;
    setBackupDialogError(null);
    setBackupProgress(null);
    setBackupCancelRequested(false);
    setBackupDialog({ kind: "export", backup, protect: false, password: "", confirmation: "" });
  }

  async function chooseImportBackup() {
    if (busyAction !== null) return;
    setError(null);
    setNotice(null);
    setBackupDialogError(null);
    setBackupProgress(null);
    setBusyAction("backup-preview");
    try {
      const selected = await open({
        title: t("backup.importTitle"),
        multiple: false,
        directory: false,
        filters: [{ name: t("backup.fileFilter"), extensions: ["uawbackup"] }],
      });
      if (typeof selected !== "string") return;
      const preview = await invoke<BackupImportPreview>("backup_preview_import", { source: selected });
      const fileName = selected.split(/[\\/]/).pop() ?? selected;
      setBackupDialog({ kind: "import", source: selected, file_name: fileName, preview, password: "" });
    } catch (reason) {
      setError(backupErrorText(reason));
    } finally {
      setBusyAction(null);
    }
  }

  function closeBackupDialog() {
    if (backupOperationRef.current !== null) return;
    setBackupDialog(null);
    setBackupDialogError(null);
    setBackupProgress(null);
    setBackupCancelRequested(false);
  }

  async function submitBackupDialog() {
    const dialog = backupDialog;
    if (!dialog || backupOperationRef.current !== null) return;
    setBackupDialogError(null);

    if (dialog.kind === "export") {
      if (dialog.protect && dialog.password.length === 0) {
        setBackupDialogError(t("backup.passwordRequired"));
        return;
      }
      if (dialog.protect && dialog.password !== dialog.confirmation) {
        setBackupDialogError(t("backup.passwordMismatch"));
        return;
      }
      let destination: string | null;
      try {
        const stamp = new Date().toISOString().slice(0, 10);
        destination = await save({
          title: t("backup.exportTitle"),
          defaultPath: `uaw-backup-${stamp}.uawbackup`,
          filters: [{ name: t("backup.fileFilter"), extensions: ["uawbackup"] }],
        });
      } catch (reason) {
        setBackupDialogError(String(reason));
        return;
      }
      if (!destination) return;

      const operationId = createBackupOperationId();
      backupOperationRef.current = operationId;
      setBusyAction("backup-export");
      setBackupCancelRequested(false);
      setBackupProgress({
        operation_id: operationId,
        stage: "preparing",
        completed_bytes: 0,
        total_bytes: dialog.backup.size_bytes,
      });
      try {
        const result = await invoke<BackupExportResult>("backup_export", {
          backupId: dialog.backup.id,
          destination,
          password: dialog.protect ? dialog.password : null,
          operationId,
        });
        await refreshBackups(false);
        setBackupDialog(null);
        setBackupProgress(null);
        setNotice(t("backup.exportedText", { file: result.file_name }));
        notify("success", t("backup.exportedTitle"));
      } catch (reason) {
        if (classifyBackupError(reason) === "cancelled") {
          setBackupDialog(null);
          setBackupProgress(null);
          setNotice(t("backup.cancelledText"));
        } else {
          setBackupDialogError(backupErrorText(reason));
        }
      } finally {
        backupOperationRef.current = null;
        setBusyAction(null);
        setBackupCancelRequested(false);
      }
      return;
    }

    if (dialog.preview.encrypted && dialog.password.length === 0) {
      setBackupDialogError(t("backup.passwordRequired"));
      return;
    }
    const operationId = createBackupOperationId();
    backupOperationRef.current = operationId;
    setBusyAction("backup-import");
    setBackupCancelRequested(false);
    setBackupProgress({
      operation_id: operationId,
      stage: "preparing",
      completed_bytes: 0,
      total_bytes: dialog.preview.size_bytes,
    });
    try {
      await invoke<BackupSummary>("backup_import", {
        source: dialog.source,
        password: dialog.preview.encrypted ? dialog.password : null,
        operationId,
      });
      await refreshBackups(false);
      setBackupDialog(null);
      setBackupProgress(null);
      setNotice(t("backup.importedText"));
      notify("success", t("backup.importedTitle"));
    } catch (reason) {
      if (classifyBackupError(reason) === "cancelled") {
        setBackupDialog(null);
        setBackupProgress(null);
        setNotice(t("backup.cancelledText"));
      } else {
        setBackupDialogError(backupErrorText(reason));
      }
    } finally {
      backupOperationRef.current = null;
      setBusyAction(null);
      setBackupCancelRequested(false);
    }
  }

  async function cancelBackupTransfer() {
    const operationId = backupOperationRef.current;
    if (!operationId || backupCancelRequested) return;
    setBackupCancelRequested(true);
    try {
      const accepted = await invoke<boolean>("backup_transfer_cancel", { operationId });
      if (!accepted) setBackupCancelRequested(false);
    } catch {
      setBackupCancelRequested(false);
    }
  }

  async function createBackup() {
    setBusyAction("backup-create");
    setError(null);
    setNotice(null);
    try {
      await invoke<BackupSummary>("backup_create");
      await refreshBackups(false);
      setNotice(t("backup.createdText"));
      notify("success", t("backup.createdTitle"));
    } catch (reason) {
      setError(`${t("backup.error")} ${String(reason)}`);
    } finally {
      setBusyAction(null);
    }
  }

  async function restoreBackup(backup: BackupSummary) {
    if (!backup.valid) return;
    if (!window.confirm(t("backup.confirmRestore", { date: formatBackupDate(backup.created_at_unix_ms) }))) return;
    setBusyAction(`backup-restore:${backup.id}`);
    setError(null);
    setNotice(null);
    try {
      await invoke("backup_stage_restore", { backupId: backup.id });
      setBusyAction("backup-restart");
      setNotice(t("backup.stagedText"));
      notify("attention", t("backup.stagedTitle"));
      window.setTimeout(() => {
        void invoke("backup_restart").catch((reason) => {
          setBusyAction(null);
          setNotice(null);
          setError(`${t("backup.restartFailed")} ${String(reason)}`);
        });
      }, 900);
    } catch (reason) {
      setBusyAction(null);
      setError(`${t("backup.error")} ${String(reason)}`);
    }
  }

  async function refreshProviders() {
    const list = await invoke<Provider[]>("p1_list_providers");
    setProviders(list);
    return list;
  }

  async function refreshConversations() {
    const list = await invoke<Conversation[]>("p1_list_conversations");
    setConversations(list);
    return list;
  }

  async function selectConversation(id: number) {
    setSelectedId(id);
    setView("chat");
    setStreamingText("");
    setAttachments([]);
    setError(null);
    try {
      setMessages(ensureArray<Message>(await invoke("p1_messages", { conversationId: id })));
    } catch (reason) { setError(String(reason)); }
  }

  async function createConversation(): Promise<Conversation | null> {
    setError(null);
    const chosen = providers.find((item) => item.id === providerId && item.enabled && item.mode === newMode)
      ?? providers.find((item) => item.enabled && item.mode === newMode);
    if (!chosen) {
      setError(t("msg.noProviderForMode", { mode: newMode === "local" ? "Local" : "Cloud" }));
      setView("providers");
      setProviderForm(emptyProvider(newMode));
      return null;
    }
    setBusyAction("create");
    try {
      const created = await invoke<Conversation>("p1_create_conversation", {
        input: {
          title: t("view.newDialog"), mode: newMode, provider_id: chosen.id, model: chosen.default_model,
          system_prompt: "", temperature: globalGeneration.temperature, max_tokens: globalGeneration.max_tokens,
        },
      });
      await refreshConversations();
      setSelectedId(created.id);
      setMessages([]);
      setView("chat");
      setProviderId(chosen.id);
      return created;
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
    return null;
  }

  async function deleteConversation(id: number) {
    if (!window.confirm(t("sidebar.deleteDialog"))) return;
    try {
      await invoke("p1_delete_conversation", { id });
      const list = await refreshConversations();
      if (selectedId === id) {
        if (list.length > 0) await selectConversation(list[0].id);
        else { setSelectedId(null); setMessages([]); }
      }
    } catch (reason) { setError(String(reason)); }
  }

  async function saveConversationSettings() {
    if (!active) return;
    setBusyAction("save-conversation");
    try {
      const updated = await invoke<Conversation>("p1_update_conversation", {
        id: active.id,
        input: {
          title: active.title, mode: active.mode, provider_id: active.provider_id, model: editModel,
          system_prompt: editSystem, temperature: editTemperature, max_tokens: editMaxTokens,
        },
      });
      setConversations((items) => items.map((item) => item.id === updated.id ? updated : item));
      setNotice(t("msg.dialogParamsSaved"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function attachFiles(files: FileList | null) {
    if (!files) return;
    setError(null);
    const next = [...attachments];
    for (const file of Array.from(files)) {
      const extension = file.name.split(".").pop()?.toLowerCase() ?? "";
      if (!TEXT_EXTENSIONS.has(extension)) {
        setError(t("msg.fileUnsupported", { file: file.name }));
        continue;
      }
      if (file.size > 250_000) { setError(t("msg.fileTooLarge", { file: file.name })); continue; }
      if (next.length >= 8) { setError(t("msg.maxFiles")); break; }
      next.push({ name: file.name, text: await file.text() });
    }
    setAttachments(next);
  }

  async function sendMessage() {
    const text = input.trim();
    if ((!text && attachments.length === 0) || streaming) return;
    let conversation = active;
    if (!conversation) {
      conversation = await createConversation();
      if (!conversation) return;
      setSelectedId(conversation.id);
      selectedIdRef.current = conversation.id;
    }
    setStreaming(true);
    setStreamingText("");
    setError(null);
    setNotice(null);
    try {
      await invoke("p1_send_message", {
        input: { conversation_id: conversation.id, content: text, attachments },
      });
      setInput("");
      setAttachments([]);
      setMessages(ensureArray<Message>(await invoke("p1_messages", { conversationId: conversation.id })));
      await refreshConversations();
      if (document.hidden || !document.hasFocus()) {
        notify("success", t("notify.generationCompleteTitle"), conversation.model);
      }
    } catch (reason) {
      setError(String(reason));
      notify("error", t("notify.chatErrorTitle"), String(reason));
      try { setMessages(ensureArray<Message>(await invoke("p1_messages", { conversationId: conversation.id }))); } catch { /* shown above */ }
    } finally { setStreaming(false); setStreamingText(""); }
  }

  async function cancelGeneration() {
    if (!active) return;
    await invoke("p1_cancel", { conversationId: active.id });
  }

  function startEditProvider(provider?: Provider) {
    if (provider) {
      setProviderForm({ id: provider.id, name: provider.name, mode: provider.mode, kind: provider.kind,
        base_url: provider.base_url, default_model: provider.default_model, api_key: "", enabled: provider.enabled });
    } else { setProviderForm(emptyProvider(newMode)); }
  }

  async function saveProvider() {
    setError(null); setBusyAction("save-provider");
    try {
      const chosen = await invoke<Provider>("p1_save_provider", {
        input: {
          id: providerForm.id ?? null, name: providerForm.name, mode: providerForm.mode, kind: providerForm.kind,
          base_url: providerForm.base_url, default_model: providerForm.default_model,
          api_key: providerForm.api_key || null, enabled: providerForm.enabled,
        },
      });
      await refreshProviders();
      setNewMode(chosen.mode); setProviderId(chosen.id);
      setProviderForm(emptyProvider(providerForm.mode));
      setNotice(t("msg.providerSaved"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function testProvider(id: number) {
    setBusyAction(`test-${id}`); setError(null);
    try { setNotice(await invoke<string>("p1_test_provider", { id })); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function loadModels(id: number) {
    setBusyAction(`models-${id}`); setError(null);
    try {
      const models = await invoke<string[]>("p1_available_models", { id });
      setModelsByProvider((current) => ({ ...current, [id]: models }));
      setNotice(models.length ? t("msg.modelsLoaded", { count: models.length }) : t("msg.noModels"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function deleteProvider(id: number) {
    if (!window.confirm(t("msg.deleteProvider"))) return;
    try { await invoke("p1_delete_provider", { id }); await refreshProviders(); }
    catch (reason) { setError(String(reason)); }
  }

  async function saveGenerationSettings() {
    try {
      const saved = await invoke<GenerationSettings>("p1_save_generation_settings", { settings: globalGeneration });
      setGlobalGeneration(saved); setNotice(t("msg.generationSaved"));
    } catch (reason) { setError(String(reason)); }
  }

  async function persistResponseStyle(value: number): Promise<boolean> {
    const normalized = Math.round(Math.max(0, Math.min(2, value)) * 10) / 10;
    const conversation = active;
    setBusyAction("response-style"); setError(null);
    try {
      if (conversation) {
        const conversationId = conversation.id;
        const updated = await invoke<Conversation>("p1_update_conversation", {
          id: conversationId,
          input: {
            title: conversation.title, mode: conversation.mode, provider_id: conversation.provider_id, model: conversation.model,
            system_prompt: conversation.system_prompt, temperature: normalized, max_tokens: conversation.max_tokens,
          },
        });
        setConversations((items) => items.map((item) => item.id === updated.id ? updated : item));
        if (selectedIdRef.current === conversationId) setEditTemperature(normalized);
      } else {
        const saved = await invoke<GenerationSettings>("p1_save_generation_settings", {
          settings: { max_tokens: globalGeneration.max_tokens, temperature: normalized },
        });
        setGlobalGeneration(saved);
      }
      return true;
    } catch (reason) {
      setError(String(reason));
      if (conversation) {
        if (selectedIdRef.current === conversation.id) setEditTemperature(conversation.temperature);
      } else if (selectedIdRef.current === null) {
        setGlobalGeneration((current) => ({ ...current, temperature: globalGeneration.temperature }));
      }
      return false;
    } finally { setBusyAction(null); }
  }

  async function savePermissionMode(mode: ToolPermissionMode) {
    if (mode === permissionMode) return;
    setBusyAction("permission-mode"); setError(null); setNotice(null);
    try {
      const saved = await invoke<ToolPermissionMode>("p2_set_permission_mode", { mode });
      setPermissionMode(saved);
      setTools(ensureArray<ToolView>(await invoke("p2_list_tools")));
      setToolAudit(ensureArray<ToolAudit>(await invoke("p2_tool_history")));
      setNotice(t("permissions.saved"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function saveStorageLocation(path: string | null) {
    if (busyAction !== null) return;
    setBusyAction("storage-location"); setError(null); setNotice(null);
    try {
      const updated = await invoke<StorageLocationView>("storage_location_set", { path });
      setStorageLocation(updated);
      setNotice(t("storage.savedText"));
      notify("success", t("storage.savedTitle"));
    } catch (reason) { setError(`${t("storage.errorTitle")} ${String(reason)}`); }
    finally { setBusyAction(null); }
  }

  async function chooseStorageLocation() {
    if (busyAction !== null || !storageLocation) return;
    try {
      const selected = await open({
        title: t("storage.chooseTitle"),
        multiple: false,
        directory: true,
        defaultPath: storageLocation.manual_root ?? storageLocation.pending_root,
      });
      if (typeof selected !== "string") return;
      await requestStorageChange(selected);
    } catch (reason) { setError(`${t("storage.errorTitle")} ${String(reason)}`); }
  }

  async function restartForStorageLocation() {
    if (busyAction !== null) return;
    setBusyAction("storage-location"); setError(null); setNotice(null);
    try { await invoke("storage_location_restart"); }
    catch (reason) { setBusyAction(null); setError(`${t("storage.restartFailed")} ${String(reason)}`); }
  }

  async function requestStorageChange(path: string | null) {
    if (busyAction !== null) return;
    setBusyAction("storage-location"); setError(null); setNotice(null); setStorageMigrationPlan(null); setStorageRollbackConfirm(false);
    try {
      const plan = await invoke<StorageMigrationPlan>("storage_migration_plan", { path });
      setStorageMigrationRequest(path);
      if (plan.target_root === plan.source_root) {
        const updated = await invoke<StorageLocationView>("storage_location_set", { path });
        setStorageLocation(updated);
        setNotice(t("storage.savedText"));
      } else {
        setStorageMigrationPlan(plan);
      }
    } catch (reason) { setError(`${t("storage.errorTitle")} ${String(reason)}`); }
    finally { setBusyAction(null); }
  }

  async function switchStorageWithoutMigration() {
    if (!storageMigrationPlan || busyAction !== null) return;
    const request = storageMigrationRequest;
    setStorageMigrationPlan(null);
    await saveStorageLocation(request);
  }

  async function runStorageMigration() {
    if (!storageMigrationPlan || busyAction !== null) return;
    setBusyAction("storage-migration"); setError(null); setNotice(null); setStorageMigrationProgress(null);
    try {
      const journal = await invoke<StorageMigrationJournal>("storage_migration_start", { path: storageMigrationPlan.target_root });
      setStorageMigrationJournal(journal);
      setStorageMigrationPlan(null);
      setStorageLocation(await invoke<StorageLocationView>("storage_location_view"));
      setNotice(t("storage.migration.doneText"));
    } catch (reason) { setError(`${t("storage.migration.errorTitle")} ${String(reason)}`); }
    finally { setBusyAction(null); setStorageMigrationProgress(null); }
  }

  async function runStorageRollback() {
    if (busyAction !== null) return;
    setBusyAction("storage-rollback"); setError(null); setNotice(null); setStorageMigrationProgress(null); setStorageRollbackConfirm(false);
    try {
      const journal = await invoke<StorageMigrationJournal>("storage_migration_rollback");
      setStorageMigrationJournal(journal);
      setStorageLocation(await invoke<StorageLocationView>("storage_location_view"));
      setNotice(t("storage.migration.rollbackDoneText"));
    } catch (reason) { setError(`${t("storage.migration.errorTitle")} ${String(reason)}`); }
    finally { setBusyAction(null); setStorageMigrationProgress(null); }
  }

  async function retryStorageCleanup() {
    if (busyAction !== null) return;
    setError(null);
    try { const journal = await invoke<StorageMigrationJournal | null>("storage_migration_cleanup"); if (journal) setStorageMigrationJournal(journal); }
    catch (reason) { setError(`${t("storage.migration.errorTitle")} ${String(reason)}`); }
  }

  async function retryStorageOllama() {
    if (busyAction !== null) return;
    setError(null); setNotice(null);
    try {
      const journal = await invoke<StorageMigrationJournal>("storage_migration_ollama");
      setStorageMigrationJournal(journal);
      if (journal.ollama) setNotice(t(`storage.migration.ollamaState.${journal.ollama.state}`));
    } catch (reason) { setError(`${t("storage.migration.errorTitle")} ${String(reason)}`); }
  }

  async function dismissStorageJournal() {
    if (busyAction !== null) return;
    try { await invoke("storage_migration_dismiss"); setStorageMigrationJournal(null); setStorageRollbackConfirm(false); }
    catch (reason) { setError(`${t("storage.migration.errorTitle")} ${String(reason)}`); }
  }

  async function scanStorageInventory() {
    if (busyAction !== null) return;
    setBusyAction("storage-inventory"); setError(null); setStorageInventoryConfirm(false); setStorageInventoryReport(null);
    try {
      const inventory = await invoke<StorageInventory>("storage_inventory_scan");
      setStorageInventory(inventory);
      setStorageInventorySelection(Object.fromEntries(inventory.candidates.map((candidate) => [candidate.id, true])));
    } catch (reason) { setError(`${t("cleanup.errorTitle")} ${String(reason)}`); }
    finally { setBusyAction(null); }
  }

  async function cleanStorageInventory() {
    if (!storageInventory || busyAction !== null) return;
    const ids = storageInventory.candidates.filter((candidate) => storageInventorySelection[candidate.id]).map((candidate) => candidate.id);
    if (ids.length === 0) return;
    setBusyAction("storage-inventory"); setError(null);
    try {
      const report = await invoke<StorageCleanupReport>("storage_inventory_clean", { ids });
      setStorageInventoryReport(report);
      setStorageInventoryConfirm(false);
      const inventory = await invoke<StorageInventory>("storage_inventory_scan");
      setStorageInventory(inventory);
      setStorageInventorySelection(Object.fromEntries(inventory.candidates.map((candidate) => [candidate.id, true])));
    } catch (reason) { setError(`${t("cleanup.errorTitle")} ${String(reason)}`); }
    finally { setBusyAction(null); }
  }

  const selectedCleanupIds = storageInventory ? storageInventory.candidates.filter((candidate) => storageInventorySelection[candidate.id]).map((candidate) => candidate.id) : [];
  const selectedCleanupBytes = storageInventory ? storageInventory.candidates.filter((candidate) => storageInventorySelection[candidate.id]).reduce((sum, candidate) => sum + candidate.bytes, 0) : 0;
  const storageMigrationPhaseText = (journal: StorageMigrationJournal) => {
    if (journal.phase === "awaiting_restart") return t("storage.migration.phase.awaitingRestart", { target: journal.target_root });
    if (journal.phase === "completed") return t("storage.migration.phase.completed", { source: journal.source_root, target: journal.target_root });
    if (journal.phase === "rollback_awaiting_restart") return t("storage.migration.phase.rollbackAwaitingRestart", { target: journal.target_root });
    if (journal.phase === "rolled_back") return t("storage.migration.phase.rolledBack", { target: journal.target_root });
    if (journal.phase === "failed") return t("storage.migration.phase.failed", { error: journal.error ?? "" });
    return t(`storage.migration.phase.${journal.phase}`);
  };

  async function invokeTool() {
    setError(null); setToolResult(""); setPendingTool(null); setBusyAction("tool");
    try {
      const outcome = await invoke<ToolOutcome>("p2_invoke_tool", {
        input: { tool: toolName, path: toolPath || null, content: toolContent || null },
      });
      if (outcome.status === "confirmation_required") setPendingTool(outcome);
      else setToolResult(JSON.stringify(outcome, null, 2));
      setToolAudit(ensureArray<ToolAudit>(await invoke("p2_tool_history")));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function confirmTool(approve: boolean) {
    if (!pendingTool?.approval_id) return;
    setBusyAction("tool-confirm"); setError(null);
    try {
      const outcome = await invoke<ToolOutcome>("p2_confirm_tool", { approvalId: pendingTool.approval_id, approve });
      setToolResult(JSON.stringify(outcome, null, 2)); setPendingTool(null);
      setToolAudit(ensureArray<ToolAudit>(await invoke("p2_tool_history")));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function createDocument() {
    setBusyAction("document-save"); setError(null); setNotice(null);
    try {
      const editing = openedDocument?.path === documentPath.trim();
      const saved = await invoke<DocumentContent>("p3_save_document", {
        input: {
          path: documentPath.trim(),
          title: documentTitle,
          content: documentText,
          sheets: null,
          expected_revision: editing ? openedDocument?.revision ?? null : null,
        },
      });
      setOpenedDocument(saved);
      setDocumentPath(saved.path);
      setDocumentText(saved.text);
      setDocuments(ensureArray<DocumentInfo>(await invoke("p3_list_documents")));
      setDocumentHistory(ensureArray<DocumentHistoryEntry>(await invoke("p3_document_history", { path: saved.path })));
      setNotice(t(editing ? "msg.docSaved" : "msg.docCreated", { path: saved.path }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function openDocument(path: string) {
    setBusyAction(`document-open-${path}`); setError(null);
    try {
      const opened = await invoke<DocumentContent>("p3_read_document", { path });
      const stem = opened.path.split("/").pop()?.replace(/\.[^.]+$/, "") ?? opened.path;
      setOpenedDocument(opened); setDocumentPath(opened.path); setDocumentTitle(stem); setDocumentText(opened.text);
      setDocumentHistory(ensureArray<DocumentHistoryEntry>(await invoke("p3_document_history", { path: opened.path })));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function restoreDocument(revision: string) {
    if (!openedDocument) return;
    if (!window.confirm(t("docs.confirmRestore"))) return;
    setBusyAction("document-restore"); setError(null); setNotice(null);
    try {
      const restored = await invoke<DocumentContent>("p3_restore_document", {
        input: { path: openedDocument.path, revision, expected_revision: openedDocument.revision },
      });
      setOpenedDocument(restored); setDocumentText(restored.text);
      setDocuments(ensureArray<DocumentInfo>(await invoke("p3_list_documents")));
      setDocumentHistory(ensureArray<DocumentHistoryEntry>(await invoke("p3_document_history", { path: restored.path })));
      setNotice(t("msg.docRestored", { path: restored.path }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function deleteDocument(path: string) {
    if (!window.confirm(t("docs.confirmDelete", { path }))) return;
    setBusyAction(`document-delete-${path}`); setError(null); setNotice(null);
    try {
      await invoke("p3_delete_document", { path });
      setDocuments(ensureArray<DocumentInfo>(await invoke("p3_list_documents")));
      if (openedDocument?.path === path) { setOpenedDocument(null); setDocumentHistory([]); setDocumentText(""); }
      setNotice(t("msg.docDeleted", { path }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function convertDocument() {
    if (!openedDocument) return;
    const destination = window.prompt(t("msg.convertPrompt"), "converted.docx");
    if (!destination) return;
    setBusyAction("document-convert"); setError(null);
    try {
      const converted = await invoke<DocumentContent>("p3_convert_document", { input: { source: openedDocument.path, destination } });
      setOpenedDocument(converted); setDocumentPath(converted.path); setDocumentText(converted.text); setDocumentHistory([]);
      setDocuments(ensureArray<DocumentInfo>(await invoke("p3_list_documents")));
      setNotice(t("msg.exported", { path: converted.path }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

    function projectPath(name: string) {
    const clean = name.trim();
    return projectFolder ? projectFolder + "/" + clean : clean;
  }

  function projectNameInvalid(name: string) {
    const clean = name.trim();
    return !clean || clean === "." || clean === ".." || /[\\/]/.test(clean);
  }

  function projectNameTaken(name: string) {
    return projectEntries.some((entry) => entry.name.toLocaleLowerCase() === name.trim().toLocaleLowerCase());
  }

  function projectEditorDirty() {
    if (!projectEditor) return false;
    return projectEditor.isNew
      ? projectFileName.trim().length > 0 || projectContent.length > 0
      : projectContent !== projectEditor.original;
  }

  function discardProjectEditor() {
    if (!projectEditorDirty() || window.confirm(t("files.unsaved"))) {
      setProjectEditor(null);
      setProjectFileName("");
      setProjectContent("");
      return true;
    }
    return false;
  }

  async function runProjectTool(tool: string, path: string | null, content: string | null) {
    let outcome = await invoke<ToolOutcome>("p2_invoke_tool", { input: { tool, path, content } });
    if (outcome.status === "confirmation_required" && outcome.approval_id) {
      outcome = await invoke<ToolOutcome>("p2_confirm_tool", { approvalId: outcome.approval_id, approve: true });
    }
    void invoke<ToolAudit[]>("p2_tool_history").then((items) => setToolAudit(ensureArray<ToolAudit>(items))).catch(() => undefined);
    return outcome;
  }

  async function loadProjectEntries(folder: string) {
    setProjectBusy("list");
    setProjectError(null);
    try {
      const outcome = await runProjectTool("project.list", folder || null, null);
      if (outcome.status !== "completed" || !Array.isArray(outcome.result)) throw new Error(outcome.message);
      const entries = (outcome.result as ProjectEntry[])
        .slice()
        .sort((left, right) => Number(right.directory) - Number(left.directory) || left.name.localeCompare(right.name, undefined, { sensitivity: "base" }));
      setProjectEntries(entries);
      setProjectFolder(folder);
    } catch (reason) {
      setProjectError(String(reason));
    } finally {
      setProjectBusy(null);
    }
  }

  function navigateProject(folder: string) {
    if (!discardProjectEditor()) return;
    setProjectCreate(null);
    setProjectNewName("");
    setProjectNote(null);
    void loadProjectEntries(folder);
  }

  async function openProjectFile(name: string) {
    if (!discardProjectEditor()) return;
    const path = projectPath(name);
    setProjectCreate(null);
    setProjectNewName("");
    setProjectNote(null);
    setProjectBusy("read");
    setProjectError(null);
    try {
      const outcome = await runProjectTool("project.read_text", path, null);
      if (outcome.status !== "completed") throw new Error(outcome.message);
      const file = outcome.result as { content?: string } | null;
      const content = file?.content ?? "";
      setProjectEditor({ path, original: content, isNew: false });
      setProjectFileName(name);
      setProjectContent(content);
    } catch (reason) {
      setProjectError(String(reason));
    } finally {
      setProjectBusy(null);
    }
  }

  function startNewProjectFile() {
    if (!discardProjectEditor()) return;
    setProjectCreate(null);
    setProjectNewName("");
    setProjectNote(null);
    setProjectError(null);
    setProjectEditor({ path: "", original: "", isNew: true });
    setProjectFileName("");
    setProjectContent("");
  }

  function toggleNewProjectFolder() {
    setProjectError(null);
    setProjectNote(null);
    setProjectCreate(projectCreate === "folder" ? null : "folder");
    setProjectNewName("");
  }

  async function createProjectFolder() {
    const name = projectNewName.trim();
    if (projectNameInvalid(name)) { setProjectError(t("files.invalidName")); return; }
    if (projectNameTaken(name)) { setProjectError(t("files.nameExists")); return; }
    setProjectBusy("mkdir");
    setProjectError(null);
    setProjectNote(null);
    try {
      const outcome = await runProjectTool("project.mkdir", projectPath(name), null);
      if (outcome.status === "rejected") { setProjectNote(t("files.cancelled")); return; }
      if (outcome.status !== "completed") throw new Error(outcome.message);
      setProjectCreate(null);
      setProjectNewName("");
      setProjectNote(t("files.folderCreated"));
      await loadProjectEntries(projectFolder);
    } catch (reason) {
      setProjectError(String(reason));
    } finally {
      setProjectBusy(null);
    }
  }

  async function saveProjectFile() {
    if (!projectEditor || permissionMode === "read_only") return;
    let path = projectEditor.path;
    let name = projectFileName.trim();
    if (projectEditor.isNew) {
      if (projectNameInvalid(name)) { setProjectError(t("files.invalidName")); return; }
      if (projectNameTaken(name)) { setProjectError(t("files.nameExists")); return; }
      path = projectPath(name);
    }
    if (new TextEncoder().encode(projectContent).length > 2_000_000) {
      setProjectError(t("files.tooLarge"));
      return;
    }
    const wasNew = projectEditor.isNew;
    setProjectBusy("write");
    setProjectError(null);
    setProjectNote(null);
    try {
      const outcome = await runProjectTool("project.write_text", path, projectContent);
      if (outcome.status === "rejected") { setProjectNote(t("files.cancelled")); return; }
      if (outcome.status !== "completed") throw new Error(outcome.message);
      setProjectEditor({ path, original: projectContent, isNew: false });
      setProjectFileName(name || path.split("/").pop() || path);
      setProjectNote(wasNew ? t("files.created") : t("files.saved"));
      await loadProjectEntries(projectFolder);
    } catch (reason) {
      setProjectError(String(reason));
    } finally {
      setProjectBusy(null);
    }
  }

  async function deleteProjectEntry(entry: ProjectEntry) {
    if (entry.directory || permissionMode === "read_only") return;
    const path = projectPath(entry.name);
    setProjectBusy("delete:" + entry.name);
    setProjectError(null);
    setProjectNote(null);
    try {
      const outcome = await runProjectTool("project.delete", path, null);
      if (outcome.status === "rejected") { setProjectNote(t("files.cancelled")); return; }
      if (outcome.status !== "completed") throw new Error(outcome.message);
      if (projectEditor?.path === path) {
        setProjectEditor(null);
        setProjectFileName("");
        setProjectContent("");
      }
      setProjectNote(t("files.deleted"));
      await loadProjectEntries(projectFolder);
    } catch (reason) {
      setProjectError(String(reason));
    } finally {
      setProjectBusy(null);
    }
  }

  async function saveMcp() {
    setBusyAction("mcp-save"); setError(null);
    try {
      await invoke("p2_save_mcp", { input: { name: mcpName, command: mcpCommand, args: mcpArgs.split(/\s+/).filter(Boolean), enabled: true } });
      setMcpServers(ensureArray<McpServer>(await invoke("p2_list_mcp"))); setMcpName(""); setMcpCommand(""); setMcpArgs("");
      setNotice(t("msg.mcpSaved"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function discoverMcp(id: number) {
    setBusyAction(`mcp-${id}`); setError(null);
    try { setMcpResult(JSON.stringify(await invoke("p2_discover_mcp", { id }), null, 2)); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function cancelMcp(id: number) {
    try {
      const cancelled = await invoke<number>("p2_cancel_mcp", { serverId: id });
      setMcpResult(t("msg.cancelledOperations", { count: cancelled }));
    } catch (reason) { setError(String(reason)); }
  }

  async function createTask() {
    if (!taskGoal.trim()) return;
    setBusyAction("task-create"); setError(null);
    try {
      await invoke<AgentTask>("p2_create_task", { input: { goal: taskGoal, mode: newMode, providerId: providerId } });
      applyTasks(ensureArray<AgentTask>(await invoke("p2_list_tasks"))); setTaskGoal(""); setNotice(t("msg.taskCreated"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function confirmTask(id: number, approve: boolean) {
    setBusyAction(`task-${id}`); setError(null);
    try { await invoke("p2_confirm_task", { id, approve }); applyTasks(ensureArray<AgentTask>(await invoke("p2_list_tasks"))); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function cancelTask(id: number) {
    try { await invoke("p2_cancel_task", { id }); applyTasks(ensureArray<AgentTask>(await invoke("p2_list_tasks"))); }
    catch (reason) { setError(String(reason)); }
  }

  async function resumeTask(id: number) {
    setBusyAction(`task-${id}`); setError(null);
    try { await invoke("p2_resume_task", { id }); applyTasks(ensureArray<AgentTask>(await invoke("p2_list_tasks"))); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function retryTaskPlanning(id: number) {
    setBusyAction(`task-${id}`); setError(null);
    try { await invoke("p2_retry_task_planning", { id }); applyTasks(ensureArray<AgentTask>(await invoke("p2_list_tasks"))); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function refreshEngineState(withChecks = false, reportError = false) {
    try {
      const [engineList, capability, runtime, checks] = await Promise.all([
        invoke<EngineStatus[]>("p4_engines"),
        invoke<ComfyCapability>("p5_comfy_capability"),
        invoke<EngineRuntimeStatus>("p4_comfy_engine_status"),
        withChecks ? invoke<EngineCheck[]>("p4_engine_checks") : Promise.resolve(null),
      ]);
      setEngines(ensureArray<EngineStatus>(engineList));
      setComfyCapability(capability);
      setComfyRuntime(runtime);
      if (checks) setEngineChecks(ensureArray<EngineCheck>(checks));
      void invoke<ComponentState[]>("p5_component_states").then((items) => setComponentStates(Array.isArray(items) ? items : [])).catch(() => undefined);
    } catch (reason) {
      if (reportError) setError(String(reason));
    }
  }

  async function startComfyEngine() {
    setBusyAction("comfy-engine-start"); setError(null);
    try {
      setComfyRuntime(await invoke<EngineRuntimeStatus>("p4_comfy_engine_start"));
      await refreshEngineState();
    } catch (reason) {
      setError(String(reason));
      notify("error", t("notify.engineStartFailedTitle"), String(reason));
      await refreshEngineState();
    } finally { setBusyAction(null); }
  }

  async function stopComfyEngine() {
    setBusyAction("comfy-engine-stop"); setError(null);
    try {
      setComfyRuntime(await invoke<EngineRuntimeStatus>("p4_comfy_engine_stop"));
      await refreshEngineState();
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function checkComfyEngine() {
    setBusyAction("comfy-engine-check"); setError(null);
    try {
      setComfyRuntime(await invoke<EngineRuntimeStatus>("p4_comfy_engine_check"));
      setNotice(t("msg.comfyHealthy"));
    } catch (reason) {
      setError(String(reason));
      await refreshEngineState();
    } finally { setBusyAction(null); }
  }

  async function loadHardware() {
    setBusyAction("hardware"); setError(null);
    try {
      const setup = await invoke<HardwareSetupView>("p4_hardware_setup");
      setHardware(setup.hardware);
      setHardwareAdvice(setup.advice);
      setSelectedHardwareProfile(setup.selected_profile);
      setHardwareProfileChoice(setup.selected_profile ?? "auto");
      await refreshEngineState(true);
    }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function saveHardwareProfile() {
    setBusyAction("hardware-profile"); setError(null); setNotice(null);
    try {
      const profile = hardwareProfileChoice === "auto" ? null : hardwareProfileChoice;
      await invoke("p4_save_hardware_profile", { profile });
      setSelectedHardwareProfile(profile);
      setNotice(t("msg.profileSaved"));
    }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function refreshSetupCenter() {
    try {
      const [plan, models, health, setup] = await Promise.all([
        invoke<SetupPlan>("p4_setup_plan"),
        invoke<ImageModelCatalogView>("p5_image_model_catalog"),
        invoke<SetupHealthCheck[]>("p4_setup_health"),
        invoke<HardwareSetupView>("p4_hardware_setup"),
      ]);
      setSetupPlan(plan);
      setImageModelCatalog(models);
      setSetupHealth(ensureArray<SetupHealthCheck>(health));
      setHardware(setup.hardware);
      setHardwareAdvice(setup.advice);
      setSelectedHardwareProfile(setup.selected_profile);
      if (setup.selected_profile) setHardwareProfileChoice(setup.selected_profile);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function runBaseSetup() {
    if (busyAction !== null) return;
    const profile = hardwareProfileChoice === "auto"
      ? selectedHardwareProfile ?? hardwareAdvice?.recommended_profile ?? null
      : hardwareProfileChoice;
    if (!profile) {
      setError(t("setup.noProfile"));
      return;
    }
    const operationId = createOfflinePackOperationId();
    setBusyAction("setup-run"); setError(null); setNotice(null); setSetupProgress(null);
    try {
      const plan = await invoke<SetupPlan>("p4_setup_run_base", { profile, operationId });
      setSetupPlan(plan);
      const [models, health] = await Promise.all([
        invoke<ImageModelCatalogView>("p5_image_model_catalog"),
        invoke<SetupHealthCheck[]>("p4_setup_health"),
      ]);
      setImageModelCatalog(models);
      setSetupHealth(ensureArray<SetupHealthCheck>(health));
      await refreshEngineState(true);
      notify("success", t("setup.completedTitle"), t("setup.completedText"));
    } catch (reason) {
      setError(String(reason));
      notify("error", t("setup.failedTitle"), String(reason));
      await refreshSetupCenter();
    } finally {
      setBusyAction(null); setSetupProgress(null);
    }
  }

  async function downloadImageModel(model: ImageModelView) {
    if (imageModelOperationRef.current !== null) return;
    const operationId = createOfflinePackOperationId();
    imageModelOperationRef.current = operationId;
    setImageModelBusy(model.id); setImageModelCancelRequested(false); setError(null);
    try {
      const result = await invoke<ImageModelDownloadResult>("p5_image_model_download", { modelId: model.id, operationId });
      const catalog = await invoke<ImageModelCatalogView>("p5_image_model_catalog");
      setImageModelCatalog(catalog);
      setImageModelProgress((current) => ({ ...current, [model.id]: { model_id: model.id, phase: "done", downloaded_bytes: result.size_bytes, total_bytes: result.size_bytes, message: result.already_installed ? t("imageModels.alreadyReady") : t("imageModels.ready") } }));
      notify("success", t("imageModels.downloadedTitle"), model.name);
    } catch (reason) {
      if (!String(reason).includes("cancelled")) {
        setError(String(reason));
        notify("error", t("imageModels.downloadFailedTitle"), String(reason));
      }
      setImageModelProgress((current) => ({ ...current, [model.id]: { model_id: model.id, phase: "paused", downloaded_bytes: current[model.id]?.downloaded_bytes ?? 0, total_bytes: model.size_bytes, message: String(reason).includes("cancelled") ? t("imageModels.cancelled") : String(reason) } }));
    } finally {
      imageModelOperationRef.current = null;
      setImageModelBusy(null); setImageModelCancelRequested(false);
    }
  }

  async function cancelImageModelDownload() {
    const operationId = imageModelOperationRef.current;
    if (!operationId || imageModelCancelRequested) return;
    setImageModelCancelRequested(true);
    try {
      const accepted = await invoke<boolean>("p5_image_model_download_cancel", { operationId });
      if (!accepted) setImageModelCancelRequested(false);
    } catch { setImageModelCancelRequested(false); }
  }

  async function removeImageModel(model: ImageModelView) {
    if (!window.confirm(t("imageModels.confirmRemove", { name: model.name }))) return;
    setBusyAction(`image-remove-${model.id}`); setError(null);
    try {
      await invoke("p5_image_model_remove", { modelId: model.id });
      setImageModelCatalog(await invoke<ImageModelCatalogView>("p5_image_model_catalog"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function generateImage() {
    const ownImage = appLocalImageModels.view?.models.find((model) => !model.hidden && model.status === "ready");
    const selected = imageModelCatalog?.models.find((model) => model.installed && model.compatible)
      ?? imageModelCatalog?.models.find((model) => model.installed)
      ?? (ownImage ? { id: ownImage.id } : undefined);
    if (!selected) { setError(t("imageModels.downloadFirst")); return; }
    const [width, height] = imageSize.split("x").map(Number);
    setBusyAction("image-generate"); setError(null); setNotice(null);
    try {
      const job = await invoke<ComfyJob>("p5_image_generate", {
        request: {
          model_id: selected.id,
          prompt: imagePrompt,
          negative_prompt: imageNegativePrompt,
          width, height,
          steps: Number(imageSteps),
          cfg_scale: Number(imageCfg),
          seed: Number(imageSeed) || Math.floor(Math.random() * 1_000_000_000),
        },
      });
      setComfyJobs(ensureArray<ComfyJob>(await invoke("p5_comfy_jobs", { limit: 30 })));
      setImageSeed(String(Math.floor(Math.random() * 1_000_000_000)));
      notify("success", t("imageModels.queuedTitle"), t("imageModels.queuedText", { id: job.id }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function convertMedia() {
    setBusyAction("media-convert"); setError(null); setMediaResult("");
    try { setMediaResult(JSON.stringify(await invoke("p4_media_convert", { input: { source: mediaSource, destination: mediaDestination, start_seconds: null, duration_seconds: null } }), null, 2)); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function submitComfy() {
    setBusyAction("comfy-submit"); setError(null);
    try {
      const job = await invoke<ComfyJob>("p5_comfy_enqueue", { workflow: JSON.parse(comfyWorkflow), label: comfyLabel || null });
      setComfyJobs(ensureArray<ComfyJob>(await invoke("p5_comfy_jobs", { limit: 30 })));
      setComfyLabel("");
      notify("success", t("comfyQueue.queuedTitle"), t("comfyQueue.queuedText", { id: job.id }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function cancelComfyJob(id: number) {
    setBusyAction(`comfy-job-${id}`); setError(null);
    try {
      await invoke("p5_comfy_job_cancel", { id });
      setComfyJobs(ensureArray<ComfyJob>(await invoke("p5_comfy_jobs", { limit: 30 })));
    }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function retryComfyJob(id: number) {
    setBusyAction(`comfy-job-${id}`); setError(null);
    try {
      await invoke("p5_comfy_job_retry", { id });
      setComfyJobs(ensureArray<ComfyJob>(await invoke("p5_comfy_jobs", { limit: 30 })));
    }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function collectComfyJob(id: number) {
    setBusyAction(`comfy-job-${id}`); setError(null);
    try {
      await invoke("p5_comfy_job_collect", { id });
      setComfyJobs(ensureArray<ComfyJob>(await invoke("p5_comfy_jobs", { limit: 30 })));
    }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function convertModel(engine: "blender" | "freecad") {
    setBusyAction(`model-${engine}`); setError(null); setModelResult("");
    try { const command = engine === "blender" ? "p9_blender_convert" : "p9_freecad_step"; setModelResult(JSON.stringify(await invoke(command, { input: { source: modelSource, destination: modelDestination } }), null, 2)); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  function switchMode(mode: Mode) {
    setNewMode(mode);
    const first = providers.find((item) => item.enabled && item.mode === mode);
    setProviderId(first?.id ?? null);
  }

  async function refreshModelCatalog(preferredId?: string): Promise<OllamaModelCatalog> {
    const next = await invoke<OllamaModelCatalog>("p1_ollama_model_catalog");
    setModelCatalog(next);
    setSelectedLocalModel((current) => {
      if (preferredId && next.entries.some((entry) => entry.id === preferredId)) return preferredId;
      if (current && next.entries.some((entry) => entry.id === current)) return current;
      return next.recommended_id;
    });
    return next;
  }

  async function activateOllamaProvider(model: string): Promise<Provider> {
    const currentProviders = await invoke<Provider[]>("p1_list_providers");
    setProviders(currentProviders);
    const existing = currentProviders.find((item) => item.mode === "local" && item.kind === "ollama");
    const draft = {
      id: existing?.id ?? null, name: t("msg.ollamaLocalName"), mode: "local" as const, kind: "ollama" as const,
      base_url: "http://127.0.0.1:11434", default_model: model, api_key: null, enabled: false,
    };
    const saved = await invoke<Provider>("p1_save_provider", { input: draft });
    await refreshProviders();
    await invoke<string>("p1_test_provider", { id: saved.id });
    const enabled = await invoke<Provider>("p1_save_provider", {
      input: { ...draft, id: saved.id, enabled: true },
    });
    await refreshProviders();
    setNewMode("local"); setProviderId(saved.id);
    return enabled;
  }

  async function connectOllama() {
    setWizardBusy("ollama"); setWizardNote(null); setError(null);
    try {
      const ensure = await invoke<OllamaEnsure>("p1_ollama_ensure");
      if (!ensure.running) {
        setOllamaMissing(!ensure.installed);
        if (!ensure.installed) {
          setWizardNote(t("msg.ollamaMissing"));
        } else {
          setWizardNote(t("msg.ollamaInstalledNoResponse", { executable: ensure.executable ?? "ollama", detail: ensure.detail }));
        }
        return;
      }
      setOllamaMissing(false);
      const catalog = await refreshModelCatalog();
      const currentProviders = await invoke<Provider[]>("p1_list_providers");
      const existing = currentProviders.find((item) => item.mode === "local" && item.kind === "ollama");

      if (catalog.installed_models.length === 0) {
        await invoke<Provider>("p1_save_provider", {
          input: {
            id: existing?.id ?? null, name: t("msg.ollamaLocalName"), mode: "local" as const, kind: "ollama" as const,
            base_url: "http://127.0.0.1:11434", default_model: catalog.recommended_id,
            api_key: null, enabled: false,
          },
        });
        await refreshProviders();
        setSelectedLocalModel(catalog.recommended_id);
        setWizardNote(t("welcome.modelNeeded"));
        return;
      }

      const installedCatalog = catalog.entries.filter((entry) => entry.installed);
      const preferredExisting = existing?.default_model && catalog.installed_models.includes(existing.default_model)
        ? existing.default_model
        : null;
      const model = preferredExisting
        ?? installedCatalog.find((entry) => entry.recommended)?.id
        ?? installedCatalog[0]?.id
        ?? catalog.installed_models[0];
      await activateOllamaProvider(model);
      setSelectedLocalModel(model);
      setNotice(t("msg.ollamaConnected", { model }));
    } catch (reason) { setError(String(reason)); }
    finally { setWizardBusy(null); }
  }

  async function pullOllamaModel(entry: OllamaModelEntry) {
    if (modelBusy) return;
    setModelBusy(entry.id); setError(null); setWizardNote(null); setNotice(null);
    setModelPullProgress((current) => ({
      ...current,
      [entry.id]: {
        model: entry.id, phase: "preparing", completed_bytes: null, total_bytes: entry.size_bytes,
        percent: 0, done: false,
      },
    }));
    try {
      const result = await invoke<OllamaModelPullResult>("p1_ollama_model_pull", { model: entry.id });
      await refreshModelCatalog(result.model);
      await activateOllamaProvider(result.model);
      setSelectedLocalModel(result.model);
      setNotice(t("msg.modelReady", { model: entry.display_name }));
      notify("success", t("notify.modelReadyTitle"), entry.display_name);
    } catch (reason) {
      const message = String(reason);
      if (message.toLowerCase().includes("model pull cancelled")) {
        setNotice(t("models.cancelled"));
        try { await refreshModelCatalog(entry.id); } catch { /* the cancellation itself succeeded */ }
      } else {
        setError(t("models.pullFailed", { reason: message }));
        notify("error", t("notify.modelPullFailedTitle"), message);
      }
    } finally {
      setModelBusy(null);
      setModelPullProgress((current) => {
        const next = { ...current };
        delete next[entry.id];
        return next;
      });
    }
  }

  async function cancelModelPull(model: string) {
    try { await invoke<boolean>("p1_ollama_model_pull_cancel", { model }); }
    catch (reason) { setError(String(reason)); }
  }

  async function useOllamaModel(model: string) {
    setModelBusy(model); setError(null); setWizardNote(null);
    try {
      await activateOllamaProvider(model);
      setSelectedLocalModel(model);
      const displayName = modelCatalog?.entries.find((entry) => entry.id === model)?.display_name ?? model;
      setNotice(t("msg.modelReady", { model: displayName }));
    } catch (reason) {
      setError(t("models.activateFailed", { reason: String(reason) }));
    } finally { setModelBusy(null); }
  }

  async function installOllama() {
    setWizardBusy("install"); setWizardNote(null); setError(null); setInstallProgress(null);
    try {
      const ensure = await invoke<OllamaEnsure>("p1_ollama_install");
      if (ensure.running) {
        setOllamaMissing(false);
        await connectOllama();
      } else {
        setWizardNote(t("msg.ollamaInstalledNotStarted", { executable: ensure.executable ?? "ollama", detail: ensure.detail }));
      }
    } catch (reason) {
      setWizardNote(t("msg.ollamaInstallFailed", { reason: String(reason) }));
    } finally {
      setWizardBusy(null); setInstallProgress(null);
    }
  }

  async function connectCloud() {
    const preset = CLOUD_PRESETS[cloudPreset];
    if (!cloudKey.trim()) { setWizardNote(t("msg.apiKeyFirst")); return; }
    setWizardBusy("cloud"); setWizardNote(null); setError(null);
    try {
      const existing = providers.find((item) => item.kind === "openai_compatible" && item.base_url === preset.base_url);
      const draft = {
        id: existing?.id ?? null, name: preset.name, mode: "cloud" as const, kind: "openai_compatible" as const,
        base_url: preset.base_url, default_model: cloudModel.trim() || preset.model,
        api_key: cloudKey.trim(), enabled: false,
      };
      const saved = await invoke<Provider>("p1_save_provider", { input: draft });
      await refreshProviders();
      try {
        await invoke<string>("p1_test_provider", { id: saved.id });
        await invoke<Provider>("p1_save_provider", { input: { ...draft, id: saved.id, enabled: true } });
        await refreshProviders();
        setNewMode("cloud"); setProviderId(saved.id); setCloudKey("");
        setNotice(t("msg.cloudConnected", { provider: preset.name }));
      } catch (reason) {
        setWizardNote(t("msg.cloudCheckFailed", { provider: preset.name, reason: String(reason) }));
      }
    } catch (reason) { setError(String(reason)); }
    finally { setWizardBusy(null); }
  }

  async function copyText(id: string, text: string) {
    let ok = false;
    try {
      if (navigator.clipboard && window.isSecureContext) {
        await navigator.clipboard.writeText(text);
        ok = true;
      }
    } catch { ok = false; }
    if (!ok) {
      try {
        const area = document.createElement("textarea");
        area.value = text;
        area.setAttribute("readonly", "");
        area.style.position = "fixed";
        area.style.opacity = "0";
        document.body.appendChild(area);
        area.select();
        ok = document.execCommand("copy");
        document.body.removeChild(area);
      } catch { ok = false; }
    }
    if (ok) {
      setCopiedId(id);
      window.setTimeout(() => setCopiedId((current) => (current === id ? null : current)), 1800);
    } else {
      setError(t("msg.copyFailed"));
    }
  }

  function recommendedVariant(comp: ComponentSpec): string {
    if (comp.id !== "comfyui") return comp.variants[0].id;
    const gpus = hardware?.gpus ?? [];
    const hasVendor = (vendor: number) => gpus.some((gpu) => gpu.vendor_id === vendor);
    const pick = hasVendor(0x10de) ? "nvidia" : hasVendor(0x1002) ? "amd" : hasVendor(0x8086) ? "intel" : "nvidia";
    return comp.variants.some((item) => item.id === pick) ? pick : comp.variants[0].id;
  }

  async function checkAppUpdate() {
    setBusyAction("app-update-check");
    setAppUpdateProgress(null);
    try {
      const status = await invoke<AppUpdateStatus>("p10_app_update_check");
      setAppUpdateStatus(status);
      if (status.available_version) {
        notify("update", t("appUpdate.availableTitle"), t("appUpdate.availableText", { version: status.available_version }));
      } else if (status.last_error) {
        notify("error", t("appUpdate.checkFailedTitle"), t(appUpdateErrorKey(status.last_error)));
      } else {
        notify("success", t("appUpdate.upToDateTitle"), t("appUpdate.upToDateText"));
      }
    } catch (reason) {
      notify("error", t("appUpdate.checkFailedTitle"), t(appUpdateErrorKey(reason)));
    } finally {
      setBusyAction(null);
    }
  }

  async function installAppUpdate() {
    const version = appUpdateStatus?.available_version;
    if (!version) return;
    if (!window.confirm(t("appUpdate.confirm", { version }))) return;
    setBusyAction("app-update-install");
    setAppUpdateProgress({ phase: "downloading", downloaded_bytes: 0, total_bytes: null });
    try {
      await invoke("p10_app_update_install");
      setAppUpdateProgress(null);
    } catch (reason) {
      setAppUpdateProgress(null);
      notify("error", t("appUpdate.installFailedTitle"), t(appUpdateErrorKey(reason)));
      const next = await invoke<AppUpdateStatus>("p10_app_update_status").catch(() => null);
      if (next) setAppUpdateStatus(next);
    } finally {
      setBusyAction(null);
    }
  }

  async function checkCatalogUpdates() {
    setBusyAction("catalog-check");
    try {
      const result = await invoke<CatalogCheckResult>("p5_catalog_check");
      const [status, catalog, states] = await Promise.all([
        invoke<CatalogStatus>("p5_catalog_status"),
        invoke<ComponentSpec[]>("p5_components_catalog"),
        invoke<ComponentState[]>("p5_component_states"),
      ]);
      setCatalogStatus(status);
      setComponentCatalog(ensureArray<ComponentSpec>(catalog));
      setComponentStates(Array.isArray(states) ? states : []);
      if (result.updates.length > 0) {
        const names = result.updates.map((item) => item.name).join(", ");
        notify("update", t("updates.availableTitle"), t("updates.availableText", { components: names }));
      } else {
        notify("success", t("updates.upToDateTitle"), t("updates.upToDateText"));
      }
    } catch (reason) {
      void invoke<CatalogStatus>("p5_catalog_status").then(setCatalogStatus).catch(() => undefined);
      notify("error", t("updates.checkFailedTitle"), t(catalogErrorKey(reason)));
    } finally {
      setBusyAction(null);
    }
  }

  async function installComponent(comp: ComponentSpec, action: ComponentAction = "install") {
    const variant = componentChoice[comp.id] ?? recommendedVariant(comp);
    setComponentBusy(comp.id); setComponentBusyAction(action); setInstallProgress(null); setError(null);
    setComponentNotes((notes) => ({ ...notes, [comp.id]: "" }));
    try {
      const result = await invoke<ComponentInstallResult>("p5_component_install", { component: comp.id, variant, action });
      await refreshEngineState(comp.id === "comfyui");
      await invoke<ComponentState[]>("p5_component_states").then((items) => setComponentStates(Array.isArray(items) ? items : [])).catch(() => undefined);
      void invoke<CatalogStatus>("p5_catalog_status").then(setCatalogStatus).catch(() => undefined);
      setComponentNotes((notes) => ({ ...notes, [comp.id]: result.already_installed ? t("msg.alreadyInstalled") : t("msg.done", { path: result.executable ?? result.path }) }));
      if (!result.already_installed) notify("success", t("notify.installCompleteTitle"), comp.name);
    } catch (reason) {
      setComponentNotes((notes) => ({ ...notes, [comp.id]: t("msg.installFailed", { reason: String(reason) }) }));
      notify("error", t("notify.installFailedTitle"), String(reason));
    } finally {
      setComponentBusy(null); setComponentBusyAction(null); setInstallProgress(null);
    }
  }

  const activeTaskCount = tasks.filter((task) => ["planning", "planned", "running", "awaiting_confirmation"].includes(task.status)).length;
  const activeJobCount = comfyJobs.filter((job) => ["queued", "submitted", "running"].includes(job.status)).length;
  const queueCount = activeTaskCount + activeJobCount;

  return (
    <>
    <SplashScreen phase={splashPhase} />
    <div className="app-shell" aria-hidden={splashPhase === "visible" ? true : undefined}>
      <aside className="sidebar">
        <div className="brand brand-logo">
          <BrandMark />
          <div className="brand-copy"><strong>UAW</strong><span>LOCAL AI AGENT</span></div>
        </div>
        {hasEnabledProvider ? (
          <>
            <button className="primary wide" onClick={() => void createConversation()} disabled={busyAction === "create"}>{t("sidebar.newChat")}</button>
            <div className="mode-switch" aria-label={t("sidebar.modeNew")}>
              <button className={newMode === "local" ? "active" : ""} onClick={() => switchMode("local")}>Local</button>
              <button className={newMode === "cloud" ? "active" : ""} onClick={() => switchMode("cloud")}>Cloud</button>
            </div>
          </>
        ) : null}
        {hasEnabledProvider || conversations.length > 0 ? (
          <>
            <div className="sidebar-label">{t("sidebar.dialogs")}</div>
            <div className="conversation-list">
              {conversations.length === 0 ? <p className="muted">{t("sidebar.noHistory")}</p> : conversations.map((item) => (
                <div key={item.id} className={`conversation ${selectedId === item.id ? "selected" : ""}`}>
                  <button className="conversation-main" onClick={() => void selectConversation(item.id)}>
                    <span className="conversation-title">{item.title}</span>
                    <span className="conversation-meta"><b>{item.mode}</b> · {item.model}</span>
                  </button>
                  <button className="icon-button" title={t("sidebar.deleteDialog")} onClick={() => void deleteConversation(item.id)}>×</button>
                </div>
              ))}
            </div>
          </>
        ) : <div className="sidebar-spacer" />}
        <nav className="sidebar-nav">
          <button className={view === "chat" ? "active" : ""} onClick={() => setView("chat")}><Icon name="chat" />{t("nav.chat")}</button>
          <button className={view === "workshop" ? "active" : ""} onClick={() => setView("workshop")}><Icon name="workshop" />{t("nav.workshop")}</button>
          <button className={view === "providers" ? "active" : ""} onClick={() => setView("providers")}><Icon name="models" />{t("nav.providers")}</button>
          <button className={view === "settings" ? "active" : ""} onClick={() => setView("settings")}><Icon name="settings" />{t("nav.settings")}</button>
          {advanced ? (
            <>
              <button className={view === "tools" ? "active" : ""} onClick={() => setView("tools")}><Icon name="tools" />{t("nav.tools")}</button>
              <button className={view === "documents" ? "active" : ""} onClick={() => setView("documents")}><Icon name="documents" />{t("nav.documents")}</button>
              <button className={view === "setup" ? "active" : ""} onClick={() => setView("setup")}><Icon name="setup" />{t("nav.setup")}</button>
              <button className={view === "monitor" ? "active" : ""} onClick={() => setView("monitor")}><Icon name="monitor" />{t("nav.monitor")}</button>
              <button className={view === "pc" ? "active" : ""} onClick={() => setView("pc")}><Icon name="monitor" />{t("nav.pc")}</button>
              <button className={view === "music" ? "active" : ""} onClick={() => setView("music")}><Icon name="music" />{t("nav.music")}</button>
              <button className={view === "video" ? "active" : ""} onClick={() => setView("video")}><Icon name="video" />{t("nav.video")}</button>
              <button className={view === "cad" ? "active" : ""} onClick={() => setView("cad")}><Icon name="cad" />{t("nav.cad")}</button>
            </>
          ) : null}
        </nav>
        <div className="sidebar-footer">
          <button className="sidebar-foot-btn support" onClick={() => setOverlay("support")}><Icon name="support" size={17} />{t("nav.support")}</button>
          <button className="sidebar-foot-btn" onClick={() => setOverlay("about")}><Icon name="info" size={17} />{t("nav.about")}</button>
          <label className="switch-row advanced-switch">
            <input
              type="checkbox"
              aria-label={t("nav.advanced")}
              checked={advanced}
              onChange={(event) => {
                setAdvanced(event.target.checked);
                if (!event.target.checked && !["chat", "workshop", "providers", "settings"].includes(view)) setView("chat");
              }}
            />
            <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
            <span>{t("nav.advanced")}</span>
          </label>
        </div>
      </aside>

      <section className="workspace">
        {winterSeason ? (
          <div className="winter-garland" aria-hidden="true">
            {Array.from({ length: 18 }, (_, index) => (
              <span
                key={index}
                style={{
                  "--bulb-delay": `${(index % 6) * 0.24}s`,
                  "--bulb-drop": `${5 + ((index * 7) % 11)}px`,
                } as CSSProperties}
              />
            ))}
          </div>
        ) : null}
        <header className="topbar">
<div><span className="topbar-label">{t("top.workspace")}</span><h1>{view === "workshop" ? t("workshop.title") : view === "pc" ? t("nav.pc") : view === "music" ? t("nav.music") : view === "video" ? t("nav.video") : view === "cad" ? t("nav.cad") : view === "chat" ? (!hasEnabledProvider ? t("view.connectAI") : active?.title ?? t("view.newDialog")) : view === "providers" ? t("view.providers") : view === "tools" ? t("view.tools") : view === "documents" ? t("view.documents") : view === "setup" ? t("view.setup") : view === "monitor" ? t("view.monitor") : t("view.settings")}</h1></div>
          <div className="top-actions">
            {active ? <span className={`badge ${active.mode}`}>{active.mode === "local" ? "LOCAL ONLY" : "CLOUD"}</span> : null}
            {advanced ? (
              <div className="queue-anchor" ref={queueAnchorRef}>
                <button
                  ref={queueTriggerRef}
                  type="button"
                  className={`ghost queue-trigger ${queueOpen ? "active" : ""}`.trim()}
                  aria-haspopup="dialog"
                  aria-expanded={queueOpen}
                  aria-controls={queueOpen ? "queue-popover" : undefined}
                  onClick={() => setQueueOpen((open) => !open)}
                >
                  <Icon name="tools" size={16} />
                  <span className="action-label">{t("queue.button")}</span>
                  {queueCount > 0 ? <b className="queue-count" aria-label={t("queue.active", { count: queueCount })}>{queueCount}</b> : null}
                </button>
                {queueOpen ? (
                  <div id="queue-popover" className="queue-popover origin-popover" role="dialog" aria-label={t("queue.title")}>
                    <div className="queue-popover-heading">
                      <div><strong>{t("queue.title")}</strong><p>{t("queue.subtitle")}</p></div>
                      <button type="button" className="icon-button" aria-label={t("common.close")} onClick={() => { setQueueOpen(false); queueTriggerRef.current?.focus(); }}>×</button>
                    </div>
                    {tasks.length === 0 && comfyJobs.length === 0 ? <p className="queue-empty">{t("queue.empty")}</p> : (
                      <div className="queue-sections">
                        {tasks.length > 0 ? (
                          <section>
                            <h3>{t("queue.tasks")}</h3>
                            <div className="queue-items">
                              {tasks.slice(0, 4).map((task) => (
                                <article className="queue-item" key={`task-${task.id}`}>
                                  <div><span className="task-id">#{task.id}</span><span className={`task-status ${task.status}`}>{taskStatusLabel(task.status)}</span></div>
                                  <p>{task.goal}</p>
                                </article>
                              ))}
                            </div>
                          </section>
                        ) : null}
                        {comfyJobs.length > 0 ? (
                          <section>
                            <h3>{t("queue.generations")}</h3>
                            <div className="queue-items">
                              {comfyJobs.slice(0, 4).map((job) => (
                                <article className="queue-item" key={`job-${job.id}`}>
                                  <div><span className="task-id">#{job.id}</span><span className={`task-status ${job.status}`}>{comfyJobStatusLabel(job.status)}</span></div>
                                  <p>{job.label}</p>
                                </article>
                              ))}
                            </div>
                          </section>
                        ) : null}
                        {advanced ? <button type="button" className="secondary queue-open-tools" onClick={() => { setQueueOpen(false); setView("tools"); }}>{t("queue.open")}</button> : null}
                      </div>
                    )}
                  </div>
                ) : null}
              </div>
            ) : null}
            <button className="ghost help-toggle" aria-label={t("nav.help")} title={t("nav.help")} onClick={() => setOverlay("help")}><Icon name="help" size={16} /><span className="action-label">{t("nav.help")}</span></button>
            <button className="ghost theme-toggle" aria-label={theme === "dark" ? t("theme.toLight") : t("theme.toDark")} title={theme === "dark" ? t("theme.toLight") : t("theme.toDark")} onClick={() => setTheme(theme === "dark" ? "light" : "dark")}><Icon name={theme === "dark" ? "sun" : "moon"} size={16} /><span className="action-label">{theme === "dark" ? t("theme.toLight") : t("theme.toDark")}</span></button>
          </div>
        </header>

        {error ? <div className="alert error" role="alert"><strong>Ошибка</strong><span>{error}</span><button onClick={() => setError(null)}>×</button></div> : null}
        {notice ? <div className="alert success"><span>{notice}</span><button onClick={() => setNotice(null)}>×</button></div> : null}

        {view === "chat" && !hasEnabledProvider ? (
          <div className="page-scroll welcome">
            <div className="welcome-language">
              <label htmlFor="install-language"><Icon name="language" size={16} />{t("language.installLabel")}</label>
              <Select
                id="install-language"
                ariaLabel={t("language.choose")}
                value={locale}
                options={LANGUAGES.map((item) => ({ value: item.code, label: item.nativeName }))}
                onChange={(value) => setLocale(value as typeof locale)}
              />
            </div>
            <div className="welcome-hero">
              <div className="logo-hero"><img src={uawLogo} alt="UAW" /></div>
              <h2>{t("welcome.title")}</h2>
              <p>{t("welcome.subtitle")}</p>
            </div>
            <div className="wizard-grid">
              <article className="wizard-card">
                <span className="wizard-emoji">🖥️</span>
                <h3>{t("welcome.localTitle")}</h3>
                <p>{t("welcome.localText")}</p>
                <OllamaModels
                  catalog={modelCatalog}
                  selectedId={selectedLocalModel}
                  progress={modelPullProgress}
                  busyModel={modelBusy}
                  startingOllama={wizardBusy === "ollama" || wizardBusy === "install"}
                  installMissing={ollamaMissing}
                  installingOllama={wizardBusy === "install"}
                  installProgress={installProgress}
                  compact
                  onSelect={setSelectedLocalModel}
                  onStartOllama={() => void connectOllama()}
                  onInstallOllama={() => void installOllama()}
                  onPull={(entry) => void pullOllamaModel(entry)}
                  onCancel={(model) => void cancelModelPull(model)}
                  onUse={(model) => void useOllamaModel(model)}
                  onModelsChanged={() => void refreshModelCatalog().catch(() => undefined)}
                />
                <p className="wizard-hint">{t("welcome.localHintBefore")}<a href="https://ollama.com/download" target="_blank" rel="noreferrer">ollama.com</a>{t("welcome.localHintAfter")}</p>
              </article>
              <article className="wizard-card">
                <span className="wizard-emoji">☁️</span>
                <h3>{t("welcome.cloudTitle")}</h3>
                <p>{t("welcome.cloudText")}</p>
                <div className="preset-row">
                  {Object.entries(CLOUD_PRESETS).map(([id, item]) => (
                    <button key={id} type="button" className={cloudPreset === id ? "chip active" : "chip"} onClick={() => { setCloudPreset(id); setCloudModel(""); }}>{item.name}</button>
                  ))}
                </div>
                <label>{t("welcome.apiKey")}<input type="password" autoComplete="off" placeholder={t("welcome.keyPlaceholder")} value={cloudKey} onChange={(event) => setCloudKey(event.target.value)} /></label>
                <label>{t("welcome.model")}<input value={cloudModel} placeholder={CLOUD_PRESETS[cloudPreset].model} onChange={(event) => setCloudModel(event.target.value)} /></label>
                <button className="primary wide" onClick={() => void connectCloud()} disabled={wizardBusy === "cloud"}>
                  {wizardBusy === "cloud" ? t("welcome.connecting") : t("welcome.connectProvider", { provider: CLOUD_PRESETS[cloudPreset].name })}
                </button>
                <p className="wizard-hint">{t("welcome.keyHintBefore")}<a href={CLOUD_PRESETS[cloudPreset].keyUrl} target="_blank" rel="noreferrer">{CLOUD_PRESETS[cloudPreset].keyUrl.replace("https://", "")}</a>{t("welcome.keyHintAfter")}</p>
              </article>
            </div>
            {wizardNote ? <div className="wizard-note">{wizardNote}</div> : null}
            <p className="wizard-foot">{t("welcome.moreSetup")}</p>
          </div>
        ) : null}

        {view === "chat" && hasEnabledProvider ? (
          <div className="chat-surface content-surface">
            <div className="messages" aria-live="polite">
              {messages.length === 0 && !streaming ? <div className="empty-state"><div className="logo-empty"><img src={uawLogo} alt="UAW" /></div><h2>{t("chat.startTitle")}</h2><p>{t("chat.startText")}</p></div> : null}
              {messages.map((message) => (
                <article key={message.id} className={`message ${message.role} ${message.status}`}>
                  <div className="message-role">{message.role === "user" ? t("chat.you") : "UAW"}{message.status !== "complete" ? <span>{message.status}</span> : null}</div>
                  <div className="message-content">{message.content || (message.status === "error" ? t("chat.noAnswer") : "")}</div>
                  {message.error ? <details className="message-error"><summary>{t("chat.errorDetails")}</summary>{message.error}</details> : null}
                </article>
              ))}
              {streaming ? <article className="message assistant streaming"><div className="message-role">UAW <span>{t("chat.generating")}</span></div><div className="message-content">{streamingText || <span className="typing">{t("chat.waitingModel")}</span>}</div></article> : null}
            </div>

            {active ? (
              <details className="conversation-settings">
                <summary>{t("chat.dialogParams")}</summary>
                <div className="settings-grid">
                  <label>{t("chat.modelField")}<input value={editModel} onChange={(event) => setEditModel(event.target.value)} list={`models-${active.provider_id}`} /></label>
                  <label>{t("chat.maxTokens")}<input type="number" min="1" max="32768" value={editMaxTokens} onChange={(event) => setEditMaxTokens(Number(event.target.value))} /></label>
                  <label className="full">{t("chat.systemPrompt")}<textarea rows={3} value={editSystem} onChange={(event) => setEditSystem(event.target.value)} /></label>
                  <button className="secondary" onClick={() => void saveConversationSettings()} disabled={busyAction === "save-conversation"}>{t("chat.saveParams")}</button>
                </div>
                {active.provider_id ? <datalist id={`models-${active.provider_id}`}>{(modelsByProvider[active.provider_id] ?? []).map((name) => <option key={name} value={name} />)}</datalist> : null}
              </details>
            ) : null}

            <div className="composer-wrap">
              {attachments.length > 0 ? <div className="attachments">{attachments.map((file, index) => <span key={`${file.name}-${index}`}>{file.name}<button onClick={() => setAttachments((items) => items.filter((_, i) => i !== index))}>×</button></span>)}</div> : null}
              <div className={`composer-pill ${input.trim() || attachments.length > 0 ? "expanded" : ""}`.trim()}>
                <textarea
                  className="composer-input"
                  aria-label={active ? t("chat.messageFor", { model: active.model }) : t("chat.noConversation")}
                  value={input}
                  onChange={(event) => setInput(event.target.value)}
                  placeholder={active ? t("chat.messageFor", { model: active.model }) : t("chat.noConversation")}
                  onKeyDown={(event) => { if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); void sendMessage(); } }}
                />
                <div className="composer-controls" role="group" aria-label={t("chat.composerControls")}>
                  <label className="attach-button" title={t("chat.attachTitle")}>
                    <span aria-hidden="true">＋</span><span className="visually-hidden">{t("chat.attachTitle")}</span>
                    <input type="file" multiple accept=".txt,.md,.markdown,.csv,.json,.jsonl,.xml,.yaml,.yml,.log,.html,.css,.js,.jsx,.ts,.tsx,.py,.rs,.toml,.ini,.sql" onChange={(event) => void attachFiles(event.target.files)} />
                  </label>
                  <div className="segmented composer-mode" role="group" aria-label={t("chat.mode")}>
                    <button type="button" className={newMode === "local" ? "active" : ""} aria-pressed={newMode === "local"} onClick={() => switchMode("local")}>Local</button>
                    <button type="button" className={newMode === "cloud" ? "active" : ""} aria-pressed={newMode === "cloud"} onClick={() => switchMode("cloud")}>Cloud</button>
                  </div>
                  <Select
                    value={providerId === null ? "" : String(providerId)}
                    options={[
                      { value: "", label: t("chat.autoProvider") },
                      ...modeProviders.map((item) => ({ value: String(item.id), label: `${item.name} · ${item.default_model}` })),
                    ]}
                    onChange={(value) => setProviderId(Number(value) || null)}
                    ariaLabel={t("chat.provider")}
                    className="provider-select composer-model"
                  />
                  <ResponseStyleControl
                    value={active ? editTemperature : globalGeneration.temperature}
                    advanced={advanced}
                    disabled={busyAction === "response-style"}
                    onChange={persistResponseStyle}
                    onOpenHelp={() => setOverlay("help")}
                  />
                  <span className="composer-controls-spacer" />
                  {streaming ? <button type="button" className="danger composer-submit" onClick={() => void cancelGeneration()}>{t("chat.stop")}</button> : <button type="button" className="primary composer-submit" onClick={() => void sendMessage()} disabled={!input.trim() && attachments.length === 0}>{t("chat.send")}</button>}
                </div>
              </div>
              <small className="composer-hint">{t("chat.composerHint")}</small>
            </div>
          </div>
        ) : null}

        {view === "providers" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>{t("providers.title")}</h2><p>{t("providers.subtitle")}</p></div><button className="primary" onClick={() => startEditProvider()}>{t("providers.add")}</button></div>
            <OllamaModels
              catalog={modelCatalog}
              selectedId={selectedLocalModel}
              progress={modelPullProgress}
              busyModel={modelBusy}
              startingOllama={wizardBusy === "ollama"}
              installMissing={ollamaMissing}
              installingOllama={wizardBusy === "install"}
              installProgress={installProgress}
              onSelect={setSelectedLocalModel}
              onStartOllama={() => void connectOllama()}
              onInstallOllama={() => void installOllama()}
              onPull={(entry) => void pullOllamaModel(entry)}
              onCancel={(model) => void cancelModelPull(model)}
              onUse={(model) => void useOllamaModel(model)}
              onModelsChanged={() => void refreshModelCatalog().catch(() => undefined)}
            />
            <div className="provider-grid">
              {providers.map((item) => (
                <article className="card provider-card" key={item.id}>
                  <div className="card-top"><span className={`badge ${item.mode}`}>{item.mode}</span><span className="muted">{item.kind}</span></div>
                  <h3>{item.name}</h3><p className="mono">{item.base_url}</p>
                  <dl><dt>{t("providers.defaultModel")}</dt><dd>{item.default_model}</dd><dt>{t("providers.secret")}</dt><dd>{item.has_api_key ? t("providers.dpapiSaved") : t("providers.notSet")}</dd><dt>{t("providers.state")}</dt><dd>{item.enabled ? t("providers.enabled") : t("providers.disabled")}</dd></dl>
                  <div className="card-actions"><button onClick={() => startEditProvider(item)}>{t("common.edit")}</button><button onClick={() => void testProvider(item.id)} disabled={busyAction === `test-${item.id}`}>{t("common.check")}</button><button onClick={() => void loadModels(item.id)} disabled={busyAction === `models-${item.id}`}>{t("common.models")}</button><button className="danger-text" onClick={() => void deleteProvider(item.id)}>{t("common.delete")}</button></div>
                  {(modelsByProvider[item.id]?.length ?? 0) > 0 ? <div className="model-list">{modelsByProvider[item.id].slice(0, 12).map((name) => <span key={name}>{name}</span>)}</div> : null}
                </article>
              ))}
            </div>
            <form className="panel provider-form" onSubmit={(event) => { event.preventDefault(); void saveProvider(); }}>
              <div className="section-heading"><div><h2>{providerForm.id ? t("providers.editTitle") : t("providers.newTitle")}</h2><p>{t("providers.formSubtitle")}</p></div></div>
              <div className="settings-grid">
                <label>{t("providers.name")}<input required value={providerForm.name} onChange={(e) => setProviderForm({ ...providerForm, name: e.target.value })} /></label>
                <label>{t("providers.mode")}<Select value={providerForm.mode} options={[{ value: "local", label: "Local" }, { value: "cloud", label: "Cloud" }]} onChange={(value) => { const mode = value as Mode; setProviderForm({ ...providerForm, mode, kind: mode === "local" ? "ollama" : "openai_compatible", base_url: mode === "local" ? "http://127.0.0.1:11434" : "https://api.openai.com/v1" }); }} /></label>
                <label>{t("providers.type")}<Select value={providerForm.kind} options={[{ value: "ollama", label: "Ollama" }, { value: "openai_compatible", label: "OpenAI-compatible" }]} onChange={(value) => setProviderForm({ ...providerForm, kind: value as ProviderKind })} /></label>
                <label>{t("providers.baseUrl")}<input required value={providerForm.base_url} onChange={(e) => setProviderForm({ ...providerForm, base_url: e.target.value })} /></label>
                <label>{t("providers.defaultModelField")}<input required value={providerForm.default_model} onChange={(e) => setProviderForm({ ...providerForm, default_model: e.target.value })} /></label>
                <label>{t("providers.apiKey")} {providerForm.id ? t("providers.keyKeep") : ""}<input type="password" autoComplete="off" value={providerForm.api_key} onChange={(e) => setProviderForm({ ...providerForm, api_key: e.target.value })} /></label>
                <label className="checkbox"><input type="checkbox" checked={providerForm.enabled} onChange={(e) => setProviderForm({ ...providerForm, enabled: e.target.checked })} /> {t("providers.providerEnabled")}</label>
              </div>
              <div className="form-actions"><button className="primary" type="submit" disabled={busyAction === "save-provider"}>{t("common.save")}</button><button type="button" onClick={() => startEditProvider()}>{t("common.clear")}</button></div>
            </form>
          </div>
        ) : null}

        {view === "settings" ? (
          <div className="page-scroll">
            <div className="panel narrow language-panel">
              <div className="language-row">
                <div><h2>{t("language.settingsTitle")}</h2><p>{t("language.settingsText")}</p></div>
                <div className="language-control"><Icon name="language" size={17} /><Select ariaLabel={t("language.label")} value={locale} options={LANGUAGES.map((item) => ({ value: item.code, label: item.nativeName }))} onChange={(value) => setLocale(value as typeof locale)} /></div>
              </div>
            </div>
            <div className="panel narrow storage-location-panel">
              <div className="section-heading">
                <div><h2>{t("storage.title")}</h2><p>{t("storage.text")}</p></div>
                {storageLocation ? <span className="status-pill">{t(`storage.source.${storageLocation.source}`)}</span> : null}
              </div>
              {!storageLocation ? <p className="music-hint">{t("storage.loading")}</p> : (
                <>
                  <dl className="music-facts storage-facts">
                    <div><dt>{t("storage.activeLabel")}</dt><dd data-storage="active-root">{storageLocation.active_root}</dd></div>
                    <div><dt>{t("storage.defaultLabel")}</dt><dd>{storageLocation.program_dir}</dd></div>
                    <div><dt>{t("storage.manualLabel")}</dt><dd>{storageLocation.manual_root ?? t("storage.manualNone")}</dd></div>
                    {storageLocation.restart_required ? <div><dt>{t("storage.pendingLabel")}</dt><dd>{storageLocation.pending_root}</dd></div> : null}
                  </dl>
                  <StorageSpaceSummary refreshKey={`${storageLocation.active_root}|${storageLocation.pending_root}`} />
                  {storageLocation.warning ? <p className="music-job-error" role="alert">{storageLocation.warning}</p> : null}
                  {storageLocation.source === "legacy" ? <p className="music-hint">{t("storage.legacyHint")}</p> : null}
                  {storageLocation.source === "environment" ? <p className="music-hint">{t("storage.envHint")}</p> : null}
                  {storageLocation.restart_required ? <p className="music-hint" role="status"><strong>{t("storage.restartNotice")}</strong></p> : null}
                  <p className="music-hint">{t("storage.hint")}</p>
                  <div className="form-actions">
                    <button className="secondary" type="button" disabled={busyAction !== null || storageLocation.source === "environment"} onClick={() => void chooseStorageLocation()}>{busyAction === "storage-location" ? t("storage.saving") : t("storage.choose")}</button>
                    {storageLocation.manual_root ? <button className="secondary" type="button" disabled={busyAction !== null || storageLocation.source === "environment"} onClick={() => void requestStorageChange(null)}>{t("storage.reset")}</button> : null}
                    {storageLocation.source === "legacy" ? <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void requestStorageChange(storageLocation.program_dir)}>{t("storage.useProgram")}</button> : null}
                    {storageLocation.restart_required ? <button className="primary" type="button" disabled={busyAction !== null} onClick={() => void restartForStorageLocation()}>{t("storage.restartNow")}</button> : null}
                  </div>
                  {storageMigrationPlan ? (
                    <div className="storage-plan" role="group" aria-label={t("storage.migration.planTitle")}>
                      <h3>{t("storage.migration.planTitle")}</h3>
                      <dl className="music-facts storage-facts">
                        <div><dt>{t("storage.migration.fromLabel")}</dt><dd>{storageMigrationPlan.source_root}</dd></div>
                        <div><dt>{t("storage.migration.toLabel")}</dt><dd>{storageMigrationPlan.target_root}</dd></div>
                        {storageMigrationPlan.possible ? <div><dt>{t("storage.migration.sizeLabel")}</dt><dd>{formatBackupSize(storageMigrationPlan.total_bytes)} · {t("storage.migration.filesCount", { count: storageMigrationPlan.total_files })}</dd></div> : null}
                        {storageMigrationPlan.possible && storageMigrationPlan.free_bytes !== null ? <div><dt>{t("storage.migration.freeLabel")}</dt><dd>{formatBackupSize(storageMigrationPlan.free_bytes)}</dd></div> : null}
                      </dl>
                      {storageMigrationPlan.possible ? <p className="music-hint">{t("storage.migration.planText")}</p> : <p className="music-job-error" role="alert">{storageMigrationPlan.reasons.join(" ")}</p>}
                      {storageMigrationPlan.possible && storageMigrationPlan.ollama_present ? (
                        storageMigrationPlan.ollama_running
                          ? <p className="music-hint">{t("storage.migration.ollamaRunning", { size: formatBackupSize(storageMigrationPlan.ollama_bytes) })}</p>
                          : <p className="music-hint">{t("storage.migration.ollamaPlanned", { size: formatBackupSize(storageMigrationPlan.ollama_bytes) })}</p>
                      ) : null}
                      <div className="form-actions">
                        {storageMigrationPlan.possible ? <button className="primary" type="button" disabled={busyAction !== null} onClick={() => void runStorageMigration()}>{busyAction === "storage-migration" ? t("storage.migration.copyingLabel") : t("storage.migration.start")}</button> : null}
                        <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void switchStorageWithoutMigration()}>{t("storage.migration.switchOnly")}</button>
                        <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => { setStorageMigrationPlan(null); }}>{t("common.cancel")}</button>
                      </div>
                    </div>
                  ) : null}
                  {busyAction === "storage-migration" || busyAction === "storage-rollback" ? (
                    <div className="storage-progress" role="status">
                      <p className="music-hint">{t("storage.migration.copyingLabel")}</p>
                      <progress value={storageMigrationProgress?.copied_bytes ?? 0} max={Math.max(1, storageMigrationProgress?.total_bytes ?? 1)} />
                      <p className="music-hint">{formatBackupSize(storageMigrationProgress?.copied_bytes ?? 0)} / {formatBackupSize(storageMigrationProgress?.total_bytes ?? 0)} · {t("storage.migration.filesDone", { done: storageMigrationProgress?.copied_files ?? 0, total: storageMigrationProgress?.total_files ?? 0 })}</p>
                      {storageMigrationProgress?.current ? <p className="music-hint storage-current">{storageMigrationProgress.current}</p> : null}
                    </div>
                  ) : null}
                  {storageMigrationJournal ? (
                    <div className="storage-journal" role="status" data-migration-phase={storageMigrationJournal.phase}>
                      <h3>{t("storage.migration.journalTitle")}</h3>
                      <p>{storageMigrationPhaseText(storageMigrationJournal)}</p>
                      {storageMigrationJournal.cleanup_errors.length > 0 ? (
                        <div>
                          <ul className="cleanup-list">{storageMigrationJournal.cleanup_errors.map((message, index) => <li key={index}>{message}</li>)}</ul>
                          <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void retryStorageCleanup()}>{t("storage.migration.retryCleanup")}</button>
                        </div>
                      ) : null}
                      {storageMigrationJournal.ollama && storageMigrationJournal.ollama.state === "skipped_running" ? (
                        <div>
                          <p className="music-hint">{t("storage.migration.ollamaStillRunning")}</p>
                          <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void retryStorageOllama()}>{t("storage.migration.retryOllama")}</button>
                        </div>
                      ) : null}
                      {storageMigrationJournal.phase === "completed" && storageMigrationJournal.direction === "move" ? (
                        storageRollbackConfirm ? (
                          <div className="storage-rollback-confirm" role="alertdialog" aria-label={t("storage.migration.rollbackConfirmTitle")}>
                            <p className="music-hint">{t("storage.migration.rollbackConfirmText", { target: storageMigrationJournal.source_root })}</p>
                            <div className="form-actions">
                              <button className="primary" type="button" disabled={busyAction !== null} onClick={() => void runStorageRollback()}>{t("storage.migration.rollbackConfirmButton")}</button>
                              <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => setStorageRollbackConfirm(false)}>{t("common.cancel")}</button>
                            </div>
                          </div>
                        ) : (
                          <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => setStorageRollbackConfirm(true)}>{t("storage.migration.rollback")}</button>
                        )
                      ) : null}
                      {storageMigrationJournal.phase === "completed" || storageMigrationJournal.phase === "rolled_back" || storageMigrationJournal.phase === "failed" ? (
                        <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void dismissStorageJournal()}>{t("storage.migration.dismiss")}</button>
                      ) : null}
                    </div>
                  ) : null}
                </>
              )}
            </div>
            <div className="panel narrow storage-cleanup-panel">
              <div className="section-heading">
                <div><h2>{t("cleanup.title")}</h2><p>{t("cleanup.text")}</p></div>
                {storageInventory ? <span className="status-pill">{formatBackupSize(storageInventory.total_bytes)}</span> : null}
              </div>
              <p className="music-hint">{t("cleanup.hint")}</p>
              <div className="form-actions">
                <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void scanStorageInventory()}>{busyAction === "storage-inventory" ? t("cleanup.scanning") : t("cleanup.scan")}</button>
                {storageInventory && storageInventory.candidates.length > 0 ? <button className="secondary" type="button" disabled={busyAction !== null || selectedCleanupIds.length === 0} onClick={() => setStorageInventoryConfirm(true)}>{t("cleanup.removeSelected", { count: selectedCleanupIds.length, size: formatBackupSize(selectedCleanupBytes) })}</button> : null}
              </div>
              {storageInventory ? (
                <>
                  <p className="music-hint">{t("cleanup.summary", { files: storageInventory.total_files, size: formatBackupSize(storageInventory.total_bytes) })}</p>
                  {storageInventory.candidates.length === 0 ? <p className="music-hint">{t("cleanup.nothing")}</p> : (
                    <ul className="cleanup-list">
                      {storageInventory.candidates.map((candidate) => (
                        <li key={candidate.id}>
                          <label className="checkbox cleanup-item">
                            <input type="checkbox" checked={Boolean(storageInventorySelection[candidate.id])} onChange={(event) => setStorageInventorySelection((current) => ({ ...current, [candidate.id]: event.target.checked }))} />
                            <span>
                              <strong>{candidate.id}</strong>
                              <small>{t("cleanup.category." + candidate.category)} · {formatBackupSize(candidate.bytes)} · {candidate.reason}</small>
                            </span>
                          </label>
                        </li>
                      ))}
                    </ul>
                  )}
                  {storageInventory.duplicates.length > 0 ? (
                    <div className="cleanup-duplicates">
                      <h3>{t("cleanup.duplicatesTitle")}</h3>
                      <p className="music-hint">{t("cleanup.duplicatesText", { size: formatBackupSize(storageInventory.duplicates_wasted_bytes), count: storageInventory.duplicates.length })}</p>
                      <ul className="cleanup-list">
                        {storageInventory.duplicates.map((group, index) => (
                          <li key={index}><strong>{formatBackupSize(group.bytes)}</strong> · {group.files.join(", ")}</li>
                        ))}
                      </ul>
                    </div>
                  ) : null}
                </>
              ) : null}
              {storageInventoryConfirm ? (
                <div className="cleanup-confirm" role="alertdialog" aria-label={t("cleanup.confirmTitle")}>
                  <p>{t("cleanup.confirmText", { count: selectedCleanupIds.length, size: formatBackupSize(selectedCleanupBytes) })}</p>
                  <div className="form-actions">
                    <button className="primary" type="button" disabled={busyAction !== null} onClick={() => void cleanStorageInventory()}>{t("cleanup.confirmButton")}</button>
                    <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => setStorageInventoryConfirm(false)}>{t("common.cancel")}</button>
                  </div>
                </div>
              ) : null}
              {storageInventoryReport ? (
                <p className="music-hint" role="status">{t("cleanup.report", { removed: storageInventoryReport.removed.length, size: formatBackupSize(storageInventoryReport.freed_bytes) })}{storageInventoryReport.failed.length > 0 ? " " + t("cleanup.reportFailed", { count: storageInventoryReport.failed.length }) + " " + storageInventoryReport.failed.join("; ") : ""}</p>
              ) : null}
            </div>
            <div className="panel narrow appearance-panel">
              <div className="section-heading">
                <div><h2>{t("settings.appearanceTitle")}</h2><p>{t("settings.appearanceText")}</p></div>
              </div>
              <div className="appearance-options">
                <label className="switch-row setting-switch">
                  <input type="checkbox" checked={highContrast} onChange={(event) => setHighContrast(event.target.checked)} />
                  <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
                  <span><strong>{t("settings.highContrast")}</strong><small>{t("settings.highContrastHint")}</small></span>
                </label>
                <label className="switch-row setting-switch">
                  <input type="checkbox" checked={reduceTransparency} onChange={(event) => setReduceTransparency(event.target.checked)} />
                  <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
                  <span><strong>{t("settings.reduceTransparency")}</strong><small>{t("settings.reduceTransparencyHint")}</small></span>
                </label>
                <label className="switch-row setting-switch">
                  <input type="checkbox" checked={calmMotion} onChange={(event) => setCalmMotion(event.target.checked)} />
                  <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
                  <span><strong>{t("settings.calmMotion")}</strong><small>{t("settings.calmMotionHint")}</small></span>
                </label>
              </div>
            </div>
            <div className="panel narrow permissions-panel">
              <div className="section-heading">
                <div><h2>{t("permissions.title")}</h2><p>{t("permissions.intro")}</p></div>
                <span className="status-pill">{permissionModeLabel(permissionMode)}</span>
              </div>
              <div className="permission-options" role="radiogroup" aria-label={t("permissions.title")}>
                {PERMISSION_MODES.map((mode) => (
                  <button
                    key={mode}
                    type="button"
                    role="radio"
                    aria-checked={permissionMode === mode}
                    className={`permission-choice ${permissionMode === mode ? "selected" : ""}`.trim()}
                    disabled={busyAction === "permission-mode"}
                    onClick={() => void savePermissionMode(mode)}
                  >
                    <span className="permission-choice-mark" aria-hidden="true"><span /></span>
                    <span className="permission-choice-copy">
                      <strong>{t(`permissions.mode.${mode}`)}</strong>
                      <small>{t(`permissions.mode.${mode}Desc`)}</small>
                    </span>
                  </button>
                ))}
              </div>
              <p className="permission-note">{t("permissions.fixedNote")}</p>
            </div>
            <div className="panel narrow notification-panel">
              <div>
                <h2>{t("settings.notificationsTitle")}</h2>
                <p>{t("settings.notificationsText")}</p>
              </div>
              <div className="notification-options">
                <label className="switch-row setting-switch">
                  <input type="checkbox" checked={notificationsEnabled} onChange={(event) => setNotificationsEnabled(event.target.checked)} />
                  <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
                  <span>{t("settings.notificationsEnabled")}</span>
                </label>
                <label className="switch-row setting-switch">
                  <input type="checkbox" checked={notificationSound} disabled={!notificationsEnabled} onChange={(event) => setNotificationSound(event.target.checked)} />
                  <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
                  <span>{t("settings.notificationSound")}</span>
                </label>
                <button className="secondary" type="button" disabled={!notificationsEnabled} onClick={() => {
                  notify("success", t("notify.testTitle"), t("notify.testText"));
                }}>{t("settings.testNotification")}</button>
              </div>
            </div>
            {advanced ? (
              <div className="panel narrow update-panel">
                <div>
                  <h2>{t("updates.title")}</h2>
                  <p>{t("appUpdate.overview")}</p>
                </div>
                <section className="update-group app-update-group">
                  <div className="section-heading">
                    <div>
                      <h3>{t("appUpdate.title")}</h3>
                      <p className="muted small">{appUpdateStatus ? <>{t("appUpdate.current", { version: appUpdateStatus.current_version })} {APP_INFO.releaseChannel === "openBeta" ? <span className="badge warning">{t("appUpdate.openBeta")}</span> : null}</> : t("appUpdate.loading")}</p>
                    </div>
                    <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void checkAppUpdate()}>
                      {busyAction === "app-update-check" ? t("appUpdate.checking") : t("appUpdate.check")}
                    </button>
                  </div>
                  {appUpdateProgress ? (
                    <div className="backup-progress app-update-progress" role="status">
                      <div className="backup-progress-head">
                        <span>{appUpdateProgress.phase === "installing" ? t("appUpdate.verifying") : t("appUpdate.downloading")}</span>
                        {appUpdateProgress.total_bytes ? <strong>{Math.min(100, Math.round((appUpdateProgress.downloaded_bytes / appUpdateProgress.total_bytes) * 100))}%</strong> : null}
                      </div>
                      <div className="backup-progress-track">
                        <span style={{ width: appUpdateProgress.phase === "installing" ? "100%" : appUpdateProgress.total_bytes ? `${Math.min(100, Math.round((appUpdateProgress.downloaded_bytes / appUpdateProgress.total_bytes) * 100))}%` : "18%" }} />
                      </div>
                      <small>{appUpdateProgress.phase === "installing"
                        ? t("appUpdate.installingHint")
                        : appUpdateProgress.total_bytes
                          ? t("appUpdate.progressBytes", { downloaded: formatSize(appUpdateProgress.downloaded_bytes), total: formatSize(appUpdateProgress.total_bytes) })
                          : t("appUpdate.downloadingUnknown", { downloaded: formatSize(appUpdateProgress.downloaded_bytes) })}</small>
                    </div>
                  ) : appUpdateStatus?.available_version ? (
                    <div className="app-update-available">
                      <p><strong>{t("appUpdate.available", { version: appUpdateStatus.available_version })}</strong></p>
                      {appUpdateStatus.notes ? <div className="app-update-notes"><span className="muted small">{t("appUpdate.notes")}</span><p>{appUpdateStatus.notes}</p></div> : null}
                      <div className="form-actions">
                        <button className="primary" type="button" disabled={busyAction !== null} onClick={() => void installAppUpdate()}>
                          {busyAction === "app-update-install" ? t("appUpdate.installing") : t("appUpdate.install")}
                        </button>
                      </div>
                      <p className="muted small">{t("appUpdate.keepData")}</p>
                    </div>
                  ) : appUpdateStatus?.last_error ? (
                    <p className="muted small" role="alert">{t(appUpdateErrorKey(appUpdateStatus.last_error))}</p>
                  ) : (
                    <p className="muted small">{appUpdateStatus?.checked_at_unix_ms ? t("appUpdate.upToDate") : t("appUpdate.idle")}</p>
                  )}
                  {appUpdateStatus?.checked_at_unix_ms && !appUpdateProgress ? (
                    <p className="muted small">{t("appUpdate.lastChecked")}: {new Date(appUpdateStatus.checked_at_unix_ms).toLocaleString(localeTag, { dateStyle: "medium", timeStyle: "short" })}</p>
                  ) : null}
                </section>
                <section className="update-group">
                  <div className="section-heading">
                    <div><h3>{t("updates.componentsTitle")}</h3><p>{t("updates.text")}</p></div>
                    {catalogStatus?.source_configured ? (
                      <button className="secondary" type="button" disabled={busyAction === "catalog-check"} onClick={() => void checkCatalogUpdates()}>
                        {busyAction === "catalog-check" ? t("updates.checking") : t("updates.check")}
                      </button>
                    ) : null}
                  </div>
                  {!catalogStatus ? null : !catalogStatus.source_configured ? (
                    <p className="muted small">{t("updates.notConfigured")}</p>
                  ) : (
                    <>
                      <p className="muted small">
                        {catalogStatus.last_error
                          ? t(catalogErrorKey(catalogStatus.last_error))
                          : catalogStatus.updates.length > 0
                            ? t("updates.found", { count: catalogStatus.updates.length })
                            : catalogStatus.catalog_version > 0
                              ? t("updates.upToDate")
                              : t("updates.ready")}
                      </p>
                      {catalogStatus.checked_at_unix_ms ? (
                        <p className="muted small">{t("updates.lastChecked")}: {new Date(catalogStatus.checked_at_unix_ms).toLocaleString(localeTag, { dateStyle: "medium", timeStyle: "short" })}</p>
                      ) : null}
                    </>
                  )}
                </section>
              </div>
            ) : null}
            <form className="panel narrow" onSubmit={(event) => { event.preventDefault(); void saveGenerationSettings(); }}>
              <h2>{t("settings.generationTitle")}</h2><p>{t("settings.generationText")}</p>
              <div className="settings-grid">
                <label>{t("settings.maxTokens")}<input type="number" min="1" max="32768" value={globalGeneration.max_tokens} onChange={(e) => setGlobalGeneration({ ...globalGeneration, max_tokens: Number(e.target.value) })} /></label>
              </div>
              <button className="primary" type="submit">{t("settings.save")}</button>
            </form>
            <div className="panel narrow backup-panel">
              <div className="section-heading backup-heading">
                <div><h2>{t("settings.backupTitle")}</h2><p>{t("settings.backupText")}</p></div>
                <div className="backup-heading-actions">
                  <button className="secondary" type="button" disabled={busyAction !== null} onClick={() => void chooseImportBackup()}>
                    <Icon name="import" size={16} />{busyAction === "backup-preview" ? t("backup.preparingImport") : t("backup.import")}
                  </button>
                  <button className="primary" type="button" disabled={busyAction !== null} onClick={() => void createBackup()}>
                    <Icon name="backup" size={16} />{busyAction === "backup-create" ? t("backup.creating") : t("backup.create")}
                  </button>
                </div>
              </div>
              <div className="backup-list" role="list">
                {backups.length === 0 ? (
                  <div className="backup-empty"><Icon name="backup" size={20} /><span>{t("backup.empty")}</span></div>
                ) : backups.map((backup) => (
                  <div className={`backup-row ${backup.valid ? "" : "invalid"}`.trim()} role="listitem" key={backup.id}>
                    <span className="backup-row-icon" aria-hidden="true"><Icon name="backup" size={17} /></span>
                    <div className="backup-row-copy">
                      <strong>{formatBackupDate(backup.created_at_unix_ms)}</strong>
                      <span>{formatBackupSize(backup.size_bytes)}{backup.valid ? "" : ` · ${t("backup.invalid")}`}</span>
                    </div>
                    <div className="backup-row-actions">
                      <button className="secondary" type="button" disabled={!backup.valid || busyAction !== null} onClick={() => openExportDialog(backup)}>
                        <Icon name="export" size={15} />{t("backup.export")}
                      </button>
                      <button className="secondary" type="button" disabled={!backup.valid || busyAction !== null} onClick={() => void restoreBackup(backup)}>
                        {busyAction === `backup-restore:${backup.id}` || busyAction === "backup-restart" ? t("backup.restoring") : t("backup.restore")}
                      </button>
                    </div>
                  </div>
                ))}
              </div>
              <p className="backup-note"><Icon name="info" size={15} /><span>{t("backup.note")}</span></p>
            </div>
          </div>
        ) : null}

        {view === "workshop" ? <div className="page-scroll workshop-page"><Workshop seasonal={winterSeason} onOpenSetup={() => setView("setup")} /></div> : view === "pc" ? <div className="page-scroll"><PcControl /></div> : view === "music" ? <div className="page-scroll"><MusicStudio /></div> : view === "video" ? <div className="page-scroll"><VideoStudio /></div> : view === "cad" ? <div className="page-scroll"><CadStudio /></div> : view === "tools" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>{t("tools.title")}</h2><p>{t("tools.subtitle")}</p></div></div>
            <div className="provider-grid">
              {tools.map((item) => <article className="card" key={item.name}><div className="card-top"><strong>{item.name}</strong><span className={`badge ${item.permission === "allow" ? "local" : item.permission === "deny" ? "cloud" : ""}`}>{permissionBadgeLabel(item.permission)}</span></div><p>{item.description}</p></article>)}
            </div>
            <form className="panel provider-form" onSubmit={(event) => { event.preventDefault(); void invokeTool(); }}>
              <h2>{t("tools.invokeTitle")}</h2>
              <div className="settings-grid">
                <label>{t("tools.tool")}<Select value={toolName} options={tools.map((item) => ({ value: item.name, label: item.name }))} onChange={(value) => { setToolName(value); setPendingTool(null); setToolResult(""); }} /></label>
                <label>{t("tools.path")}<input value={toolPath} placeholder={t("tools.pathPlaceholder")} onChange={(event) => setToolPath(event.target.value)} /></label>
                <label className="full">{t("tools.content")}<textarea rows={7} value={toolContent} onChange={(event) => setToolContent(event.target.value)} /></label>
              </div>
              <button className="primary" type="submit" disabled={busyAction === "tool"}>{t("common.run")}</button>
              {pendingTool ? <div className="confirm-box"><strong>{pendingTool.message}</strong><p>{t("tools.confirmNote")}</p><div className="form-actions"><button className="primary" type="button" onClick={() => void confirmTool(true)} disabled={busyAction === "tool-confirm"}>{t("common.confirm")}</button><button className="danger" type="button" onClick={() => void confirmTool(false)} disabled={busyAction === "tool-confirm"}>{t("common.reject")}</button></div></div> : null}
              {toolResult ? <pre className="result-view">{toolResult}</pre> : null}
            </form>
            <div className="panel"><h2>{t("tools.auditTitle")}</h2><div className="audit-list">{toolAudit.length === 0 ? <p>{t("tools.auditEmpty")}</p> : toolAudit.map((item) => <div key={item.id}><span>{new Date(item.created_at_unix_ms).toLocaleTimeString(localeTag)}</span><strong>{item.tool}</strong><code>{item.status}</code><em>{item.target_path ?? "—"}</em></div>)}</div></div>
            <div className="panel"><div className="section-heading"><div><h2>{t("tools.mcpTitle")}</h2><p>{t("tools.mcpSubtitle")}</p></div></div>
              <div className="provider-grid">{mcpServers.map((server) => <article className="card" key={server.id}><h3>{server.name}</h3><p className="mono">{server.command} {server.args.join(" ")}</p><button onClick={() => void discoverMcp(server.id)} disabled={busyAction === `mcp-${server.id}`}>{t("tools.discover")}</button>{busyAction === `mcp-${server.id}` ? <button className="danger" onClick={() => void cancelMcp(server.id)}>{t("common.cancelOperation")}</button> : null}</article>)}</div>
              <form className="settings-grid" onSubmit={(event) => { event.preventDefault(); void saveMcp(); }}><label>{t("tools.mcpName")}<input value={mcpName} onChange={(event) => setMcpName(event.target.value)} required /></label><label>{t("tools.mcpCommand")}<input value={mcpCommand} onChange={(event) => setMcpCommand(event.target.value)} required /></label><label>{t("tools.mcpArgs")}<input value={mcpArgs} onChange={(event) => setMcpArgs(event.target.value)} /></label><button className="secondary" type="submit" disabled={busyAction === "mcp-save"}>{t("tools.addMcp")}</button></form>
              {mcpResult ? <pre className="result-view">{mcpResult}</pre> : null}
            </div>
            <div className="panel task-panel"><div className="section-heading"><div><h2>{t("tools.tasksTitle")}</h2><p>{t("tools.tasksSubtitle")}</p></div></div>
              <div className="composer"><textarea value={taskGoal} onChange={(event) => setTaskGoal(event.target.value)} placeholder={t("tools.taskPlaceholder")} /><button className="primary" onClick={() => void createTask()} disabled={busyAction === "task-create" || !taskGoal.trim()}>{t("tools.plan")}</button></div>
              {tasks.length === 0 ? <p className="task-empty">{t("tasks.empty")}</p> : <div className="task-list">
                {tasks.map((task) => <article className="task-row" key={task.id}>
                  <div className="task-row-head">
                    <span className="task-id">#{task.id}</span>
                    <span className={`task-status ${task.status}`}>{taskStatusLabel(task.status)}</span>
                    {task.recovery_pending ? <span className="task-recovery">{t("tasks.recovering")}</span> : task.recovery_count > 0 ? <span className="task-recovery">{t("tasks.recoveryCount", { count: task.recovery_count })}</span> : null}
                    <time>{new Date(task.updated_at_unix_ms).toLocaleString(localeTag, { dateStyle: "short", timeStyle: "short" })}</time>
                  </div>
                  <h3>{task.goal}</h3>
                  {task.status === "awaiting_confirmation" && taskPendingDetail(task) ? <code className="task-pending">{taskPendingDetail(task)}</code> : null}
                  {task.error ? <p className="task-error">{task.error}</p> : null}
                  <div className="task-actions">
                    {task.status === "awaiting_confirmation" ? <><button className="primary" onClick={() => void confirmTask(task.id, true)} disabled={busyAction === `task-${task.id}`}>{t("common.confirm")}</button><button className="danger" onClick={() => void confirmTask(task.id, false)} disabled={busyAction === `task-${task.id}`}>{t("common.reject")}</button></> : null}
                    {["planning", "planned", "running"].includes(task.status) ? <button onClick={() => void cancelTask(task.id)}>{t("common.cancel")}</button> : null}
                    {task.status === "failed" ? (taskHasSteps(task)
                      ? <button className="primary" onClick={() => void resumeTask(task.id)} disabled={busyAction === `task-${task.id}`}>{t("tasks.resume")}</button>
                      : <button className="primary" onClick={() => void retryTaskPlanning(task.id)} disabled={busyAction === `task-${task.id}`}>{t("tasks.retryPlanning")}</button>) : null}
                  </div>
                </article>)}
              </div>}
            </div>
          </div>
        ) : null}

        {view === "documents" ? (
          <div className="page-scroll">
              <div className="panel project-files-panel">
              <div className="section-heading">
                <div><h2>{t("files.title")}</h2><p>{t("files.subtitle")}</p></div>
                <button type="button" onClick={() => void loadProjectEntries(projectFolder)} disabled={projectBusy !== null}>{t("common.update")}</button>
              </div>
              <p className={"file-access-note " + permissionMode}>
                {permissionMode === "read_only" ? t("files.readOnlyNote") : permissionMode === "auto_project" ? t("files.autoNote") : t("files.confirmNote")}
              </p>
              <div className="file-toolbar">
                <nav className="file-breadcrumbs" aria-label={t("files.location")}>
                  <button type="button" className={projectFolder === "" ? "current" : ""} aria-current={projectFolder === "" ? "page" : undefined} onClick={() => navigateProject("")}>{t("files.root")}</button>
                  {projectFolder.split("/").filter(Boolean).map((segment, index, segments) => {
                    const folder = segments.slice(0, index + 1).join("/");
                    const current = index === segments.length - 1;
                    return (
                      <span className="file-crumb-part" key={folder}>
                        <span aria-hidden="true">/</span>
                        <button type="button" className={current ? "current" : ""} aria-current={current ? "page" : undefined} onClick={() => navigateProject(folder)}>{segment}</button>
                      </span>
                    );
                  })}
                </nav>
                <span className="file-toolbar-spacer" />
                {permissionMode !== "read_only" ? (
                  <>
                    <button type="button" className="secondary" onClick={startNewProjectFile} disabled={projectBusy !== null}>{t("files.newFile")}</button>
                    <button type="button" className="secondary" onClick={toggleNewProjectFolder} disabled={projectBusy !== null}>{t("files.newFolder")}</button>
                  </>
                ) : null}
              </div>
              {projectCreate === "folder" && permissionMode !== "read_only" ? (
                <form className="file-create-form" onSubmit={(event) => { event.preventDefault(); void createProjectFolder(); }}>
                  <input autoFocus value={projectNewName} onChange={(event) => setProjectNewName(event.target.value)} placeholder={t("files.folderNamePlaceholder")} aria-label={t("files.folderName")} maxLength={120} />
                  <button className="primary" type="submit" disabled={projectBusy !== null}>{t("files.createFolder")}</button>
                  <button type="button" onClick={() => { setProjectCreate(null); setProjectNewName(""); }}>{t("common.cancel")}</button>
                </form>
              ) : null}
              {projectNote ? <p className="file-note success" role="status">{projectNote}</p> : null}
              {projectError ? <div className="file-note error" role="alert"><span>{projectError}</span><button type="button" aria-label={t("common.close")} onClick={() => setProjectError(null)}>×</button></div> : null}
              {projectBusy === "list" && projectEntries.length === 0 ? (
                <p className="file-empty">{t("files.loading")}</p>
              ) : projectEntries.length === 0 ? (
                <p className="file-empty">{t("files.empty")}</p>
              ) : (
                <div className="file-list">
                  {projectEntries.map((entry) => {
                    const path = projectFolder ? projectFolder + "/" + entry.name : entry.name;
                    return entry.directory ? (
                      <div className="file-row folder-row" key={"dir:" + entry.name}>
                        <button type="button" className="file-row-main" onClick={() => navigateProject(path)} disabled={projectBusy !== null}>
                          <span className="file-glyph folder" aria-hidden="true"><Icon name="folder" size={16} /></span>
                          <strong>{entry.name}</strong>
                        </button>
                        <span className="file-meta">{t("files.folder")}</span>
                      </div>
                    ) : (
                      <div className={"file-row" + (projectEditor?.path === path ? " active" : "")} key={"file:" + entry.name}>
                        <button type="button" className="file-row-main" onClick={() => void openProjectFile(entry.name)} disabled={projectBusy !== null}>
                          <span className="file-glyph" aria-hidden="true"><Icon name="file" size={16} /></span>
                          <strong>{entry.name}</strong>
                        </button>
                        <span className="file-meta">{t("docs.bytes", { count: entry.bytes })}</span>
                        <span className="file-row-actions">
                          <button type="button" className="file-delete" onClick={() => void deleteProjectEntry(entry)} disabled={projectBusy !== null || permissionMode === "read_only"}>{t("common.delete")}</button>
                        </span>
                      </div>
                    );
                  })}
                </div>
              )}
              {projectEditor ? (
                <div className="file-editor">
                  <div className="file-editor-head">
                    <div>
                      <strong>{projectEditor.isNew ? t("files.newFileTitle") : projectEditor.path}</strong>
                      {projectEditor.isNew ? <span className="file-meta"> · {projectFolder || "projects"}</span> : null}
                    </div>
                    <button type="button" className="ghost" onClick={() => { if (discardProjectEditor()) { setProjectNote(null); setProjectError(null); } }}>{t("common.close")}</button>
                  </div>
                  {projectEditor.isNew ? (
                    <label className="file-name-field">{t("files.fileName")}<input autoFocus value={projectFileName} onChange={(event) => setProjectFileName(event.target.value)} placeholder={t("files.fileNamePlaceholder")} maxLength={120} disabled={projectBusy !== null || permissionMode === "read_only"} /></label>
                  ) : null}
                  <textarea rows={14} value={projectContent} onChange={(event) => setProjectContent(event.target.value)} readOnly={permissionMode === "read_only"} disabled={projectBusy !== null} spellCheck={false} aria-label={t("files.content")} />
                  <div className="file-editor-actions">
                    <span className="file-meta">{permissionMode === "read_only" ? t("files.readOnlyNote") : projectEditorDirty() ? t("files.unsavedShort") : null}</span>
                    {permissionMode !== "read_only" ? <button type="button" className="primary" onClick={() => void saveProjectFile()} disabled={projectBusy !== null || (projectEditor.isNew ? !projectFileName.trim() : projectContent === projectEditor.original)}>{t("common.save")}</button> : null}
                  </div>
                </div>
              ) : null}
            </div>
            <div className="section-heading"><div><h2>{t("docs.title")}</h2><p>{t("docs.subtitle")}</p></div></div>
            {documents.length === 0 ? <p className="file-empty">{t("docs.empty")}</p> : <div className="provider-grid document-grid">
              {documents.map((item) => <article className="card document-card" key={item.path}><div className="card-top"><span className="badge">{item.format}</span><span className="muted">{t("docs.bytes", { count: item.bytes })}</span></div><h3>{item.path}</h3><p className="document-date">{new Date(item.modified_at_unix_ms).toLocaleString(localeTag, { dateStyle: "medium", timeStyle: "short" })}</p><div className="card-actions"><button onClick={() => void openDocument(item.path)} disabled={busyAction === `document-open-${item.path}`}>{t("docs.open")}</button><button className="danger" onClick={() => void deleteDocument(item.path)} disabled={busyAction === `document-delete-${item.path}`}>{t("common.delete")}</button></div></article>)}
            </div>}
            <form className="panel provider-form document-editor" onSubmit={(event) => { event.preventDefault(); void createDocument(); }}>
              <div className="section-heading"><div><h2>{openedDocument?.path === documentPath.trim() ? t("docs.editTitle") : t("docs.createTitle")}</h2><p>{t("docs.editorText")}</p></div>{openedDocument?.path === documentPath.trim() ? <span className="badge local">{t("docs.editing")}</span> : null}</div>
              <div className="settings-grid">
                <label>{t("docs.path")}<input required value={documentPath} onChange={(event) => setDocumentPath(event.target.value)} placeholder="reports/plan.docx" /></label>
                <label>{t("docs.titleField")}<input value={documentTitle} onChange={(event) => setDocumentTitle(event.target.value)} /></label>
                <label className="full">{t("docs.content")}<textarea rows={11} value={documentText} onChange={(event) => setDocumentText(event.target.value)} /></label>
              </div>
              <p className="doc-editor-note">{t("docs.textRebuildNote")}</p>
              <button className="primary" type="submit" disabled={busyAction === "document-save" || !documentPath.trim()}>{openedDocument?.path === documentPath.trim() ? t("docs.saveChanges") : t("docs.create")}</button>
            </form>
            {openedDocument ? <div className="panel opened-document"><div className="section-heading"><div><h2>{openedDocument.path}</h2><p>{t("docs.extracted")} · {openedDocument.format} · {new Date(openedDocument.modified_at_unix_ms).toLocaleString(localeTag, { dateStyle: "medium", timeStyle: "short" })}</p></div><div className="form-actions document-actions"><button onClick={() => void convertDocument()} disabled={busyAction === "document-convert"}>{t("docs.convertCopy")}</button><button className="danger" onClick={() => void deleteDocument(openedDocument.path)} disabled={busyAction === `document-delete-${openedDocument.path}`}>{t("common.delete")}</button></div></div><pre className="result-view">{openedDocument.text || t("docs.noText")}</pre>
              {documentHistory.length > 0 ? <details className="doc-history"><summary>{t("docs.historyCount", { count: documentHistory.length })}</summary><div className="doc-history-list">{documentHistory.map((version) => <div key={version.revision}><time>{new Date(version.created_at_unix_ms).toLocaleString(localeTag, { dateStyle: "short", timeStyle: "short" })}</time><span>{formatSize(version.bytes)}</span><code>{version.revision.slice(0, 10)}</code><button onClick={() => void restoreDocument(version.revision)} disabled={busyAction === "document-restore"}>{t("docs.restore")}</button></div>)}</div></details> : null}
            </div> : null}
          </div>
        ) : null}

        {view === "setup" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>{t("setup.title")}</h2><p>{t("setup.subtitle")}</p></div><button className="primary" onClick={() => void loadHardware()} disabled={busyAction === "hardware"}>{t("setup.refresh")}</button></div>
            <div className="panel setup-runner">
              <div className="section-heading">
                <div>
                  <h2>{t("setup.autoTitle")}</h2>
                  <p>{t("setup.autoText")}</p>
                </div>
                {setupPlan ? <span className={`badge ${setupPlan.all_ready ? "local" : ""}`}>{setupPlan.all_ready ? t("setup.ready") : t("setup.needsInstall")}</span> : null}
              </div>
              {setupPlan ? (
                <>
                  <div className="setup-plan-list" role="list">
                    {setupPlan.items.map((item) => (
                      <div className="offline-pack-row review" role="listitem" key={item.id}>
                        <span className="offline-pack-row-main"><strong>{item.name}</strong><small>{item.reason}{item.variant ? ` · ${item.variant}` : ""}</small></span>
                        <span className={`badge ${item.installed ? "local" : item.integrity === "damaged" ? "warning" : ""}`}>{item.installed ? t("common.installed") : item.action === "repair" ? t("setup.repair") : item.action === "update" ? t("setup.update") : t("common.notInstalled")}</span>
                        <span className="offline-pack-row-size">{item.size_bytes > 0 ? formatSize(item.size_bytes) : "—"}</span>
                      </div>
                    ))}
                  </div>
                  {setupPlan.warnings.map((warning) => <p className="muted small" key={warning}>{warning}</p>)}
                  {!setupPlan.all_ready ? (
                    <div className="form-actions">
                      <button className="primary" onClick={() => void runBaseSetup()} disabled={busyAction !== null}>
                        {busyAction === "setup-run" ? t("setup.running") : t("setup.installBase", { size: formatSize(setupPlan.estimated_download_bytes) })}
                      </button>
                    </div>
                  ) : null}
                  {busyAction === "setup-run" && setupProgress ? (
                    <div className="install-progress" role="status" aria-live="polite">
                      <div className="install-bar"><span style={{ width: `${setupProgress.total_bytes ? Math.min(100, Math.round((setupProgress.downloaded_bytes / setupProgress.total_bytes) * 100)) : 0}%` }} /></div>
                      <span className="muted">{setupProgress.message}</span>
                    </div>
                  ) : null}
                  {setupHealth.length ? (
                    <div className="setup-health" aria-label={t("setup.healthTitle")}>
                      {setupHealth.map((check) => <span className={`health-chip ${check.ok ? "ok" : "warning"}`} key={check.id} title={check.detail}>{check.ok ? "✓" : "!"} {check.label}</span>)}
                    </div>
                  ) : null}
                </>
              ) : <p className="muted">{t("setup.loading")}</p>}
            </div>
            <div className="panel image-studio">
              <div className="section-heading">
                <div>
                  <h2>{t("imageModels.title")}</h2>
                  <p>{t("imageModels.subtitle")}</p>
                </div>
                <span className="badge local">{t("imageModels.localBadge")}</span>
              </div>
              <StorageSpaceSummary compact />
              <div className="provider-grid">
                {(imageModelCatalog?.models ?? []).map((model) => {
                  const progress = imageModelProgress[model.id];
                  const busy = imageModelBusy === model.id;
                  const percent = progress?.total_bytes ? Math.min(100, Math.round((progress.downloaded_bytes / progress.total_bytes) * 100)) : 0;
                  return (
                    <article className="card image-model-card" key={model.id}>
                      <div className="card-top"><strong>{model.name}</strong><span className={`badge ${model.installed ? "local" : model.compatible ? "" : "warning"}`}>{model.installed ? t("common.installed") : model.compatible ? formatSize(model.size_bytes) : t("imageModels.notCompatible")}</span></div>
                      <p>{model.description}</p>
                      <p className="muted small">{t("imageModels.requirements", { ram: gibibytes(model.min_ram_bytes), vram: gibibytes(model.recommended_vram_bytes) })}</p>
                      <p className="muted small">{model.resource_note}</p>
                      <p className="muted small">{t("imageModels.license", { license: model.license })}</p>
                      {busy && progress ? (
                        <div className="install-progress" role="status" aria-live="polite">
                          <div className="install-bar"><span style={{ width: `${percent}%` }} /></div>
                          <span className="muted">{progress.message} · {percent}% <DownloadRateLabel progress={{ downloaded: progress.downloaded_bytes, total: progress.total_bytes }} active={progress.phase === "download"} resetKey={model.id} /></span>
                        </div>
                      ) : progress && progress.phase === "paused" ? <p className="muted small">{progress.message}</p> : null}
                      <div className="card-actions">
                        {!model.installed ? (
                          busy ? <button className="secondary" onClick={() => void cancelImageModelDownload()} disabled={imageModelCancelRequested}>{imageModelCancelRequested ? t("imageModels.cancelling") : t("imageModels.cancel")}</button>
                            : <button className="primary" onClick={() => void downloadImageModel(model)} disabled={!model.compatible || imageModelBusy !== null}>{t("imageModels.download")}</button>
                        ) : (
                          <button className="secondary" onClick={() => void removeImageModel(model)} disabled={busyAction !== null || imageModelBusy !== null}>{t("imageModels.remove")}</button>
                        )}
                      </div>
                    </article>
                  );
                })}
              </div>
              <LocalModelsPanel kind="image" controller={appLocalImageModels} compact />
              {imageModelCatalog?.models.some((model) => model.installed && model.compatible) || appLocalImageModels.view?.models.some((model) => !model.hidden && model.status === "ready") ? (
                <div className="image-compose">
                  <div className="section-heading"><div><h3>{t("imageModels.composeTitle")}</h3><p>{t("imageModels.composeText")}</p></div></div>
                  <label>{t("imageModels.prompt")}<textarea rows={3} maxLength={4000} value={imagePrompt} onChange={(event) => setImagePrompt(event.target.value)} placeholder={t("imageModels.promptPlaceholder")} /></label>
                  <label>{t("imageModels.negative")}<input maxLength={2000} value={imageNegativePrompt} onChange={(event) => setImageNegativePrompt(event.target.value)} placeholder={t("imageModels.negativePlaceholder")} /></label>
                  <div className="image-options">
                    <label>{t("imageModels.size")}<Select value={imageSize} onChange={setImageSize} options={[{ value: "512x512", label: "512 × 512" }, { value: "512x768", label: "512 × 768" }, { value: "768x512", label: "768 × 512" }, { value: "768x768", label: "768 × 768" }]} /></label>
                    <label>{t("imageModels.steps")}<input type="number" min={1} max={60} value={imageSteps} onChange={(event) => setImageSteps(event.target.value)} /></label>
                    <label>CFG<input type="number" min={0} max={20} step={0.5} value={imageCfg} onChange={(event) => setImageCfg(event.target.value)} /></label>
                    <label>{t("imageModels.seed")}<input inputMode="numeric" value={imageSeed} onChange={(event) => setImageSeed(event.target.value.replace(/\D/g, "").slice(0, 18))} /></label>
                  </div>
                  <div className="form-actions"><button className="primary" onClick={() => void generateImage()} disabled={busyAction !== null || !imagePrompt.trim()}>{busyAction === "image-generate" ? t("imageModels.generating") : t("imageModels.generate")}</button></div>
                  {comfyJobs.length ? (
                    <div className="image-job-list">
                      {comfyJobs.slice(0, 4).map((job) => <div className="image-job" key={job.id}><span className={`task-status ${job.status}`}>{comfyJobStatusLabel(job.status)}</span><span>{job.label}</span>{job.outputs?.files?.length ? <small>{t("imageModels.savedFiles", { count: job.outputs.files.length })}</small> : job.error ? <small>{job.error}</small> : null}</div>)}
                    </div>
                  ) : null}
                </div>
              ) : <p className="muted small">{t("imageModels.downloadHint")}</p>}
            </div>
            <div className="panel">
              <h2>{t("setup.componentsTitle")}</h2>
              <p className="muted">{t("setup.componentsText")}</p>
              <div className="component-grid">
                {componentCatalog.map((comp) => {
                  const state = componentStates.find((item) => item.id === comp.id);
                  const installed = state?.installed ?? engines.find((engine) => engine.id === comp.id)?.installed ?? false;
                  const damaged = state?.integrity === "damaged";
                  const busy = componentBusy === comp.id;
                  const variant = componentChoice[comp.id] ?? recommendedVariant(comp);
                  const shown = comp.variants.find((item) => item.id === variant) ?? comp.variants[0];
                  const percent = progressPercent(installProgress);
                  const variantChanged = installed && !!state?.variant && state.variant !== variant;
                  const updateAvailable = !!state?.update_available || variantChanged;
                  const primaryAction: ComponentAction | null = damaged ? "repair" : !installed ? "install" : updateAvailable ? "update" : null;
                  const primaryLabel = busy ? t("common.installing") : primaryAction === "repair" ? t("setup.repair") : primaryAction === "update" ? t("setup.update") : primaryAction === "install" ? t("setup.installWithSize", { size: formatSize(shown.size_bytes) }) : t("common.installedDone");
                  return (
                    <article className="component-card" key={comp.id}>
                      <div className="card-top"><strong>{comp.name}</strong><span className={`badge ${damaged ? "warning" : installed ? "local" : ""}`}>{damaged ? t("setup.damaged") : installed ? t("common.installed") : t("common.notInstalled")}</span></div>
                      <p className="muted">{comp.description}</p>
                      <p className="muted small">{comp.note}</p>
                      {comp.variants.length > 1 ? (
                        <label>{t("setup.variant")}
                          <Select value={variant} options={comp.variants.map((item) => ({ value: item.id, label: `${item.label} · ${formatSize(item.size_bytes)}` }))} onChange={(value) => setComponentChoice((choices) => ({ ...choices, [comp.id]: value }))} disabled={busy} />
                        </label>
                      ) : <p className="muted small">{t("setup.downloadSize", { size: formatSize(shown.size_bytes) })}</p>}
                      <button className={installed && !damaged && !updateAvailable ? "secondary" : "primary"} onClick={() => primaryAction && void installComponent(comp, primaryAction)} disabled={busy || !primaryAction}>
                        {busy && componentBusyAction === primaryAction ? t("common.installing") : primaryLabel}
                      </button>
                      {advanced && installed && !damaged && !updateAvailable ? (
                        <button className="secondary" onClick={() => void installComponent(comp, "repair")} disabled={busy}>{busy && componentBusyAction === "repair" ? t("common.installing") : t("setup.reinstall")}</button>
                      ) : null}
                      {advanced && installed && state?.rollback_available ? (
                        <button className="secondary" onClick={() => void installComponent(comp, "rollback")} disabled={busy}>{busy && componentBusyAction === "rollback" ? t("common.installing") : t("setup.rollback")}</button>
                      ) : null}
                      {busy && installProgress ? (
                        <div className="install-progress">
                          <div className="install-bar"><span style={{ width: `${percent}%` }} /></div>
                          <span className="muted">{installProgress.message} · {percent}%</span>
                        </div>
                      ) : null}
                      {componentNotes[comp.id] ? <p className="muted small">{componentNotes[comp.id]}</p> : null}
                    </article>
                  );
                })}
                <RuntimeSetupCard kind="acestep" />
                <RuntimeSetupCard kind="cadquery" />
              </div>
            </div>
            <div className="panel offline-pack-entry">
              <div className="section-heading">
                <div>
                  <h2>{t("offlinePack.title")}</h2>
                  <p>{t("offlinePack.subtitle")}</p>
                </div>
                <div className="offline-pack-entry-actions">
                  <button className="secondary" onClick={() => void openOfflinePackExport()} disabled={busyAction !== null}>
                    <Icon name="export" size={16} />{busyAction === "offline-pack-scan" ? t("offlinePack.scanning") : t("offlinePack.export")}
                  </button>
                  <button className="secondary" onClick={() => void chooseOfflinePackImport()} disabled={busyAction !== null}>
                    <Icon name="import" size={16} />{busyAction === "offline-pack-preview" ? t("offlinePack.preparingImport") : t("offlinePack.import")}
                  </button>
                  <button className="secondary" onClick={() => void verifyOfflineDistribution()} disabled={busyAction !== null}>
                    <Icon name="lock" size={16} />{busyAction === "distribution-verify" ? t("offlinePack.verifying") : t("offlinePack.verify")}
                  </button>
                </div>
              </div>
              <p className="muted small">{t("offlinePack.hintWithModels")}</p>
              {distributionCheck ? <p className="muted small">{t("offlinePack.verified", { version: distributionCheck.manifest.app_version, count: distributionCheck.verified_files })}</p> : null}
            </div>
            {hardware ? (
              <div className="panel">
                <h2>{hardware.os_name} · {hardware.architecture}</h2>
                <dl>
                  <dt>CPU</dt>
                  <dd>
                    {hardware.cpu ?? t("hw.cpuUnavailable")} · {t("hw.cores", { count: hardware.cpu_cores ?? t("common.unknown") })} · {t("hw.threads", { count: hardware.cpu_logical_threads ?? t("common.unknown") })}{hardware.cpu_max_clock_mhz ? ` · ${t("hw.upToMhz", { mhz: hardware.cpu_max_clock_mhz })}` : ""}
                  </dd>
                  <dt>RAM</dt>
                  <dd>
                    {t("hw.total", { value: gibibytes(hardware.ram_bytes) })} · {t("hw.available", { value: gibibytes(hardware.ram_available_bytes) })} · {t("hw.used", { value: gibibytes(hardware.ram_used_bytes) })}
                  </dd>
                </dl>
                <p className="muted">CPU: {hardware.cpu_source} ({hardwareStatusLabel[hardware.cpu_status]}). RAM: {hardware.ram_source ?? t("hw.sourceUnavailable")} ({hardwareStatusLabel[hardware.ram_status]}).</p>
                <div className="section-heading">
                  <h3>{t("hw.physicalGpu")} · {hardware.gpu_source} ({hardwareStatusLabel[hardware.gpu_status]})</h3>
                  <label><input type="checkbox" checked={hideSoftwareAdapters} onChange={(event) => setHideSoftwareAdapters(event.target.checked)} /> {t("hw.hideSoftware")}</label>
                </div>
                {hardware.gpus.filter((gpu) => gpu.kind !== "software").length ? (
                  <div className="provider-grid">
                    {hardware.gpus.filter((gpu) => gpu.kind !== "software").map((gpu, index) => (
                      <article className="card" key={`${gpu.name ?? "gpu"}-${index}`}>
                        <div className="card-top"><strong>{gpu.name ?? `GPU ${index + 1}`}</strong><span className="badge">{gpuKindLabel(gpu.kind)}</span></div>
                        <p>{t("hw.vram")}: {gpu.memory_status === "available" ? gibibytes(gpu.adapter_ram_bytes) : t("hw.notReported")}</p>
                        <p>{t("hw.shared")}: {gpu.memory_status === "available" ? gibibytes(gpu.shared_system_memory_bytes) : t("hw.notReported")}</p>
                        {gpu.vendor_id !== null && gpu.device_id !== null ? <p className="mono">Vendor 0x{gpu.vendor_id.toString(16).padStart(4, "0")} · Device 0x{gpu.device_id.toString(16).padStart(4, "0")}</p> : null}
                        <p>{t("hw.driver")}: {gpu.driver_version ?? t("hw.driverUnavailable")}</p>
                        <p className="muted">{t("hw.source")}: {gpu.source} · {t("hw.memory")}: {gpu.memory_source ?? t("common.noData")} ({hardwareStatusLabel[gpu.memory_status]})</p>
                      </article>
                    ))}
                  </div>
                ) : <p>{t("hw.noPhysical")}</p>}
                {hardware.gpus.some((gpu) => gpu.kind === "software") ? (
                  <>
                    <h3>{t("hw.softwareAdapters")} · {hardware.gpus.filter((gpu) => gpu.kind === "software").length}</h3>
                    {hideSoftwareAdapters ? (
                      <p className="muted">{t("hw.softwareHidden")}</p>
                    ) : (
                      <div className="provider-grid">
                        {hardware.gpus.filter((gpu) => gpu.kind === "software").map((gpu, index) => (
                          <article className="card" key={`software-${gpu.name ?? "adapter"}-${index}`}>
                            <div className="card-top"><strong>{gpu.name ?? t("hw.softwareAdapterN", { n: index + 1 })}</strong><span className="badge">{gpuKindLabel(gpu.kind)}</span></div>
                            <p>{t("hw.vram")}: {gpu.memory_status === "available" ? gibibytes(gpu.adapter_ram_bytes) : t("hw.notReported")}</p>
                            <p>{t("hw.shared")}: {gpu.memory_status === "available" ? gibibytes(gpu.shared_system_memory_bytes) : t("hw.notReported")}</p>
                            {gpu.vendor_id !== null && gpu.device_id !== null ? <p className="mono">Vendor 0x{gpu.vendor_id.toString(16).padStart(4, "0")} · Device 0x{gpu.device_id.toString(16).padStart(4, "0")}</p> : null}
                            <p className="muted">{t("hw.source")}: {gpu.source} · {t("hw.memory")}: {gpu.memory_source ?? t("common.noData")} ({hardwareStatusLabel[gpu.memory_status]})</p>
                          </article>
                        ))}
                      </div>
                    )}
                  </>
                ) : null}
                <h3>{t("hw.storage")} · {hardware.storage_source} ({hardwareStatusLabel[hardware.storage_status]})</h3>
                {hardware.physical_disks.map((disk, index) => (
                  <p key={disk.device_id ?? `disk-${index}`}>{disk.device_id ?? t("hw.diskN", { n: index + 1 })}: {disk.model ?? t("hw.modelUnavailable")} · {gibibytes(disk.size_bytes)}{disk.interface_type ? ` · ${disk.interface_type}` : ""}</p>
                ))}
                {hardware.disks.map((disk) => (
                  <p key={disk.device_id}>{disk.device_id}: {t("hw.freeOf", { free: gibibytes(disk.free_bytes), total: gibibytes(disk.total_bytes) })}</p>
                ))}
                {hardware.detection_warnings.length ? <><h3>{t("hw.sourceWarnings")}</h3>{hardware.detection_warnings.map((warning) => <p className="muted" key={warning}>{warning}</p>)}</> : null}
              </div>
            ) : <div className="panel"><p>{t("hw.pressRefresh")}</p></div>}
            {hardwareAdvice ? (
              <div className="panel">
                <h2>{t("hw.profileTitle")}</h2>
                <p>
                  {t("hw.recommended")} <strong>{hardwareAdvice.recommended_profile ? hardwareProfileLabel[hardwareAdvice.recommended_profile] : t("hw.notFormed")}</strong> ({adviceBasisLabel[hardwareAdvice.basis]}).
                </p>
                <p className="muted">{t("hw.physicalCount", { count: hardwareAdvice.physical_gpu_count })} · {t("hw.softwareCount", { count: hardwareAdvice.software_adapter_count })} · {t("hw.maxVram", { value: gibibytes(hardwareAdvice.usable_gpu_memory_bytes) })}.</p>
                {hardwareAdvice.reasons.map((reason) => <p className="muted" key={reason}>{reason}</p>)}
                <div className="settings-grid">
                  <label>{t("hw.selectedProfile")}
                    <Select
                      value={hardwareProfileChoice}
                      onChange={(value) => setHardwareProfileChoice(value as HardwareProfile | "auto")}
                      options={[
                        { value: "auto", label: `${t("hw.autoOption")} · ${hardwareAdvice.recommended_profile ? hardwareProfileLabel[hardwareAdvice.recommended_profile] : t("hw.noRecommendation")}` },
                        { value: "lite", label: hardwareProfileLabel.lite },
                        { value: "balanced", label: hardwareProfileLabel.balanced },
                        { value: "performance", label: hardwareProfileLabel.performance },
                        { value: "advanced", label: hardwareProfileLabel.advanced },
                      ]}
                    />
                  </label>
                </div>
                <p className="muted">{t("hw.savedChoice", { profile: selectedHardwareProfile ? hardwareProfileLabel[selectedHardwareProfile] : t("hw.autoChoice") })}. {t("hw.saveProfileText")}</p>
                <button className="primary" onClick={() => void saveHardwareProfile()} disabled={busyAction === "hardware-profile"}>{t("hw.saveProfile")}</button>
              </div>
            ) : null}
            <div className="provider-grid">
              {engines.map((engine) => {
                const check = engineChecks.find((item) => item.id === engine.id);
                return (
                  <article className="card engine-card" key={engine.id}>
                    <div className="card-top"><strong>{engine.id}</strong><span className={`badge ${engine.available ? "local" : "cloud"}`}>{engine.installed ? t("engines.installed") : engine.available ? t("engines.available") : t("engines.notFound")}</span></div>
                    <p className="muted small">{engine.capability}</p>
                    <p>{engine.detail}</p>
                    {check?.version ? <p className="engine-version">{check.version}</p> : null}
                    {check ? <p className="muted small">{check.detail}</p> : null}
                    {engine.executable ? <code>{engine.executable}</code> : null}
                  </article>
                );
              })}
            </div>
            <div className="panel"><h2>{t("engines.mediaTitle")}</h2>{mediaCapability ? <p>{mediaCapability.available ? t("engines.mediaAvailable", { engine: mediaCapability.version ?? mediaCapability.executable ?? "" }) : t("engines.mediaMissing")}</p> : null}
              <div className="settings-grid"><label>{t("setup.sourceMedia")}<input value={mediaSource} onChange={(event) => setMediaSource(event.target.value)} /></label><label>{t("setup.resultMedia")}<input value={mediaDestination} onChange={(event) => setMediaDestination(event.target.value)} /></label></div><button className="primary" onClick={() => void convertMedia()} disabled={busyAction === "media-convert" || !mediaCapability?.available}>{t("engines.convertFFmpeg")}</button>
              {mediaResult ? <pre className="result-view">{mediaResult}</pre> : null}
            </div>
            <div className="panel comfy-panel">
              <div className="section-heading">
                <div>
                  <h2>{t("engines.comfyTitle")}</h2>
                  <p>{comfyCapability?.available ? t("engines.comfyAvailable", { endpoint: comfyCapability.endpoint ?? "" }) : comfyRuntime?.installed ? comfyRuntime.detail : t("engines.comfyMissing")}</p>
                </div>
                <span className={`status-pill ${comfyRuntime?.lifecycle === "running" ? "online" : ""}`}>{comfyRuntime ? engineLifecycleLabel(comfyRuntime.lifecycle) : t("common.noData")}</span>
              </div>
              {comfyRuntime ? (
                <>
                  <div className="engine-runtime-grid">
                    <div><span>{t("engines.endpoint")}</span><code>{comfyRuntime.endpoint ?? "—"}</code></div>
                    <div><span>{t("engines.process")}</span><strong>{comfyRuntime.pid ? `PID ${comfyRuntime.pid}` : "—"}</strong></div>
                    <div><span>{t("engines.started")}</span><strong>{comfyRuntime.started_at_unix_ms ? new Date(comfyRuntime.started_at_unix_ms).toLocaleTimeString(localeTag) : "—"}</strong></div>
                  </div>
                  <p className="muted">{comfyRuntime.detail}</p>
                  <div className="form-actions">
                    {comfyRuntime.installed && !comfyRuntime.pid && !["starting", "running"].includes(comfyRuntime.lifecycle) ? <button className="primary" onClick={() => void startComfyEngine()} disabled={busyAction === "comfy-engine-start"}>{t("engines.start")}</button> : null}
                    {comfyRuntime.pid ? <button className="secondary" onClick={() => void stopComfyEngine()} disabled={busyAction === "comfy-engine-stop"}>{t("engines.stop")}</button> : null}
                    {comfyRuntime.endpoint ? <button onClick={() => void checkComfyEngine()} disabled={busyAction === "comfy-engine-check"}>{t("engines.check")}</button> : null}
                    <button onClick={() => void refreshEngineState(true, true)} disabled={busyAction === "hardware"}>{t("setup.refresh")}</button>
                  </div>
                  {comfyRuntime.log_tail.length ? <details className="engine-log"><summary>{t("engines.log")}</summary><pre className="result-view">{comfyRuntime.log_tail.join("\n")}</pre></details> : null}
                </>
              ) : null}
              <div className="settings-grid comfy-compose">
                <label>{t("comfyQueue.label")}<input value={comfyLabel} maxLength={120} onChange={(event) => setComfyLabel(event.target.value)} placeholder={t("comfyQueue.labelPlaceholder")} /></label>
                <label className="full">{t("engines.workflow")}<textarea rows={8} value={comfyWorkflow} onChange={(event) => setComfyWorkflow(event.target.value)} /></label>
              </div>
              <div className="form-actions"><button className="primary" onClick={() => void submitComfy()} disabled={busyAction === "comfy-submit" || !comfyCapability?.available}>{t("comfyQueue.add")}</button></div>
              <div className="queue-heading"><div><h3>{t("comfyQueue.title")}</h3><p>{t("comfyQueue.subtitle")}</p></div>{comfyJobs.length ? <span className="badge">{t("comfyQueue.count", { count: comfyJobs.length })}</span> : null}</div>
              {comfyJobs.length === 0 ? <p className="queue-empty">{t("comfyQueue.empty")}</p> : <div className="comfy-job-list">
                {comfyJobs.map((job) => <article className={`comfy-job ${job.status}`} key={job.id}>
                  <div className="comfy-job-head"><span className="task-id">#{job.id}</span><span className={`task-status ${job.status}`}>{comfyJobStatusLabel(job.status)}</span><strong>{job.label}</strong><time>{new Date(job.updated_at_unix_ms).toLocaleTimeString(localeTag, { hour: "2-digit", minute: "2-digit", second: "2-digit" })}</time></div>
                  {job.prompt_id ? <code className="comfy-prompt">{t("comfyQueue.prompt", { id: job.prompt_id })}</code> : null}
                  {job.error ? <p className="task-error">{job.error}</p> : null}
                  {job.outputs?.files?.length ? <div className="comfy-outputs">{job.outputs.files.map((file) => <div key={file.relative_path}><span>{file.relative_path.split("/").pop()}</span><small>{file.content_type} · {formatSize(file.bytes)}</small></div>)}</div> : null}
                  <div className="task-actions">
                    {["queued", "submitted", "running"].includes(job.status) ? <button onClick={() => void cancelComfyJob(job.id)} disabled={busyAction === `comfy-job-${job.id}`}>{t("common.cancel")}</button> : null}
                    {["completed", "failed", "cancelled"].includes(job.status) ? <button onClick={() => void retryComfyJob(job.id)} disabled={busyAction === `comfy-job-${job.id}`}>{t("comfyQueue.repeat")}</button> : null}
                    {job.status === "completed" && job.prompt_id && !job.outputs?.files?.length ? <button onClick={() => void collectComfyJob(job.id)} disabled={busyAction === `comfy-job-${job.id}`}>{t("engines.saveImages")}</button> : null}
                  </div>
                </article>)}
              </div>}
            </div>
            <div className="panel"><h2>{t("engines.cadTitle")}</h2><p>{t("engines.cadText")}</p><div className="settings-grid"><label>{t("setup.sourceArtifacts")}<input value={modelSource} onChange={(event) => setModelSource(event.target.value)} /></label><label>{t("setup.resultArtifacts")}<input value={modelDestination} onChange={(event) => setModelDestination(event.target.value)} /></label></div><div className="form-actions"><button onClick={() => void convertModel("blender")} disabled={busyAction === "model-blender"}>Blender: STL/OBJ/GLTF/GLB</button><button onClick={() => void convertModel("freecad")} disabled={busyAction === "model-freecad"}>FreeCAD: FCStd → STEP</button></div>{modelResult ? <pre className="result-view">{modelResult}</pre> : null}</div>
          </div>
        ) : null}

        {view === "monitor" ? <SystemMonitor /> : null}
      </section>

      {backupDialog ? (() => {
        const transferring = busyAction === "backup-export" || busyAction === "backup-import";
        const progress = backupPercent(backupProgress);
        const isExport = backupDialog.kind === "export";
        return (
          <div className="modal-backdrop glass-scrim" role="presentation" onClick={closeBackupDialog}>
            <div ref={backupDialogRef} className="modal backup-transfer-modal" role="dialog" aria-modal="true" aria-labelledby="backup-transfer-title" tabIndex={-1} onClick={(event) => event.stopPropagation()}>
              <button className="icon-button modal-close" aria-label={t("common.close")} disabled={transferring} onClick={closeBackupDialog}>×</button>
              <div className="backup-transfer-heading">
                <span className="backup-transfer-icon" aria-hidden="true"><Icon name={isExport ? (backupDialog.kind === "export" && backupDialog.protect ? "lock" : "export") : backupDialog.kind === "import" && backupDialog.preview.encrypted ? "lock" : "import"} size={21} /></span>
                <div>
                  <h2 id="backup-transfer-title">{t(isExport ? "backup.exportTitle" : "backup.importTitle")}</h2>
                  <p>{isExport && backupDialog.kind === "export"
                    ? t("backup.exportText", { date: formatBackupDate(backupDialog.backup.created_at_unix_ms) })
                    : t(backupDialog.kind === "import" && backupDialog.preview.encrypted ? "backup.importEncryptedNote" : "backup.importNote")}</p>
                </div>
              </div>

              {backupDialog.kind === "export" ? (
                <>
                  <div className="backup-transfer-file">
                    <span className="backup-row-icon" aria-hidden="true"><Icon name="backup" size={17} /></span>
                    <div><strong>{formatBackupDate(backupDialog.backup.created_at_unix_ms)}</strong><span>{formatBackupSize(backupDialog.backup.size_bytes)}</span></div>
                    <span className={`badge ${backupDialog.protect ? "local" : ""}`}>{backupDialog.protect ? t("backup.encryptedBadge") : t("backup.plainBadge")}</span>
                  </div>
                  <div>
                    <label className="switch-row setting-switch backup-password-toggle">
                      <input type="checkbox" checked={backupDialog.protect} disabled={transferring} onChange={(event) => setBackupDialog({ ...backupDialog, protect: event.target.checked, password: "", confirmation: "" })} />
                      <span className="slider-track" aria-hidden="true"><span className="slider-thumb" /></span>
                      <span><Icon name="lock" size={15} />{t("backup.protect")}</span>
                    </label>
                    <p className="backup-password-note">{t("backup.protectHint")}</p>
                  </div>
                  {backupDialog.protect ? (
                    <div className="settings-grid backup-password-grid">
                      <label>{t("backup.password")}<input type="password" value={backupDialog.password} autoComplete="new-password" maxLength={256} disabled={transferring} onChange={(event) => setBackupDialog({ ...backupDialog, password: event.target.value })} /></label>
                      <label>{t("backup.passwordConfirm")}<input type="password" value={backupDialog.confirmation} autoComplete="new-password" maxLength={256} disabled={transferring} onChange={(event) => setBackupDialog({ ...backupDialog, confirmation: event.target.value })} /></label>
                      <small className="full backup-password-hint">{t("backup.passwordHint")}</small>
                    </div>
                  ) : null}
                </>
              ) : (
                <>
                  <div className="backup-transfer-file">
                    <span className="backup-transfer-file-icon" aria-hidden="true"><Icon name={backupDialog.preview.encrypted ? "lock" : "backup"} size={18} /></span>
                    <div><strong title={backupDialog.file_name}>{backupDialog.file_name}</strong><span>{formatBackupSize(backupDialog.preview.size_bytes)}{backupDialog.preview.created_at_unix_ms ? ` · ${formatBackupDate(backupDialog.preview.created_at_unix_ms)}` : ""}</span></div>
                    <span className={`badge ${backupDialog.preview.encrypted ? "local" : ""}`}>{backupDialog.preview.encrypted ? t("backup.encryptedBadge") : t("backup.plainBadge")}</span>
                  </div>
                  {backupDialog.preview.encrypted ? (
                    <label className="backup-password-field">{t("backup.password")}<input type="password" value={backupDialog.password} autoComplete="current-password" maxLength={256} disabled={transferring} autoFocus onChange={(event) => setBackupDialog({ ...backupDialog, password: event.target.value })} /><small>{t("backup.passwordHint")}</small></label>
                  ) : (
                    <p className="backup-password-note">{t("backup.plainImportNote")}</p>
                  )}
                </>
              )}

              {backupDialogError ? <p className="backup-inline-error" role="alert">{backupDialogError}</p> : null}

              {transferring ? (
                <div className="backup-progress" role="status" aria-live="polite">
                  <div className="backup-progress-head"><span>{t(`backup.stage.${backupProgress?.stage ?? "preparing"}`)}</span><strong>{progress}%</strong></div>
                  <div className="backup-progress-track" aria-hidden="true"><span style={{ width: `${progress}%` }} /></div>
                  <small>{t("backup.keepOpen")}</small>
                </div>
              ) : null}

              <div className="form-actions backup-transfer-actions">
                {transferring ? (
                  <button className="secondary" type="button" disabled={backupCancelRequested} onClick={() => void cancelBackupTransfer()}>
                    {backupCancelRequested ? t("backup.cancelling") : t("backup.cancelTransfer")}
                  </button>
                ) : (
                  <>
                    <button className="secondary" type="button" onClick={closeBackupDialog}>{t("common.cancel")}</button>
                    <button className="primary" type="button" onClick={() => void submitBackupDialog()}>
                      {isExport ? t("backup.saveFile") : t("backup.import")}
                    </button>
                  </>
                )}
              </div>
            </div>
          </div>
        );
      })() : null}

      {offlinePackDialog ? (() => {
        const transferring = busyAction === "offline-pack-export" || busyAction === "offline-pack-install";
        const isExport = offlinePackDialog.kind === "export";
        const progress = offlinePackPercent(offlinePackProgress);
        const selectedCount = offlinePackDialog.kind === "export"
          ? offlinePackDialog.selected.length
          : offlinePackDialog.preview.components.length + (offlinePackDialog.preview.models?.length ?? 0);
        return (
          <div className="modal-backdrop glass-scrim" role="presentation" onClick={closeOfflinePackDialog}>
            <div ref={offlinePackDialogRef} className="modal backup-transfer-modal offline-pack-modal" role="dialog" aria-modal="true" aria-labelledby="offline-pack-title" tabIndex={-1} onClick={(event) => event.stopPropagation()}>
              <button className="icon-button modal-close" aria-label={t("common.close")} disabled={transferring} onClick={closeOfflinePackDialog}>×</button>
              <div className="backup-transfer-heading">
                <span className="backup-transfer-icon" aria-hidden="true"><Icon name={isExport ? "export" : "import"} size={21} /></span>
                <div>
                  <h2 id="offline-pack-title">{t(isExport ? "offlinePack.exportTitle" : "offlinePack.importTitle")}</h2>
                  <p>{t(isExport ? "offlinePack.exportText" : "offlinePack.importNote")}</p>
                </div>
              </div>

              {offlinePackDialog.kind === "export" ? (
                offlinePackDialog.candidates.length === 0 ? (
                  <div className="offline-pack-empty">
                    <Icon name="info" size={19} />
                    <span>{t("offlinePack.noneAvailable")}</span>
                  </div>
                ) : (
                  <div className="offline-pack-list" role="group" aria-label={t("offlinePack.componentsTitle")}>
                    {offlinePackDialog.candidates.map((candidate) => {
                      const component = componentCatalog.find((item) => item.id === candidate.id);
                      const variantLabel = component?.variants.find((item) => item.id === candidate.variant)?.label ?? candidate.variant;
                      const checked = offlinePackDialog.selected.includes(candidate.id);
                      return (
                        <label className={`offline-pack-row ${checked ? "selected" : ""}`} key={candidate.id}>
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={transferring}
                            onChange={(event) => setOfflinePackDialog({
                              ...offlinePackDialog,
                              selected: event.target.checked
                                ? [...offlinePackDialog.selected, candidate.id]
                                : offlinePackDialog.selected.filter((id) => id !== candidate.id),
                            })}
                          />
                          <span className="offline-pack-row-main"><strong>{candidate.name}</strong><small>{candidate.version} · {variantLabel}</small></span>
                          <span className="offline-pack-row-size">{formatBackupSize(candidate.size_bytes)}</span>
                        </label>
                      );
                    })}
                  </div>
                )
              ) : (
                <>
                  <div className="backup-transfer-file">
                    <span className="backup-transfer-file-icon" aria-hidden="true"><Icon name="import" size={18} /></span>
                    <div><strong title={offlinePackDialog.file_name}>{offlinePackDialog.file_name}</strong><span>{formatBackupSize(offlinePackDialog.preview.size_bytes)} · {formatBackupSize(offlinePackDialog.preview.unpacked_size_bytes)}</span></div>
                    <span className="badge warning">{t("offlinePack.unsignedBadge")}</span>
                  </div>
                  <p className="offline-pack-meta">{t("offlinePack.created", { date: formatBackupDate(offlinePackDialog.preview.created_at_unix_ms), version: offlinePackDialog.preview.app_version })}</p>
                  <div className="offline-pack-list" role="list" aria-label={t("offlinePack.componentsTitle")}>
                    {offlinePackDialog.preview.components.map((component) => {
                      const status = !component.installed
                        ? t("common.notInstalled")
                        : component.installed_integrity === "damaged"
                          ? t("setup.damaged")
                          : t("offlinePack.replaces", { version: component.installed_version ?? "" });
                      return (
                        <div className="offline-pack-row review" role="listitem" key={component.id}>
                          <span className="offline-pack-row-main"><strong>{component.name}</strong><small>{component.version} · {component.variant}</small></span>
                          <span className={`badge ${component.installed && component.installed_integrity === "ok" ? "local" : component.installed ? "warning" : ""}`}>{status}</span>
                          <span className="offline-pack-row-size">{formatBackupSize(component.size_bytes)}</span>
                        </div>
                      );
                    })}
                  </div>
                  {offlinePackDialog.preview.models?.length ? (
                    <div className="offline-pack-list" role="list" aria-label={t("offlinePack.modelsTitle")}>
                      {offlinePackDialog.preview.models.map((model) => (
                        <div className="offline-pack-row review" role="listitem" key={model.id}>
                          <span className="offline-pack-row-main"><strong>{model.name}</strong><small>{model.file_name}</small></span>
                          <span className={`badge ${model.installed ? "local" : ""}`}>{model.installed ? t("common.installed") : t("common.notInstalled")}</span>
                          <span className="offline-pack-row-size">{formatBackupSize(model.size_bytes)}</span>
                        </div>
                      ))}
                    </div>
                  ) : null}
                </>
              )}

              <div className="offline-pack-warning">
                <Icon name="lock" size={16} />
                <span>{t(isExport ? "offlinePack.excluded" : "offlinePack.unsignedWarning")}</span>
              </div>
              {isExport && offlinePackDialog.candidates.some((item) => item.skipped_count > 0) ? (
                <p className="offline-pack-meta">{t("offlinePack.excludedNote")}</p>
              ) : null}
              {!isExport && offlinePackDialog.preview.skipped_count > 0 ? (
                <p className="offline-pack-meta">{t("offlinePack.skippedCount", { count: offlinePackDialog.preview.skipped_count })}</p>
              ) : null}

              {offlinePackError ? <p className="backup-inline-error" role="alert">{offlinePackError}</p> : null}

              {transferring ? (
                <div className="backup-progress" role="status" aria-live="polite">
                  <div className="backup-progress-head"><span>{t(`offlinePack.stage.${offlinePackProgress?.stage ?? "scanning"}`)}</span><strong>{progress}%</strong></div>
                  <div className="backup-progress-track" aria-hidden="true"><span style={{ width: `${progress}%` }} /></div>
                  <small>{t("offlinePack.keepOpen")}</small>
                </div>
              ) : null}

              <div className="form-actions backup-transfer-actions">
                {transferring ? (
                  <button className="secondary" type="button" disabled={offlinePackCancelRequested} onClick={() => void cancelOfflinePackOperation()}>
                    {offlinePackCancelRequested ? t("offlinePack.cancelling") : t("offlinePack.cancelOperation")}
                  </button>
                ) : (
                  <>
                    <button className="secondary" type="button" onClick={closeOfflinePackDialog}>{t("common.cancel")}</button>
                    <button
                      className="primary"
                      type="button"
                      disabled={(isExport && offlinePackDialog.kind === "export" && offlinePackDialog.selected.length === 0)}
                      onClick={() => void submitOfflinePackDialog()}
                    >
                      {isExport ? t("offlinePack.savePack", { count: selectedCount }) : t("offlinePack.installPack", { count: selectedCount })}
                    </button>
                  </>
                )}
              </div>
            </div>
          </div>
        );
      })() : null}

      {overlay === "help" ? <HelpGuide onClose={() => setOverlay(null)} /> : null}

      {overlay === "support" ? (
        <div className="modal-backdrop glass-scrim" role="presentation" onClick={closeOverlay}>
          <div ref={overlayRef} className="modal" role="dialog" aria-modal="true" aria-labelledby="support-title" tabIndex={-1} onClick={(event) => event.stopPropagation()}>
            <button className="icon-button modal-close" aria-label={t("common.close")} onClick={closeOverlay}>×</button>
            <h2 id="support-title">{t("support.title")}</h2>
            <p>{t("support.intro")}</p>
            <div className="support-grid">
              {SUPPORT.methods.map((method) => (
                <article className="support-card" key={method.id}>
                  <strong>{["contact", "card", "sbp", "crypto"].includes(method.id) ? t("support." + method.id) : method.title}</strong>
                  {method.details ? (
                    <>
                      <code>{method.details}</code>
                      <button className="secondary" onClick={() => void copyText(method.id, method.details)}>{copiedId === method.id ? t("common.copied") : t("common.copy")}</button>
                    </>
                  ) : <span className="muted">{method.id === "crypto" ? t("support.emptyWallet") : t("support.emptyRequisites")}</span>}
                  {method.details && method.hint ? <small>{method.id === "contact" ? t("support.contactHint") : method.hint}</small> : null}
                </article>
              ))}
            </div>
            <p className="muted">{t("about.pricing")}</p>
          </div>
        </div>
      ) : null}

      {overlay === "about" ? (
        <div className="modal-backdrop glass-scrim" role="presentation" onClick={closeOverlay}>
          <div ref={overlayRef} className="modal" role="dialog" aria-modal="true" aria-labelledby="about-title" tabIndex={-1} onClick={(event) => event.stopPropagation()}>
            <button className="icon-button modal-close" aria-label={t("common.close")} onClick={closeOverlay}>×</button>
            <div className="about-head"><div className="about-logo"><img src={uawLogo} alt="UAW" /></div><div><h2 id="about-title">{APP_INFO.name}</h2><p className="muted">{APP_INFO.fullName} · {t("about.version", { version: APP_INFO.version })} {APP_INFO.releaseChannel === "openBeta" ? <span className="badge warning">{t("appUpdate.openBeta")}</span> : null}</p></div></div>
            <p>{t("about.description")}</p>
            <div className="about-box"><strong>{t("about.cost")}</strong><p>{t("about.pricing")}</p></div>
            <div className="about-box"><strong>{t("about.contacts")}</strong><div className="contact-list">{APP_INFO.contacts.map((contact) => <span key={contact.label}>{contact.label === "Автор" ? t("about.author") : contact.label}: {contact.href ? <a href={contact.href}>{contact.value}</a> : contact.value}</span>)}</div></div>
            <p className="muted">{t("about.localNote")}</p>
          </div>
        </div>
      ) : null}

      <div className="toast-stack" aria-live="polite" aria-atomic="false">
        {toasts.map((toast) => (
          <div key={toast.id} className={`toast ${toast.tone}`} role="status">
            <span className="toast-mark" aria-hidden="true">{toast.tone === "success" ? "✓" : toast.tone === "error" ? "!" : toast.tone === "update" ? "↑" : "•"}</span>
            <div><strong>{toast.title}</strong>{toast.message ? <p>{toast.message}</p> : null}</div>
            <button className="toast-close" aria-label={t("common.close")} onClick={() => dismissToast(toast.id)}>×</button>
          </div>
        ))}
      </div>
    </div>
    </>
  );
}

export default App;

