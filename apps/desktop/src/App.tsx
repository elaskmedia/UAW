import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useMemo, useRef, useState } from "react";
import { APP_INFO, SUPPORT } from "./branding";
import { Icon } from "./Icon";
import { SystemMonitor } from "./SystemMonitor";

type Mode = "local" | "cloud";
type ProviderKind = "ollama" | "openai_compatible";

type OllamaEnsure = { installed: boolean; running: boolean; started: boolean; executable: string | null; detail: string };
type InstallProgress = { component: string; phase: string; downloaded: number; total: number | null; message: string };
type ComponentVariant = { id: string; label: string; url: string; sha256: string; size_bytes: number };
type ComponentSpec = { id: string; name: string; description: string; version: string; homepage: string; note: string; variants: ComponentVariant[] };
type ComponentInstallResult = { id: string; version: string; path: string; executable: string | null; already_installed: boolean; bytes: number };

const formatSize = (bytes: number) => (bytes >= 1073741824 ? `${(bytes / 1073741824).toFixed(1)} ГБ` : `${Math.round(bytes / 1048576)} МБ`);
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
type View = "chat" | "providers" | "settings" | "tools" | "documents" | "setup" | "monitor";

type ToolView = { name: string; description: string; permission: string };
type ToolOutcome = { status: string; approval_id: string | null; message: string; result: unknown };
type ToolAudit = { id: number; tool: string; target_path: string | null; status: string; detail: string | null; created_at_unix_ms: number };
type DocumentInfo = { path: string; format: string; bytes: number };
type DocumentContent = { path: string; format: string; text: string; metadata: unknown };
type McpServer = { id: number; name: string; command: string; args: string[]; enabled: boolean };
type AgentTask = { id: number; goal: string; status: string; plan: unknown; result: unknown; error: string | null; checkpoints: unknown[]; created_at_unix_ms: number; updated_at_unix_ms: number };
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
type EngineStatus = { id: string; capability: string; available: boolean; executable: string | null; detail: string };
type MediaCapability = { available: boolean; executable: string | null; version: string | null };
type ComfyCapability = { available: boolean; endpoint: string | null; scope: string };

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
  default_model: mode === "local" ? "llama3.2" : "gpt-4.1-mini",
  api_key: "",
  enabled: true,
});

const TEXT_EXTENSIONS = new Set([
  "txt", "md", "markdown", "csv", "json", "jsonl", "xml", "yaml", "yml", "log",
  "html", "htm", "css", "js", "jsx", "ts", "tsx", "py", "rs", "toml", "ini", "sql",
]);

const gibibytes = (bytes: number | null) =>
  bytes === null ? "недоступно" : `${(bytes / 1024 / 1024 / 1024).toFixed(1)} ГиБ`;

const CLOUD_PRESETS: Record<string, { name: string; base_url: string; model: string; keyUrl: string }> = {
  openai: { name: "OpenAI", base_url: "https://api.openai.com/v1", model: "gpt-4.1-mini", keyUrl: "https://platform.openai.com/api-keys" },
  openrouter: { name: "OpenRouter", base_url: "https://openrouter.ai/api/v1", model: "openai/gpt-4o-mini", keyUrl: "https://openrouter.ai/keys" },
  deepseek: { name: "DeepSeek", base_url: "https://api.deepseek.com/v1", model: "deepseek-chat", keyUrl: "https://platform.deepseek.com/api_keys" },
  groq: { name: "Groq", base_url: "https://api.groq.com/openai/v1", model: "llama-3.3-70b-versatile", keyUrl: "https://console.groq.com/keys" },
};

const hardwareStatusLabel: Record<DataStatus, string> = {
  available: "достоверно",
  partial: "частично",
  unavailable: "недоступно",
};

const gpuKindLabel = (kind: "integrated" | "discrete" | "software" | "unknown") => ({
  integrated: "Integrated · интегрированная",
  discrete: "Discrete · дискретная",
  software: "Software · программный",
  unknown: "Unknown · тип не определён",
})[kind];

const hardwareProfileLabel: Record<HardwareProfile, string> = {
  lite: "Lite · минимальный расход",
  balanced: "Balanced · баланс",
  performance: "Performance · максимум",
  advanced: "Advanced · ручная настройка",
};

const adviceBasisLabel: Record<HardwareProfileAdvice["basis"], string> = {
  measured: "по полным измерениям",
  partial: "по частичным измерениям",
  insufficient: "недостаточно данных",
};

function App() {
  const [view, setView] = useState<View>("chat");
  const [theme, setTheme] = useState(() => localStorage.getItem("uaw-theme") ?? "dark");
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
  const [toolAudit, setToolAudit] = useState<ToolAudit[]>([]);
  const [toolName, setToolName] = useState("project.list");
  const [toolPath, setToolPath] = useState("");
  const [toolContent, setToolContent] = useState("");
  const [toolResult, setToolResult] = useState("");
  const [pendingTool, setPendingTool] = useState<ToolOutcome | null>(null);
  const [documents, setDocuments] = useState<DocumentInfo[]>([]);
  const [documentPath, setDocumentPath] = useState("report.docx");
  const [documentTitle, setDocumentTitle] = useState("Документ UAW");
  const [documentText, setDocumentText] = useState("");
  const [openedDocument, setOpenedDocument] = useState<DocumentContent | null>(null);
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
  const [hideSoftwareAdapters, setHideSoftwareAdapters] = useState(true);
  const [engines, setEngines] = useState<EngineStatus[]>([]);
  const [mediaCapability, setMediaCapability] = useState<MediaCapability | null>(null);
  const [mediaSource, setMediaSource] = useState("input.mp4");
  const [mediaDestination, setMediaDestination] = useState("output.mp3");
  const [mediaResult, setMediaResult] = useState("");
  const [comfyCapability, setComfyCapability] = useState<ComfyCapability | null>(null);
  const [comfyWorkflow, setComfyWorkflow] = useState('{"1":{"class_type":"UNETLoader","inputs":{}}}');
  const [comfyPromptId, setComfyPromptId] = useState("");
  const [comfyResult, setComfyResult] = useState("");
  const [modelSource, setModelSource] = useState("input.glb");
  const [modelDestination, setModelDestination] = useState("output.stl");
  const [modelResult, setModelResult] = useState("");
  const [advanced, setAdvanced] = useState(() => localStorage.getItem("uaw-advanced") === "1");
  const [overlay, setOverlay] = useState<"support" | "about" | null>(null);
  const [wizardBusy, setWizardBusy] = useState<string | null>(null);
  const [wizardNote, setWizardNote] = useState<string | null>(null);
  const [ollamaMissing, setOllamaMissing] = useState(false);
  const [installProgress, setInstallProgress] = useState<InstallProgress | null>(null);
  const [componentCatalog, setComponentCatalog] = useState<ComponentSpec[]>([]);
  const [componentChoice, setComponentChoice] = useState<Record<string, string>>({});
  const [componentBusy, setComponentBusy] = useState<string | null>(null);
  const [componentNotes, setComponentNotes] = useState<Record<string, string>>({});
  const [cloudPreset, setCloudPreset] = useState("openai");
  const [cloudKey, setCloudKey] = useState("");
  const [cloudModel, setCloudModel] = useState("");
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const selectedIdRef = useRef<number | null>(null);

  const active = useMemo(() => conversations.find((item) => item.id === selectedId) ?? null, [conversations, selectedId]);
  const modeProviders = useMemo(() => providers.filter((item) => item.enabled && item.mode === newMode), [providers, newMode]);
  const hasEnabledProvider = useMemo(() => providers.some((item) => item.enabled), [providers]);

  useEffect(() => {
    localStorage.setItem("uaw-advanced", advanced ? "1" : "0");
  }, [advanced]);

  useEffect(() => {
    selectedIdRef.current = selectedId;
    setStreamingText("");
  }, [selectedId]);

  useEffect(() => {
    void invoke<DocumentInfo[]>("p3_list_documents").then(setDocuments).catch(() => undefined);
    void invoke<McpServer[]>("p2_list_mcp").then(setMcpServers).catch(() => undefined);
    void invoke<AgentTask[]>("p2_list_tasks").then(setTasks).catch(() => undefined);
    void invoke<EngineStatus[]>("p4_engines").then(setEngines).catch(() => undefined);
    void invoke<MediaCapability>("p4_media_capability").then(setMediaCapability).catch(() => undefined);
    void invoke<ComfyCapability>("p5_comfy_capability").then(setComfyCapability).catch(() => undefined);
    void invoke<ComponentSpec[]>("p5_components_catalog").then(setComponentCatalog).catch(() => undefined);
  }, []);

  useEffect(() => {
    const refresh = () => {
      void invoke<AgentTask[]>("p2_list_tasks").then(setTasks).catch(() => undefined);
    };
    const timer = window.setInterval(refresh, 3000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("uaw-theme", theme);
  }, [theme]);

  useEffect(() => {
    void bootstrap();
    let unlistenDelta: (() => void) | undefined;
    let unlistenError: (() => void) | undefined;
    let unlistenInstall: (() => void) | undefined;
    void listen<{ conversation_id: number; delta: string }>("uaw://chat-delta", (event) => {
      if (event.payload.conversation_id === selectedIdRef.current) {
        setStreamingText((current) => current + event.payload.delta);
      }
    }).then((fn) => { unlistenDelta = fn; });
    void listen<{ conversation_id: number; error: string }>("uaw://chat-error", (event) => {
      if (event.payload.conversation_id === selectedIdRef.current) setError(event.payload.error);
    }).then((fn) => { unlistenError = fn; });
    void listen<InstallProgress>("uaw://install-progress", (event) => {
      setInstallProgress(event.payload);
    }).then((fn) => { unlistenInstall = fn; });
    return () => { unlistenDelta?.(); unlistenError?.(); unlistenInstall?.(); };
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
      const [providerList, conversationList, generation, toolList, audit] = await Promise.all([
        invoke<Provider[]>("p1_list_providers"),
        invoke<Conversation[]>("p1_list_conversations"),
        invoke<GenerationSettings>("p1_generation_settings"),
        invoke<ToolView[]>("p2_list_tools"),
        invoke<ToolAudit[]>("p2_tool_history"),
      ]);
      setProviders(providerList);
      setConversations(conversationList);
      setGlobalGeneration(generation);
      setTools(toolList);
      setToolAudit(audit);
      const firstLocal = providerList.find((item) => item.enabled && item.mode === "local");
      const firstAny = providerList.find((item) => item.enabled);
      if (firstLocal) { setProviderId(firstLocal.id); setNewMode("local"); }
      else if (firstAny) { setProviderId(firstAny.id); setNewMode(firstAny.mode); }
      if (conversationList.length > 0) await selectConversation(conversationList[0].id);
    } catch (reason) {
      setError(String(reason));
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
      setMessages(await invoke<Message[]>("p1_messages", { conversationId: id }));
    } catch (reason) { setError(String(reason)); }
  }

  async function createConversation(): Promise<Conversation | null> {
    setError(null);
    const chosen = providers.find((item) => item.id === providerId && item.enabled && item.mode === newMode)
      ?? providers.find((item) => item.enabled && item.mode === newMode);
    if (!chosen) {
      setError(`Нет включённого провайдера для режима ${newMode === "local" ? "Local" : "Cloud"}. Добавьте его в настройках.`);
      setView("providers");
      setProviderForm(emptyProvider(newMode));
      return null;
    }
    setBusyAction("create");
    try {
      const created = await invoke<Conversation>("p1_create_conversation", {
        input: {
          title: "Новый диалог", mode: newMode, provider_id: chosen.id, model: chosen.default_model,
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
    if (!window.confirm("Удалить диалог и всю его историю?")) return;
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
      setNotice("Параметры диалога сохранены");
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
        setError(`Файл ${file.name} пока не поддерживается в чате. На этом этапе принимаются текстовые форматы.`);
        continue;
      }
      if (file.size > 250_000) { setError(`Файл ${file.name} превышает 250 КБ.`); continue; }
      if (next.length >= 8) { setError("Можно приложить не более 8 файлов."); break; }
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
      setMessages(await invoke<Message[]>("p1_messages", { conversationId: conversation.id }));
      await refreshConversations();
    } catch (reason) {
      setError(String(reason));
      try { setMessages(await invoke<Message[]>("p1_messages", { conversationId: conversation.id })); } catch { /* shown above */ }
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
      setNotice("Провайдер сохранён. API-ключ зашифрован Windows DPAPI и не возвращается в интерфейс.");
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
      setNotice(models.length ? `Загружено моделей: ${models.length}` : "Провайдер не сообщил доступные модели");
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function deleteProvider(id: number) {
    if (!window.confirm("Удалить провайдера? Диалоги останутся, но потребуют выбора другого провайдера.")) return;
    try { await invoke("p1_delete_provider", { id }); await refreshProviders(); }
    catch (reason) { setError(String(reason)); }
  }

  async function saveGenerationSettings() {
    try {
      const saved = await invoke<GenerationSettings>("p1_save_generation_settings", { settings: globalGeneration });
      setGlobalGeneration(saved); setNotice("Настройки генерации сохранены");
    } catch (reason) { setError(String(reason)); }
  }

  async function invokeTool() {
    setError(null); setToolResult(""); setPendingTool(null); setBusyAction("tool");
    try {
      const outcome = await invoke<ToolOutcome>("p2_invoke_tool", {
        input: { tool: toolName, path: toolPath || null, content: toolContent || null },
      });
      if (outcome.status === "confirmation_required") setPendingTool(outcome);
      else setToolResult(JSON.stringify(outcome, null, 2));
      setToolAudit(await invoke<ToolAudit[]>("p2_tool_history"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function confirmTool(approve: boolean) {
    if (!pendingTool?.approval_id) return;
    setBusyAction("tool-confirm"); setError(null);
    try {
      const outcome = await invoke<ToolOutcome>("p2_confirm_tool", { approvalId: pendingTool.approval_id, approve });
      setToolResult(JSON.stringify(outcome, null, 2)); setPendingTool(null);
      setToolAudit(await invoke<ToolAudit[]>("p2_tool_history"));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function createDocument() {
    setBusyAction("document-create"); setError(null); setNotice(null);
    try {
      const created = await invoke<DocumentContent>("p3_create_document", {
        input: { path: documentPath, title: documentTitle, content: documentText, sheets: null },
      });
      setOpenedDocument(created);
      setDocuments(await invoke<DocumentInfo[]>("p3_list_documents"));
      setNotice(`Документ создан: ${created.path}`);
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function openDocument(path: string) {
    setBusyAction(`document-open-${path}`); setError(null);
    try {
      const opened = await invoke<DocumentContent>("p3_read_document", { path });
      setOpenedDocument(opened); setDocumentPath(opened.path); setDocumentText(opened.text);
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function convertDocument() {
    if (!openedDocument) return;
    const destination = window.prompt("Новый путь с расширением (docx, odt, xlsx, ods, pptx, odp, pdf, txt, md, csv):", "converted.docx");
    if (!destination) return;
    setBusyAction("document-convert"); setError(null);
    try {
      const converted = await invoke<DocumentContent>("p3_convert_document", { input: { source: openedDocument.path, destination } });
      setOpenedDocument(converted); setDocuments(await invoke<DocumentInfo[]>("p3_list_documents"));
      setNotice(`Экспортировано: ${converted.path}`);
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function saveMcp() {
    setBusyAction("mcp-save"); setError(null);
    try {
      await invoke("p2_save_mcp", { input: { name: mcpName, command: mcpCommand, args: mcpArgs.split(/\s+/).filter(Boolean), enabled: true } });
      setMcpServers(await invoke<McpServer[]>("p2_list_mcp")); setMcpName(""); setMcpCommand(""); setMcpArgs("");
      setNotice("MCP-сервер сохранён");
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
      setMcpResult(`Отмена запрошена для активных операций: ${cancelled}`);
    } catch (reason) { setError(String(reason)); }
  }

  async function createTask() {
    if (!taskGoal.trim()) return;
    setBusyAction("task-create"); setError(null);
    try {
      await invoke<AgentTask>("p2_create_task", { input: { goal: taskGoal, mode: newMode, providerId: providerId } });
      setTasks(await invoke<AgentTask[]>("p2_list_tasks")); setTaskGoal(""); setNotice("Задача создана и передана планировщику; её можно отменить во время планирования");
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function confirmTask(id: number, approve: boolean) {
    setBusyAction(`task-${id}`); setError(null);
    try { await invoke("p2_confirm_task", { id, approve }); setTasks(await invoke<AgentTask[]>("p2_list_tasks")); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function cancelTask(id: number) {
    try { await invoke("p2_cancel_task", { id }); setTasks(await invoke<AgentTask[]>("p2_list_tasks")); }
    catch (reason) { setError(String(reason)); }
  }

  async function resumeTask(id: number) {
    setBusyAction(`task-${id}`); setError(null);
    try { await invoke("p2_resume_task", { id }); setTasks(await invoke<AgentTask[]>("p2_list_tasks")); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function loadHardware() {
    setBusyAction("hardware"); setError(null);
    try {
      const setup = await invoke<HardwareSetupView>("p4_hardware_setup");
      setHardware(setup.hardware);
      setHardwareAdvice(setup.advice);
      setSelectedHardwareProfile(setup.selected_profile);
      setHardwareProfileChoice(setup.selected_profile ?? "auto");
      setEngines(await invoke<EngineStatus[]>("p4_engines"));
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
      setNotice("Профиль оборудования сохранён локально. Загрузка движков и моделей не выполнялась.");
    }
    catch (reason) { setError(String(reason)); }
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
      const response = await invoke<{ prompt_id?: string }>("p5_comfy_submit", { workflow: JSON.parse(comfyWorkflow) });
      setComfyPromptId(response.prompt_id ?? ""); setComfyResult(JSON.stringify(response, null, 2));
    } catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function comfyHistory() {
    if (!comfyPromptId) return;
    setBusyAction("comfy-history"); setError(null);
    try { setComfyResult(JSON.stringify(await invoke("p5_comfy_history", { promptId: comfyPromptId }), null, 2)); }
    catch (reason) { setError(String(reason)); }
    finally { setBusyAction(null); }
  }

  async function collectComfyOutputs() {
    if (!comfyPromptId) return;
    setBusyAction("comfy-collect"); setError(null);
    try { setComfyResult(JSON.stringify(await invoke("p5_comfy_collect", { promptId: comfyPromptId }), null, 2)); }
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

  async function connectOllama() {
    setWizardBusy("ollama"); setWizardNote(null); setError(null);
    try {
      const ensure = await invoke<OllamaEnsure>("p1_ollama_ensure");
      if (!ensure.running) {
        setOllamaMissing(!ensure.installed);
        if (!ensure.installed) {
          setWizardNote("Ollama не найдена на этом компьютере. Нажмите «Установить Ollama автоматически» — UAW скачает установщик с ollama.com, проверит подпись и установит его. Можно установить и вручную с ollama.com/download.");
        } else {
          setWizardNote(`Ollama установлена (${ensure.executable ?? "ollama"}), но не ответила за 15 секунд. Откройте её из меню «Пуск» и нажмите кнопку ещё раз. Подробности: ${ensure.detail}`);
        }
        return;
      }
      setOllamaMissing(false);
      const existing = providers.find((item) => item.mode === "local" && item.kind === "ollama");
      const draft = {
        id: existing?.id ?? null, name: "Ollama (локально)", mode: "local" as const, kind: "ollama" as const,
        base_url: "http://127.0.0.1:11434", default_model: existing?.default_model || "llama3.2",
        api_key: null, enabled: false,
      };
      const saved = await invoke<Provider>("p1_save_provider", { input: draft });
      await refreshProviders();
      try {
        await invoke<string>("p1_test_provider", { id: saved.id });
        let model = saved.default_model;
        try {
          const models = await invoke<string[]>("p1_available_models", { id: saved.id });
          if (models.length > 0) model = models[0];
        } catch { /* оставляем модель по умолчанию */ }
        await invoke<Provider>("p1_save_provider", {
          input: { ...draft, id: saved.id, default_model: model, enabled: true },
        });
        await refreshProviders();
        setNewMode("local"); setProviderId(saved.id);
        setNotice(`Ollama подключена, выбрана модель «${model}». Напишите первое сообщение в чат.`);
      } catch (reason) {
        setWizardNote(`Ollama пока не отвечает на 127.0.0.1:11434. Если её ещё нет, скачайте с ollama.com/download, выполните «ollama pull llama3.2» и нажмите кнопку ещё раз. Подробности: ${String(reason)}`);
      }
    } catch (reason) { setError(String(reason)); }
    finally { setWizardBusy(null); }
  }

  async function installOllama() {
    setWizardBusy("install"); setWizardNote(null); setError(null); setInstallProgress(null);
    try {
      const ensure = await invoke<OllamaEnsure>("p1_ollama_install");
      if (ensure.running) {
        setOllamaMissing(false);
        await connectOllama();
      } else {
        setWizardNote(`Ollama установлена (${ensure.executable ?? "ollama"}), но не запустилась автоматически. Откройте её из меню «Пуск» и нажмите «Подключить Ollama». Подробности: ${ensure.detail}`);
      }
    } catch (reason) {
      setWizardNote(`Не удалось установить Ollama автоматически: ${String(reason)}. Можно скачать её вручную с ollama.com/download и установить как обычную программу.`);
    } finally {
      setWizardBusy(null); setInstallProgress(null);
    }
  }

  async function connectCloud() {
    const preset = CLOUD_PRESETS[cloudPreset];
    if (!cloudKey.trim()) { setWizardNote("Сначала вставьте API-ключ. Он сохранится под защитой Windows DPAPI и не будет показываться в интерфейсе."); return; }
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
        setNotice(`${preset.name} подключён. Ключ сохранён под защитой Windows DPAPI — можно писать в чат.`);
      } catch (reason) {
        setWizardNote(`${preset.name}: ключ сохранён, но проверка не прошла. Проверьте ключ и доступ в интернет и нажмите кнопку ещё раз. Подробности: ${String(reason)}`);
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
      setError("Не удалось скопировать текст в буфер обмена");
    }
  }

  function recommendedVariant(comp: ComponentSpec): string {
    if (comp.id !== "comfyui") return comp.variants[0].id;
    const gpus = hardware?.gpus ?? [];
    const hasVendor = (vendor: number) => gpus.some((gpu) => gpu.vendor_id === vendor);
    const pick = hasVendor(0x10de) ? "nvidia" : hasVendor(0x1002) ? "amd" : hasVendor(0x8086) ? "intel" : "nvidia";
    return comp.variants.some((item) => item.id === pick) ? pick : comp.variants[0].id;
  }

  async function installComponent(comp: ComponentSpec) {
    const variant = componentChoice[comp.id] ?? recommendedVariant(comp);
    setComponentBusy(comp.id); setInstallProgress(null); setError(null);
    setComponentNotes((notes) => ({ ...notes, [comp.id]: "" }));
    try {
      const result = await invoke<ComponentInstallResult>("p5_component_install", { component: comp.id, variant });
      setEngines(await invoke<EngineStatus[]>("p4_engines"));
      setComponentNotes((notes) => ({ ...notes, [comp.id]: result.already_installed ? "Уже установлено" : `Готово: ${result.executable ?? result.path}` }));
    } catch (reason) {
      setComponentNotes((notes) => ({ ...notes, [comp.id]: `Не удалось установить: ${String(reason)}` }));
    } finally {
      setComponentBusy(null); setInstallProgress(null);
    }
  }

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand"><span className="brand-mark">U</span><div><strong>UAW</strong><small>Universal AI Workstation</small></div></div>
        {hasEnabledProvider ? (
          <>
            <button className="primary wide" onClick={() => void createConversation()} disabled={busyAction === "create"}>＋ Новый диалог</button>
            <div className="mode-switch" aria-label="Режим нового диалога">
              <button className={newMode === "local" ? "active" : ""} onClick={() => switchMode("local")}>Local</button>
              <button className={newMode === "cloud" ? "active" : ""} onClick={() => switchMode("cloud")}>Cloud</button>
            </div>
          </>
        ) : null}
        {hasEnabledProvider || conversations.length > 0 ? (
          <>
            <div className="sidebar-label">Диалоги</div>
            <div className="conversation-list">
              {conversations.length === 0 ? <p className="muted">История появится после первого сообщения.</p> : conversations.map((item) => (
                <div key={item.id} className={`conversation ${selectedId === item.id ? "selected" : ""}`}>
                  <button className="conversation-main" onClick={() => void selectConversation(item.id)}>
                    <span className="conversation-title">{item.title}</span>
                    <span className="conversation-meta"><b>{item.mode}</b> · {item.model}</span>
                  </button>
                  <button className="icon-button" title="Удалить диалог" onClick={() => void deleteConversation(item.id)}>×</button>
                </div>
              ))}
            </div>
          </>
        ) : <div className="sidebar-spacer" />}
        <nav className="sidebar-nav">
          <button className={view === "chat" ? "active" : ""} onClick={() => setView("chat")}><Icon name="chat" />Чат</button>
          <button className={view === "providers" ? "active" : ""} onClick={() => setView("providers")}><Icon name="models" />Подключение и модели</button>
          <button className={view === "settings" ? "active" : ""} onClick={() => setView("settings")}><Icon name="settings" />Настройки</button>
          {advanced ? (
            <>
              <button className={view === "tools" ? "active" : ""} onClick={() => setView("tools")}><Icon name="tools" />Инструменты и MCP</button>
              <button className={view === "documents" ? "active" : ""} onClick={() => setView("documents")}><Icon name="documents" />Документы</button>
              <button className={view === "setup" ? "active" : ""} onClick={() => setView("setup")}><Icon name="setup" />Оборудование и движки</button>
              <button className={view === "monitor" ? "active" : ""} onClick={() => setView("monitor")}><Icon name="monitor" />Нагрузка системы</button>
              <div className="nav-soon" title="Появится в следующих версиях">Управление ПК <span className="soon-badge">в разработке</span></div>
              <div className="nav-soon" title="Появится в следующих версиях">Музыка и аудио <span className="soon-badge">в разработке</span></div>
            </>
          ) : null}
        </nav>
        <div className="sidebar-footer">
          <button className="sidebar-foot-btn support" onClick={() => setOverlay("support")}><Icon name="support" size={17} />Поддержать проект</button>
          <button className="sidebar-foot-btn" onClick={() => setOverlay("about")}><Icon name="info" size={17} />О программе</button>
          <label className="switch-row">
            <input
              type="checkbox"
              checked={advanced}
              onChange={(event) => {
                setAdvanced(event.target.checked);
                if (!event.target.checked && !["chat", "providers", "settings"].includes(view)) setView("chat");
              }}
            />
            Расширенный режим
          </label>
        </div>
      </aside>

      <section className="workspace">
        <header className="topbar">
          <div><span className="topbar-label">Рабочее пространство</span><h1>{view === "chat" ? (!hasEnabledProvider ? "Подключение ИИ" : active?.title ?? "Новый диалог") : view === "providers" ? "Подключение и модели" : view === "tools" ? "Инструменты и MCP" : view === "documents" ? "Документы и таблицы" : view === "setup" ? "Оборудование и движки" : view === "monitor" ? "Нагрузка системы" : "Настройки"}</h1></div>
          <div className="top-actions">
            {active ? <span className={`badge ${active.mode}`}>{active.mode === "local" ? "LOCAL ONLY" : "CLOUD"}</span> : null}
            <button className="ghost theme-toggle" onClick={() => setTheme(theme === "dark" ? "light" : "dark")}><Icon name={theme === "dark" ? "sun" : "moon"} size={16} />{theme === "dark" ? "Светлая" : "Тёмная"}</button>
          </div>
        </header>

        {error ? <div className="alert error" role="alert"><strong>Ошибка</strong><span>{error}</span><button onClick={() => setError(null)}>×</button></div> : null}
        {notice ? <div className="alert success"><span>{notice}</span><button onClick={() => setNotice(null)}>×</button></div> : null}

        {view === "chat" && !hasEnabledProvider ? (
          <div className="page-scroll welcome">
            <div className="welcome-hero">
              <span className="brand-mark large">U</span>
              <h2>Добро пожаловать в UAW</h2>
              <p>Осталось подключить искусственный интеллект. Выберите бесплатный локальный вариант или облачную модель — всё настроится за пару кликов.</p>
            </div>
            <div className="wizard-grid">
              <article className="wizard-card">
                <span className="wizard-emoji">🖥️</span>
                <h3>Локальный ИИ — бесплатно</h3>
                <p>Модели работают на вашем компьютере. Данные никуда не уходят, интернет не нужен.</p>
                <button className="primary wide" onClick={() => void connectOllama()} disabled={wizardBusy === "ollama" || wizardBusy === "install"}>
                  {wizardBusy === "ollama" ? "Проверяем и запускаем Ollama…" : "Подключить Ollama"}
                </button>
                {ollamaMissing ? (
                  <button className="secondary wide" onClick={() => void installOllama()} disabled={wizardBusy === "install"}>
                    {wizardBusy === "install" ? "Скачиваем и устанавливаем Ollama…" : "Установить Ollama автоматически"}
                  </button>
                ) : null}
                {wizardBusy === "install" && installProgress ? (
                  <div className="install-progress">
                    <div className="install-bar"><span style={{ width: installProgress.total ? `${Math.min(100, Math.round((installProgress.downloaded / installProgress.total) * 100))}%` : "100%" }} /></div>
                    <span className="muted">{installProgress.message}{installProgress.total ? ` · ${Math.min(100, Math.round((installProgress.downloaded / installProgress.total) * 100))}%` : ""}</span>
                  </div>
                ) : null}
                <p className="wizard-hint">Кнопка сама найдёт Ollama на этом компьютере, при необходимости запустит её и выберет установленную модель. Если Ollama ещё нет — её можно установить здесь же: UAW скачает официальный установщик с <a href="https://ollama.com/download" target="_blank" rel="noreferrer">ollama.com</a>, проверит подпись и установит его.</p>
              </article>
              <article className="wizard-card">
                <span className="wizard-emoji">☁️</span>
                <h3>Облачные модели</h3>
                <p>Самые сильные модели через API. Понадобится ключ выбранного сервиса; оплата — напрямую провайдеру.</p>
                <div className="preset-row">
                  {Object.entries(CLOUD_PRESETS).map(([id, item]) => (
                    <button key={id} type="button" className={cloudPreset === id ? "chip active" : "chip"} onClick={() => { setCloudPreset(id); setCloudModel(""); }}>{item.name}</button>
                  ))}
                </div>
                <label>API-ключ<input type="password" autoComplete="off" placeholder="Вставьте ключ…" value={cloudKey} onChange={(event) => setCloudKey(event.target.value)} /></label>
                <label>Модель<input value={cloudModel} placeholder={CLOUD_PRESETS[cloudPreset].model} onChange={(event) => setCloudModel(event.target.value)} /></label>
                <button className="primary wide" onClick={() => void connectCloud()} disabled={wizardBusy === "cloud"}>
                  {wizardBusy === "cloud" ? "Подключаем…" : `Подключить ${CLOUD_PRESETS[cloudPreset].name}`}
                </button>
                <p className="wizard-hint">Ключ хранится только на этом компьютере под защитой Windows DPAPI. Где взять ключ: <a href={CLOUD_PRESETS[cloudPreset].keyUrl} target="_blank" rel="noreferrer">{CLOUD_PRESETS[cloudPreset].keyUrl.replace("https://", "")}</a>.</p>
              </article>
            </div>
            {wizardNote ? <div className="wizard-note">{wizardNote}</div> : null}
            <p className="wizard-foot">Подробную настройку можно открыть в разделе «Подключение и модели».</p>
          </div>
        ) : null}

        {view === "chat" && hasEnabledProvider ? (
          <>
            <div className="chat-toolbar">
              <div className="segmented">
                <button className={newMode === "local" ? "active" : ""} onClick={() => switchMode("local")}>Local</button>
                <button className={newMode === "cloud" ? "active" : ""} onClick={() => switchMode("cloud")}>Cloud</button>
              </div>
              <select value={providerId ?? ""} onChange={(event) => setProviderId(Number(event.target.value) || null)}>
                {modeProviders.map((item) => <option key={item.id} value={item.id}>{item.name} · {item.default_model}</option>)}
              </select>
              {active ? <span className="model-chip">Модель: <strong>{active.model}</strong></span> : null}
            </div>

            <div className="messages" aria-live="polite">
              {messages.length === 0 && !streaming ? <div className="empty-state"><span className="brand-mark large">U</span><h2>Начните диалог</h2><p>Выберите Local или Cloud и отправьте сообщение. Режим закрепляется за диалогом; скрытого перехода между ними нет.</p></div> : null}
              {messages.map((message) => (
                <article key={message.id} className={`message ${message.role} ${message.status}`}>
                  <div className="message-role">{message.role === "user" ? "Вы" : "UAW"}{message.status !== "complete" ? <span>{message.status}</span> : null}</div>
                  <div className="message-content">{message.content || (message.status === "error" ? "Ответ не получен" : "")}</div>
                  {message.error ? <details className="message-error"><summary>Подробности ошибки</summary>{message.error}</details> : null}
                </article>
              ))}
              {streaming ? <article className="message assistant streaming"><div className="message-role">UAW <span>генерация…</span></div><div className="message-content">{streamingText || <span className="typing">Ожидание ответа модели</span>}</div></article> : null}
            </div>

            {active ? (
              <details className="conversation-settings">
                <summary>Параметры этого диалога</summary>
                <div className="settings-grid">
                  <label>Модель<input value={editModel} onChange={(event) => setEditModel(event.target.value)} list={`models-${active.provider_id}`} /></label>
                  <label>Температура<input type="number" min="0" max="2" step="0.1" value={editTemperature} onChange={(event) => setEditTemperature(Number(event.target.value))} /></label>
                  <label>Максимум токенов<input type="number" min="1" max="32768" value={editMaxTokens} onChange={(event) => setEditMaxTokens(Number(event.target.value))} /></label>
                  <label className="full">Системная инструкция<textarea rows={3} value={editSystem} onChange={(event) => setEditSystem(event.target.value)} /></label>
                  <button className="secondary" onClick={() => void saveConversationSettings()} disabled={busyAction === "save-conversation"}>Сохранить параметры диалога</button>
                </div>
                {active.provider_id ? <datalist id={`models-${active.provider_id}`}>{(modelsByProvider[active.provider_id] ?? []).map((name) => <option key={name} value={name} />)}</datalist> : null}
              </details>
            ) : null}

            <div className="composer-wrap">
              {attachments.length > 0 ? <div className="attachments">{attachments.map((file, index) => <span key={`${file.name}-${index}`}>{file.name}<button onClick={() => setAttachments((items) => items.filter((_, i) => i !== index))}>×</button></span>)}</div> : null}
              <div className="composer">
                <label className="attach-button" title="Прикрепить текстовый файл">＋<input type="file" multiple accept=".txt,.md,.markdown,.csv,.json,.jsonl,.xml,.yaml,.yml,.log,.html,.css,.js,.jsx,.ts,.tsx,.py,.rs,.toml,.ini,.sql" onChange={(event) => void attachFiles(event.target.files)} /></label>
                <textarea value={input} onChange={(event) => setInput(event.target.value)} placeholder={active ? `Сообщение для ${active.model}…` : "Создайте диалог и напишите сообщение…"} onKeyDown={(event) => { if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); void sendMessage(); } }} />
                {streaming ? <button className="danger" onClick={() => void cancelGeneration()}>Остановить</button> : <button className="primary" onClick={() => void sendMessage()} disabled={!input.trim() && attachments.length === 0}>Отправить</button>}
              </div>
              <small className="composer-hint">Enter — отправить, Shift+Enter — новая строка. Вложения на этом этапе: текстовые файлы до 250 КБ.</small>
            </div>
          </>
        ) : null}

        {view === "providers" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>Подключённые провайдеры</h2><p>Local принимает только localhost/loopback. Cloud использует HTTPS. Ключи шифруются DPAPI для текущего пользователя Windows.</p></div><button className="primary" onClick={() => startEditProvider()}>＋ Добавить</button></div>
            <div className="provider-grid">
              {providers.map((item) => (
                <article className="card provider-card" key={item.id}>
                  <div className="card-top"><span className={`badge ${item.mode}`}>{item.mode}</span><span className="muted">{item.kind}</span></div>
                  <h3>{item.name}</h3><p className="mono">{item.base_url}</p>
                  <dl><dt>Модель по умолчанию</dt><dd>{item.default_model}</dd><dt>Секрет</dt><dd>{item.has_api_key ? "DPAPI ciphertext сохранён" : "не задан"}</dd><dt>Состояние</dt><dd>{item.enabled ? "включён" : "выключен"}</dd></dl>
                  <div className="card-actions"><button onClick={() => startEditProvider(item)}>Изменить</button><button onClick={() => void testProvider(item.id)} disabled={busyAction === `test-${item.id}`}>Проверить</button><button onClick={() => void loadModels(item.id)} disabled={busyAction === `models-${item.id}`}>Модели</button><button className="danger-text" onClick={() => void deleteProvider(item.id)}>Удалить</button></div>
                  {(modelsByProvider[item.id]?.length ?? 0) > 0 ? <div className="model-list">{modelsByProvider[item.id].slice(0, 12).map((name) => <span key={name}>{name}</span>)}</div> : null}
                </article>
              ))}
            </div>
            <form className="panel provider-form" onSubmit={(event) => { event.preventDefault(); void saveProvider(); }}>
              <div className="section-heading"><div><h2>{providerForm.id ? "Изменить провайдера" : "Новый провайдер"}</h2><p>Поддерживаются OpenAI-compatible API и Ollama.</p></div></div>
              <div className="settings-grid">
                <label>Название<input required value={providerForm.name} onChange={(e) => setProviderForm({ ...providerForm, name: e.target.value })} /></label>
                <label>Режим<select value={providerForm.mode} onChange={(e) => { const mode = e.target.value as Mode; setProviderForm({ ...providerForm, mode, kind: mode === "local" ? "ollama" : "openai_compatible", base_url: mode === "local" ? "http://127.0.0.1:11434" : "https://api.openai.com/v1" }); }}><option value="local">Local</option><option value="cloud">Cloud</option></select></label>
                <label>Тип<select value={providerForm.kind} onChange={(e) => setProviderForm({ ...providerForm, kind: e.target.value as ProviderKind })}><option value="ollama">Ollama</option><option value="openai_compatible">OpenAI-compatible</option></select></label>
                <label>Base URL<input required value={providerForm.base_url} onChange={(e) => setProviderForm({ ...providerForm, base_url: e.target.value })} /></label>
                <label>Модель по умолчанию<input required value={providerForm.default_model} onChange={(e) => setProviderForm({ ...providerForm, default_model: e.target.value })} /></label>
                <label>API key {providerForm.id ? "(оставьте пустым, чтобы сохранить прежний)" : ""}<input type="password" autoComplete="off" value={providerForm.api_key} onChange={(e) => setProviderForm({ ...providerForm, api_key: e.target.value })} /></label>
                <label className="checkbox"><input type="checkbox" checked={providerForm.enabled} onChange={(e) => setProviderForm({ ...providerForm, enabled: e.target.checked })} /> Провайдер включён</label>
              </div>
              <div className="form-actions"><button className="primary" type="submit" disabled={busyAction === "save-provider"}>Сохранить</button><button type="button" onClick={() => startEditProvider()}>Очистить</button></div>
            </form>
          </div>
        ) : null}

        {view === "settings" ? (
          <div className="page-scroll">
            <form className="panel narrow" onSubmit={(event) => { event.preventDefault(); void saveGenerationSettings(); }}>
              <h2>Настройки по умолчанию для новых диалогов</h2><p>Параметры существующего диалога изменяются в панели под чатом и не меняют режим Local/Cloud.</p>
              <div className="settings-grid">
                <label>Температура<input type="number" min="0" max="2" step="0.1" value={globalGeneration.temperature} onChange={(e) => setGlobalGeneration({ ...globalGeneration, temperature: Number(e.target.value) })} /></label>
                <label>Максимум токенов<input type="number" min="1" max="32768" value={globalGeneration.max_tokens} onChange={(e) => setGlobalGeneration({ ...globalGeneration, max_tokens: Number(e.target.value) })} /></label>
              </div>
              <button className="primary" type="submit">Сохранить настройки</button>
            </form>
            <div className="panel narrow"><h2>Где хранятся данные</h2><p>Диалоги, сообщения и настройки находятся в SQLite внутри выбранного пользовательского корня UAW. API-ключи записываются только как Windows DPAPI ciphertext и никогда не возвращаются renderer.</p></div>
          </div>
        ) : null}

        {view === "tools" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>Локальные инструменты</h2><p>Пути ограничены каталогом projects внутри пользовательского корня. Запись, создание каталогов и удаление требуют отдельного подтверждения; произвольные команды и сетевые инструменты запрещены.</p></div></div>
            <div className="provider-grid">
              {tools.map((item) => <article className="card" key={item.name}><div className="card-top"><strong>{item.name}</strong><span className={`badge ${item.permission === "allow" ? "local" : item.permission === "deny" ? "cloud" : ""}`}>{item.permission}</span></div><p>{item.description}</p></article>)}
            </div>
            <form className="panel provider-form" onSubmit={(event) => { event.preventDefault(); void invokeTool(); }}>
              <h2>Вызвать инструмент</h2>
              <div className="settings-grid">
                <label>Инструмент<select value={toolName} onChange={(event) => { setToolName(event.target.value); setPendingTool(null); setToolResult(""); }}>{tools.map((item) => <option key={item.name} value={item.name}>{item.name}</option>)}</select></label>
                <label>Относительный путь<input value={toolPath} placeholder="например, notes/plan.md" onChange={(event) => setToolPath(event.target.value)} /></label>
                <label className="full">Содержимое для project.write_text<textarea rows={7} value={toolContent} onChange={(event) => setToolContent(event.target.value)} /></label>
              </div>
              <button className="primary" type="submit" disabled={busyAction === "tool"}>Выполнить</button>
              {pendingTool ? <div className="confirm-box"><strong>{pendingTool.message}</strong><p>Подтверждение привязано к одному вызову и действует 5 минут. Повторно использовать его нельзя.</p><div className="form-actions"><button className="primary" type="button" onClick={() => void confirmTool(true)} disabled={busyAction === "tool-confirm"}>Подтвердить</button><button className="danger" type="button" onClick={() => void confirmTool(false)} disabled={busyAction === "tool-confirm"}>Отклонить</button></div></div> : null}
              {toolResult ? <pre className="result-view">{toolResult}</pre> : null}
            </form>
            <div className="panel"><h2>Журнал вызовов</h2><div className="audit-list">{toolAudit.length === 0 ? <p>Вызовов ещё не было.</p> : toolAudit.map((item) => <div key={item.id}><span>{new Date(item.created_at_unix_ms).toLocaleTimeString("ru-RU")}</span><strong>{item.tool}</strong><code>{item.status}</code><em>{item.target_path ?? "—"}</em></div>)}</div></div>
            <div className="panel"><div className="section-heading"><div><h2>MCP-серверы</h2><p>Внешний процесс запускается с явно заданной команды и аргументов. Его инструменты доступны только через MCP; встроенный Tool Gateway остаётся deny-by-default.</p></div></div>
              <div className="provider-grid">{mcpServers.map((server) => <article className="card" key={server.id}><h3>{server.name}</h3><p className="mono">{server.command} {server.args.join(" ")}</p><button onClick={() => void discoverMcp(server.id)} disabled={busyAction === `mcp-${server.id}`}>Обнаружить tools/list</button>{busyAction === `mcp-${server.id}` ? <button className="danger" onClick={() => void cancelMcp(server.id)}>Отменить операцию</button> : null}</article>)}</div>
              <form className="settings-grid" onSubmit={(event) => { event.preventDefault(); void saveMcp(); }}><label>Название<input value={mcpName} onChange={(event) => setMcpName(event.target.value)} required /></label><label>Команда<input value={mcpCommand} onChange={(event) => setMcpCommand(event.target.value)} required /></label><label>Аргументы через пробел<input value={mcpArgs} onChange={(event) => setMcpArgs(event.target.value)} /></label><button className="secondary" type="submit" disabled={busyAction === "mcp-save"}>Добавить MCP</button></form>
              {mcpResult ? <pre className="result-view">{mcpResult}</pre> : null}
            </div>
            <div className="panel"><h2>Задачи агента</h2><p>Планировщик использует выбранный Local или Cloud-провайдер. Каждый шаг сохраняется как checkpoint; запись и удаление приостанавливают задачу до подтверждения.</p>
              <div className="composer"><textarea value={taskGoal} onChange={(event) => setTaskGoal(event.target.value)} placeholder="Опишите задачу для выбранного провайдера…" /><button className="primary" onClick={() => void createTask()} disabled={busyAction === "task-create" || !taskGoal.trim()}>Запланировать</button></div>
              <div className="audit-list">{tasks.map((task) => <div key={task.id}><span>#{task.id}</span><strong>{task.status}</strong><em>{task.goal}</em>{task.status === "awaiting_confirmation" ? <><button onClick={() => void confirmTask(task.id, true)} disabled={busyAction === `task-${task.id}`}>Подтвердить</button><button className="danger" onClick={() => void confirmTask(task.id, false)} disabled={busyAction === `task-${task.id}`}>Отклонить</button></> : null}{["planning", "planned", "running"].includes(task.status) ? <button onClick={() => void cancelTask(task.id)}>Отменить</button> : null}{task.status === "failed" ? <button onClick={() => void resumeTask(task.id)} disabled={busyAction === `task-${task.id}`}>Повторить с checkpoint</button> : null}</div>)}</div>
            </div>
          </div>
        ) : null}

        {view === "documents" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>Документы и таблицы</h2><p>DOCX, ODT, XLSX, ODS, PPTX, ODP, PDF, TXT, Markdown и CSV. Файлы находятся только в каталоге documents пользовательского хранилища.</p></div></div>
            <div className="provider-grid">
              {documents.map((item) => <article className="card" key={item.path}><div className="card-top"><span className="badge">{item.format}</span><span className="muted">{item.bytes} байт</span></div><h3>{item.path}</h3><button onClick={() => void openDocument(item.path)} disabled={busyAction === `document-open-${item.path}`}>Открыть и извлечь текст</button></article>)}
            </div>
            <form className="panel provider-form" onSubmit={(event) => { event.preventDefault(); void createDocument(); }}>
              <h2>Создать или перезаписать документ</h2>
              <div className="settings-grid">
                <label>Относительный путь<input required value={documentPath} onChange={(event) => setDocumentPath(event.target.value)} placeholder="reports/plan.docx" /></label>
                <label>Заголовок<input value={documentTitle} onChange={(event) => setDocumentTitle(event.target.value)} /></label>
                <label className="full">Содержимое<textarea rows={10} value={documentText} onChange={(event) => setDocumentText(event.target.value)} /></label>
              </div>
              <button className="primary" type="submit" disabled={busyAction === "document-create"}>Создать документ</button>
            </form>
            {openedDocument ? <div className="panel"><div className="section-heading"><div><h2>{openedDocument.path}</h2><p>Извлечённый текст · {openedDocument.format}</p></div><button onClick={() => void convertDocument()} disabled={busyAction === "document-convert"}>Экспортировать</button></div><pre className="result-view">{openedDocument.text || "Текст не извлечён"}</pre></div> : null}
          </div>
        ) : null}

        {view === "setup" ? (
          <div className="page-scroll">
            <div className="section-heading"><div><h2>Оборудование и внешние движки</h2><p>Диагностика показывает фактически доступные программы. Отсутствующие движки можно установить ниже из каталога: UAW скачает официальный архив, сверит SHA-256 и распакует его без прав администратора.</p></div><button className="primary" onClick={() => void loadHardware()} disabled={busyAction === "hardware"}>Обновить диагностику</button></div>
            <div className="panel">
              <h2>Компоненты</h2>
              <p className="muted">Версии, ссылки и контрольные суммы зафиксированы в каталоге UAW. После загрузки файл проверяется по SHA-256; при несовпадении установка отменяется. Всё ставится в папку данных UAW.</p>
              <div className="component-grid">
                {componentCatalog.map((comp) => {
                  const installed = engines.find((engine) => engine.id === comp.id)?.available ?? false;
                  const busy = componentBusy === comp.id;
                  const variant = componentChoice[comp.id] ?? recommendedVariant(comp);
                  const shown = comp.variants.find((item) => item.id === variant) ?? comp.variants[0];
                  const percent = progressPercent(installProgress);
                  return (
                    <article className="component-card" key={comp.id}>
                      <div className="card-top"><strong>{comp.name}</strong><span className={`badge ${installed ? "local" : ""}`}>{installed ? "установлено" : "не установлено"}</span></div>
                      <p className="muted">{comp.description}</p>
                      <p className="muted small">{comp.note}</p>
                      {comp.variants.length > 1 ? (
                        <label>Вариант
                          <select value={variant} onChange={(event) => setComponentChoice((choices) => ({ ...choices, [comp.id]: event.target.value }))} disabled={busy}>
                            {comp.variants.map((item) => <option key={item.id} value={item.id}>{item.label} · {formatSize(item.size_bytes)}</option>)}
                          </select>
                        </label>
                      ) : <p className="muted small">Размер загрузки: {formatSize(shown.size_bytes)}</p>}
                      <button className={installed ? "secondary" : "primary"} onClick={() => void installComponent(comp)} disabled={busy || installed}>
                        {busy ? "Устанавливаем…" : installed ? "Установлено" : `Установить · ${formatSize(shown.size_bytes)}`}
                      </button>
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
              </div>
            </div>
            {hardware ? (
              <div className="panel">
                <h2>{hardware.os_name} · {hardware.architecture}</h2>
                <dl>
                  <dt>CPU</dt>
                  <dd>
                    {hardware.cpu ?? "название недоступно"} · физических ядер: {hardware.cpu_cores ?? "неизвестно"} · логических потоков: {hardware.cpu_logical_threads ?? "неизвестно"}{hardware.cpu_max_clock_mhz ? ` · до ${hardware.cpu_max_clock_mhz} МГц` : ""}
                  </dd>
                  <dt>RAM</dt>
                  <dd>
                    всего {gibibytes(hardware.ram_bytes)} · доступно {gibibytes(hardware.ram_available_bytes)} · занято {gibibytes(hardware.ram_used_bytes)}
                  </dd>
                </dl>
                <p className="muted">CPU: {hardware.cpu_source} ({hardwareStatusLabel[hardware.cpu_status]}). RAM: {hardware.ram_source ?? "источник недоступен"} ({hardwareStatusLabel[hardware.ram_status]}).</p>
                <div className="section-heading">
                  <h3>Физические GPU · {hardware.gpu_source} ({hardwareStatusLabel[hardware.gpu_status]})</h3>
                  <label><input type="checkbox" checked={hideSoftwareAdapters} onChange={(event) => setHideSoftwareAdapters(event.target.checked)} /> Скрывать программные адаптеры</label>
                </div>
                {hardware.gpus.filter((gpu) => gpu.kind !== "software").length ? (
                  <div className="provider-grid">
                    {hardware.gpus.filter((gpu) => gpu.kind !== "software").map((gpu, index) => (
                      <article className="card" key={`${gpu.name ?? "gpu"}-${index}`}>
                        <div className="card-top"><strong>{gpu.name ?? `GPU ${index + 1}`}</strong><span className="badge">{gpuKindLabel(gpu.kind)}</span></div>
                        <p>Dedicated VRAM: {gpu.memory_status === "available" ? gibibytes(gpu.adapter_ram_bytes) : "не сообщается источником"}</p>
                        <p>Shared memory: {gpu.memory_status === "available" ? gibibytes(gpu.shared_system_memory_bytes) : "не сообщается источником"}</p>
                        {gpu.vendor_id !== null && gpu.device_id !== null ? <p className="mono">Vendor 0x{gpu.vendor_id.toString(16).padStart(4, "0")} · Device 0x{gpu.device_id.toString(16).padStart(4, "0")}</p> : null}
                        <p>Драйвер: {gpu.driver_version ?? "недоступен"}</p>
                        <p className="muted">Источник: {gpu.source} · память: {gpu.memory_source ?? "нет данных"} ({hardwareStatusLabel[gpu.memory_status]})</p>
                      </article>
                    ))}
                  </div>
                ) : <p>Физические GPU не обнаружены доступными источниками.</p>}
                {hardware.gpus.some((gpu) => gpu.kind === "software") ? (
                  <>
                    <h3>Программные адаптеры · {hardware.gpus.filter((gpu) => gpu.kind === "software").length}</h3>
                    {hideSoftwareAdapters ? (
                      <p className="muted">Программные адаптеры скрыты в основном списке и сохранены в диагностическом отчёте. Снимите флажок, чтобы показать их.</p>
                    ) : (
                      <div className="provider-grid">
                        {hardware.gpus.filter((gpu) => gpu.kind === "software").map((gpu, index) => (
                          <article className="card" key={`software-${gpu.name ?? "adapter"}-${index}`}>
                            <div className="card-top"><strong>{gpu.name ?? `Software adapter ${index + 1}`}</strong><span className="badge">{gpuKindLabel(gpu.kind)}</span></div>
                            <p>Dedicated VRAM: {gpu.memory_status === "available" ? gibibytes(gpu.adapter_ram_bytes) : "не сообщается источником"}</p>
                            <p>Shared memory: {gpu.memory_status === "available" ? gibibytes(gpu.shared_system_memory_bytes) : "не сообщается источником"}</p>
                            {gpu.vendor_id !== null && gpu.device_id !== null ? <p className="mono">Vendor 0x{gpu.vendor_id.toString(16).padStart(4, "0")} · Device 0x{gpu.device_id.toString(16).padStart(4, "0")}</p> : null}
                            <p className="muted">Источник: {gpu.source} · память: {gpu.memory_source ?? "нет данных"} ({hardwareStatusLabel[gpu.memory_status]})</p>
                          </article>
                        ))}
                      </div>
                    )}
                  </>
                ) : null}
                <h3>Накопители · {hardware.storage_source} ({hardwareStatusLabel[hardware.storage_status]})</h3>
                {hardware.physical_disks.map((disk, index) => (
                  <p key={disk.device_id ?? `disk-${index}`}>{disk.device_id ?? `Диск ${index + 1}`}: {disk.model ?? "модель недоступна"} · {gibibytes(disk.size_bytes)}{disk.interface_type ? ` · ${disk.interface_type}` : ""}</p>
                ))}
                {hardware.disks.map((disk) => (
                  <p key={disk.device_id}>{disk.device_id}: свободно {gibibytes(disk.free_bytes)} из {gibibytes(disk.total_bytes)}</p>
                ))}
                {hardware.detection_warnings.length ? <><h3>Предупреждения источников</h3>{hardware.detection_warnings.map((warning) => <p className="muted" key={warning}>{warning}</p>)}</> : null}
              </div>
            ) : <div className="panel"><p>Нажмите «Обновить диагностику», чтобы прочитать RAM через Windows API, GPU через DXGI, а CPU и накопители через независимые CIM-запросы.</p></div>}
            {hardwareAdvice ? (
              <div className="panel">
                <h2>Профиль оборудования</h2>
                <p>
                  Рекомендация: <strong>{hardwareAdvice.recommended_profile ? hardwareProfileLabel[hardwareAdvice.recommended_profile] : "не сформирована"}</strong> ({adviceBasisLabel[hardwareAdvice.basis]}).
                </p>
                <p className="muted">Физических GPU: {hardwareAdvice.physical_gpu_count} · программных адаптеров: {hardwareAdvice.software_adapter_count} · максимум dedicated VRAM: {gibibytes(hardwareAdvice.usable_gpu_memory_bytes)}.</p>
                {hardwareAdvice.reasons.map((reason) => <p className="muted" key={reason}>{reason}</p>)}
                <div className="settings-grid">
                  <label>Выбранный профиль
                    <select value={hardwareProfileChoice} onChange={(event) => setHardwareProfileChoice(event.target.value as HardwareProfile | "auto")}>
                      <option value="auto">Автоматически · {hardwareAdvice.recommended_profile ? hardwareProfileLabel[hardwareAdvice.recommended_profile] : "нет рекомендации"}</option>
                      <option value="lite">{hardwareProfileLabel.lite}</option>
                      <option value="balanced">{hardwareProfileLabel.balanced}</option>
                      <option value="performance">{hardwareProfileLabel.performance}</option>
                      <option value="advanced">{hardwareProfileLabel.advanced}</option>
                    </select>
                  </label>
                </div>
                <p className="muted">Сохранённый выбор: {selectedHardwareProfile ? hardwareProfileLabel[selectedHardwareProfile] : "автоматический"}. Профиль задаёт консервативную рекомендацию для следующих этапов и не устанавливает компоненты.</p>
                <button className="primary" onClick={() => void saveHardwareProfile()} disabled={busyAction === "hardware-profile"}>Сохранить профиль</button>
              </div>
            ) : null}
            <div className="provider-grid">{engines.map((engine) => <article className="card" key={engine.id}><div className="card-top"><strong>{engine.id}</strong><span className={`badge ${engine.available ? "local" : "cloud"}`}>{engine.available ? "доступен" : "не найден"}</span></div><p>{engine.capability}</p><p>{engine.detail}</p>{engine.executable ? <code>{engine.executable}</code> : null}</article>)}</div>
            <div className="panel"><h2>FFmpeg: аудио и видео</h2>{mediaCapability ? <p>{mediaCapability.available ? `Движок доступен: ${mediaCapability.version ?? mediaCapability.executable}` : "FFmpeg не найден в PATH. Установите его отдельно; UAW не загружает исполняемые файлы скрытно."}</p> : null}
              <div className="settings-grid"><label>Исходный файл в media/<input value={mediaSource} onChange={(event) => setMediaSource(event.target.value)} /></label><label>Результат в media/<input value={mediaDestination} onChange={(event) => setMediaDestination(event.target.value)} /></label></div><button className="primary" onClick={() => void convertMedia()} disabled={busyAction === "media-convert" || !mediaCapability?.available}>Конвертировать через FFmpeg</button>
              {mediaResult ? <pre className="result-view">{mediaResult}</pre> : null}
            </div>
            <div className="panel"><h2>ComfyUI: изображения</h2><p>{comfyCapability?.available ? `Loopback endpoint: ${comfyCapability.endpoint}` : "COMFYUI_URL не задан. Адаптер принимает только localhost/127.0.0.1 и не отправляет workflow во внешнюю сеть."}</p>
              <label className="full">Workflow JSON (ComfyUI prompt API)<textarea rows={8} value={comfyWorkflow} onChange={(event) => setComfyWorkflow(event.target.value)} /></label>
              <div className="form-actions"><button className="primary" onClick={() => void submitComfy()} disabled={busyAction === "comfy-submit" || !comfyCapability?.available}>Отправить workflow</button><button onClick={() => void comfyHistory()} disabled={!comfyPromptId || busyAction === "comfy-history"}>Проверить историю</button><button onClick={() => void collectComfyOutputs()} disabled={!comfyPromptId || busyAction === "comfy-collect"}>Сохранить изображения в UAW</button></div>
              {comfyResult ? <pre className="result-view">{comfyResult}</pre> : null}
            </div>
            <div className="panel"><h2>3D и CAD</h2><p>Преобразования выполняют установленные Blender или FreeCADCmd через фиксированные сценарии. Файлы ограничены каталогом artifacts пользовательского хранилища; отсутствие движка возвращает ошибку доступности.</p><div className="settings-grid"><label>Исходник в artifacts/<input value={modelSource} onChange={(event) => setModelSource(event.target.value)} /></label><label>Результат в artifacts/<input value={modelDestination} onChange={(event) => setModelDestination(event.target.value)} /></label></div><div className="form-actions"><button onClick={() => void convertModel("blender")} disabled={busyAction === "model-blender"}>Blender: STL/OBJ/GLTF/GLB</button><button onClick={() => void convertModel("freecad")} disabled={busyAction === "model-freecad"}>FreeCAD: FCStd → STEP</button></div>{modelResult ? <pre className="result-view">{modelResult}</pre> : null}</div>
          </div>
        ) : null}

        {view === "monitor" ? <SystemMonitor /> : null}
      </section>

      {overlay === "support" ? (
        <div className="modal-backdrop" role="dialog" aria-modal="true" onClick={() => setOverlay(null)}>
          <div className="modal" onClick={(event) => event.stopPropagation()}>
            <button className="icon-button modal-close" aria-label="Закрыть" onClick={() => setOverlay(null)}>×</button>
            <h2>{SUPPORT.title}</h2>
            <p>{SUPPORT.intro}</p>
            <div className="support-grid">
              {SUPPORT.methods.map((method) => (
                <article className="support-card" key={method.id}>
                  <strong>{method.title}</strong>
                  {method.details ? (
                    <>
                      <code>{method.details}</code>
                      <button className="secondary" onClick={() => void copyText(method.id, method.details)}>{copiedId === method.id ? "Скопировано" : "Скопировать"}</button>
                    </>
                  ) : <span className="muted">{method.hint ?? "Реквизиты пока не указаны"}</span>}
                  {method.details && method.hint ? <small>{method.hint}</small> : null}
                </article>
              ))}
            </div>
            <p className="muted">{APP_INFO.pricing}</p>
          </div>
        </div>
      ) : null}

      {overlay === "about" ? (
        <div className="modal-backdrop" role="dialog" aria-modal="true" onClick={() => setOverlay(null)}>
          <div className="modal" onClick={(event) => event.stopPropagation()}>
            <button className="icon-button modal-close" aria-label="Закрыть" onClick={() => setOverlay(null)}>×</button>
            <div className="about-head"><span className="brand-mark large">U</span><div><h2>{APP_INFO.name}</h2><p className="muted">{APP_INFO.fullName} · версия {APP_INFO.version}</p></div></div>
            <p>{APP_INFO.description}</p>
            <div className="about-box"><strong>Стоимость</strong><p>{APP_INFO.pricing}</p></div>
            <div className="about-box"><strong>Контакты</strong><div className="contact-list">{APP_INFO.contacts.map((contact) => <span key={contact.label}>{contact.label}: {contact.href ? <a href={contact.href}>{contact.value}</a> : contact.value}</span>)}</div></div>
            <p className="muted">Все диалоги и настройки хранятся локально. Сообщения уходят только выбранному вами провайдеру.</p>
          </div>
        </div>
      ) : null}
    </div>
  );
}

export default App;

