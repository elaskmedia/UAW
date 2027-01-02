import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Icon } from "./Icon";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";
import { LocalModelsPanel, useLocalModels, type LocalModel } from "./LocalModels";
import { DownloadRateLabel } from "./DownloadMetrics";
import { StorageSpaceSummary } from "./StorageSpace";
import { Select } from "./Select";

type ImageModelView = {
  id: string;
  name: string;
  description: string;
  file_name: string;
  homepage: string;
  license: string;
  sha256: string;
  size_bytes: number;
  min_ram_bytes: number;
  recommended_vram_bytes: number;
  recommended_width: number;
  recommended_height: number;
  installed: boolean;
  integrity: string;
  compatible: boolean;
  resource_state: string;
  resource_note: string;
  recommended: boolean;
  custom?: boolean;
  custom_status?: string;
  path?: string;
};

type ImageModelCatalogView = {
  schema_version: string;
  recommended_id: string;
  models: ImageModelView[];
};

type ImageModelDownloadProgress = {
  model_id: string;
  phase: string;
  downloaded_bytes: number;
  total_bytes: number;
  message: string;
};

type ComfyOutputFile = {
  relative_path: string;
  node_id: string;
  content_type: string;
  bytes: number;
};

type ComfyJob = {
  id: number;
  label: string;
  kind?: string;
  status: string;
  prompt_id: string | null;
  parameters?: Record<string, unknown> | null;
  provenance?: Record<string, unknown> | null;
  outputs?: { files?: ComfyOutputFile[]; warnings?: string[] } | null;
  error: string | null;
  attempts: number;
  created_at_unix_ms: number;
  started_at_unix_ms: number | null;
  finished_at_unix_ms: number | null;
  updated_at_unix_ms: number;
};

type EngineRuntimeStatus = {
  id: string;
  lifecycle: string;
  installed: boolean;
  executable: string | null;
  endpoint: string | null;
  pid: number | null;
  started_at_unix_ms: number | null;
  detail: string;
  log_tail: string[];
};

type RightTab = "result" | "history";

const TERMINAL = ["completed", "failed", "cancelled"];
const SIZES = ["512x512", "512x768", "768x512", "768x768"];

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 Б";
  if (bytes >= 1024 * 1024 * 1024) return (bytes / 1073741824).toFixed(2) + " ГБ";
  if (bytes >= 1024 * 1024) return (bytes / 1048576).toFixed(1) + " МБ";
  if (bytes >= 1024) return Math.round(bytes / 1024) + " КБ";
  return bytes + " Б";
}

function ensureArray<T>(value: unknown): T[] {
  return Array.isArray(value) ? (value as T[]) : [];
}

function imageFiles(job: ComfyJob | null | undefined): ComfyOutputFile[] {
  const files = Array.isArray(job?.outputs?.files) ? job.outputs?.files ?? [] : [];
  return files.filter((file) => typeof file.content_type === "string" && file.content_type.startsWith("image/"));
}

function numberValue(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

export function ImageTool({ onOpenSetup }: { onOpenSetup?: () => void }) {
  const { t, localeTag } = useI18n();
  const [catalog, setCatalog] = useState<ImageModelCatalogView | null>(null);
  const [engine, setEngine] = useState<EngineRuntimeStatus | null>(null);
  const [jobs, setJobs] = useState<ComfyJob[]>([]);
  const [selectedModelId, setSelectedModelId] = useState("");
  const [selectedJobId, setSelectedJobId] = useState<number | null>(null);
  const [rightTab, setRightTab] = useState<RightTab>("result");
  const [prompt, setPrompt] = useState("");
  const [negativePrompt, setNegativePrompt] = useState("");
  const [size, setSize] = useState("512x512");
  const [steps, setSteps] = useState("20");
  const [cfg, setCfg] = useState("7");
  const [seed, setSeed] = useState(() => String(Date.now() % 1_000_000_000));
  const [busy, setBusy] = useState<string | null>(null);
  const [downloadingModelId, setDownloadingModelId] = useState<string | null>(null);
  const [downloadOperation, setDownloadOperation] = useState<string | null>(null);
  const [cancelRequested, setCancelRequested] = useState(false);
  const [progressByModel, setProgressByModel] = useState<Record<string, ImageModelDownloadProgress>>({});
  const [previews, setPreviews] = useState<Record<string, string>>({});
  const [previewErrors, setPreviewErrors] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const localModels = useLocalModels("image");

  const refresh = useCallback(async () => {
    try {
      const [nextCatalog, nextJobs, nextEngine] = await Promise.all([
        invoke<ImageModelCatalogView>("p5_image_model_catalog"),
        invoke<ComfyJob[]>("p5_comfy_jobs", { limit: 40 }),
        invoke<EngineRuntimeStatus | null>("p4_comfy_engine_status"),
      ]);
      setCatalog(nextCatalog);
      setJobs(ensureArray<ComfyJob>(nextJobs).filter((job) => (job.kind ?? "image") === "image"));
      setEngine(nextEngine ?? null);
    } catch (reason) {
      setError(String(reason));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => { if (!document.hidden) void refresh(); }, 2000);
    const onVisible = () => { if (!document.hidden) void refresh(); };
    document.addEventListener("visibilitychange", onVisible);
    let unlisten: (() => void) | undefined;
    void listen<ImageModelDownloadProgress>("uaw://image-model-progress", (event) => {
      setProgressByModel((current) => ({ ...current, [event.payload.model_id]: event.payload }));
    }).then((dispose) => { unlisten = dispose; });
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
      unlisten?.();
    };
  }, [refresh]);

  const models = useMemo<ImageModelView[]>(() => {
    const catalogModels = ensureArray<ImageModelView>(catalog?.models);
    const customModels: ImageModelView[] = (localModels.view?.models ?? [])
      .filter((model: LocalModel) => !model.hidden)
      .map((model: LocalModel) => ({
        id: model.id,
        name: model.name,
        description: t("localModels.imageModelDescription"),
        file_name: model.file_name,
        homepage: "",
        license: t("localModels.ownLicense"),
        sha256: model.sha256,
        size_bytes: model.size_bytes,
        min_ram_bytes: 0,
        recommended_vram_bytes: 0,
        recommended_width: 512,
        recommended_height: 512,
        installed: model.status === "ready",
        integrity: model.status,
        compatible: model.status === "ready",
        resource_state: "custom",
        resource_note: model.reason ?? "",
        recommended: false,
        custom: true,
        custom_status: model.status,
        path: model.path,
      }));
    return [...catalogModels, ...customModels];
  }, [catalog, localModels.view, t]);
  useEffect(() => {
    if (!models.length) return;
    setSelectedModelId((current) => {
      if (current && models.some((model) => model.id === current)) return current;
      return models.find((model) => model.installed && model.compatible)?.id
        ?? models.find((model) => model.recommended)?.id
        ?? models[0].id;
    });
  }, [models]);

  const selectedModel = models.find((model) => model.id === selectedModelId) ?? models[0];
  const modelProgress = selectedModel ? progressByModel[selectedModel.id] : undefined;
  const displayJob = jobs.find((job) => job.id === selectedJobId) ?? jobs[0] ?? null;
  const displayFile = displayJob ? imageFiles(displayJob)[0] : undefined;
  const previewPath = displayFile?.relative_path;

  useEffect(() => {
    if (!previewPath || previews[previewPath]) return;
    let disposed = false;
    void invoke<string>("p5_comfy_preview", { relativePath: previewPath })
      .then((url) => {
        if (!disposed) setPreviews((current) => current[previewPath] ? current : { ...current, [previewPath]: url });
      })
      .catch((reason) => {
        if (!disposed) setPreviewErrors((current) => current[previewPath] ? current : { ...current, [previewPath]: String(reason) });
      });
    return () => { disposed = true; };
  }, [previewPath, previews]);

  const engineRunning = engine?.lifecycle === "running" || engine?.lifecycle === "starting";
  const percent = modelProgress && modelProgress.total_bytes > 0
    ? Math.min(100, Math.round(modelProgress.downloaded_bytes * 100 / modelProgress.total_bytes))
    : 0;

  async function run(label: string, operation: () => Promise<void>) {
    setBusy(label);
    setError(null);
    try { await operation(); } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function startEngine() {
    await run("engine-start", async () => { await invoke("p4_comfy_engine_start"); });
  }

  async function stopEngine() {
    await run("engine-stop", async () => { await invoke("p4_comfy_engine_stop"); });
  }

  async function downloadModel() {
    if (!selectedModel || selectedModel.custom) return;
    const operationId = "image-model-" + Date.now();
    setDownloadOperation(operationId);
    setDownloadingModelId(selectedModel.id);
    setCancelRequested(false);
    setError(null);
    setNotice(null);
    setProgressByModel((current) => ({
      ...current,
      [selectedModel.id]: {
        model_id: selectedModel.id,
        phase: "starting",
        downloaded_bytes: 0,
        total_bytes: selectedModel.size_bytes,
        message: "",
      },
    }));
    try {
      await invoke("p5_image_model_download", { modelId: selectedModel.id, operationId });
      setNotice(t("imageModels.downloadedTitle"));
      await refresh();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setDownloadingModelId(null);
      setDownloadOperation(null);
      setCancelRequested(false);
    }
  }

  async function cancelDownload() {
    if (!downloadOperation || cancelRequested) return;
    setCancelRequested(true);
    try {
      const accepted = await invoke<boolean>("p5_image_model_download_cancel", { operationId: downloadOperation });
      if (!accepted) setCancelRequested(false);
    } catch {
      setCancelRequested(false);
    }
  }

  async function removeModel() {
    if (!selectedModel || selectedModel.custom || !window.confirm(t("imageModels.confirmRemove", { name: selectedModel.name }))) return;
    await run("model-remove", async () => {
      await invoke("p5_image_model_remove", { modelId: selectedModel.id });
      setNotice(t("imageModels.removedNotice"));
    });
  }

  async function generateImage() {
    if (!selectedModel?.installed || !selectedModel.compatible) {
      setError(selectedModel?.custom
        ? (selectedModel.resource_note || t("localModels.statusIncompatible"))
        : t("imageModels.downloadFirst"));
      return;
    }
    const [width, height] = size.split("x").map(Number);
    const numericSteps = Number(steps);
    const numericCfg = Number(cfg.replace(",", "."));
    const numericSeed = Number(seed);
    setBusy("generate");
    setError(null);
    setNotice(null);
    try {
      const job = await invoke<ComfyJob>("p5_image_generate", {
        request: {
          model_id: selectedModel.id,
          prompt: prompt.trim(),
          negative_prompt: negativePrompt.trim(),
          width,
          height,
          steps: numericSteps,
          cfg_scale: numericCfg,
          seed: Number.isFinite(numericSeed) && seed.trim() !== "" ? Math.trunc(numericSeed) : Math.floor(Math.random() * 1_000_000_000),
        },
      });
      setSeed(String(Math.floor(Math.random() * 1_000_000_000)));
      setSelectedJobId(job.id);
      setRightTab("result");
      setNotice(t("imageModels.queuedText", { id: job.id }));
      await refresh();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(null);
    }
  }

  async function cancelJob(id: number) {
    await run("cancel-" + id, async () => {
      await invoke<ComfyJob>("p5_comfy_job_cancel", { id });
      setNotice(t("imageModels.cancelNotice", { id }));
    });
  }

  async function retryJob(id: number) {
    await run("retry-" + id, async () => {
      const job = await invoke<ComfyJob>("p5_comfy_job_retry", { id });
      setSelectedJobId(job.id);
      setNotice(t("imageModels.queuedText", { id: job.id }));
    });
  }

  async function collectJob(id: number) {
    await run("collect-" + id, async () => {
      await invoke<ComfyJob>("p5_comfy_job_collect", { id });
      setNotice(t("imageModels.collectedNotice", { id }));
    });
  }

  function openResult(id: number) {
    setSelectedJobId(id);
    setRightTab("result");
  }

  const fileCount = displayFile ? imageFiles(displayJob).length : 0;
  const previewUrl = previewPath ? previews[previewPath] : undefined;
  const previewError = previewPath ? previewErrors[previewPath] : undefined;
  const parameters = displayJob?.parameters ?? {};
  const jobActive = displayJob ? !TERMINAL.includes(displayJob.status) : false;
  const canGenerate = busy === null
    && downloadingModelId === null
    && !!selectedModel?.installed
    && selectedModel.compatible
    && !!engine?.installed
    && prompt.trim().length > 0;

  return (
    <div className="workshop-embed-grid image-workshop-tool">
      {error ? <div className="notice error workshop-wide-notice" role="alert">{error}<ErrorActions seed={{ code: "image.error", message: error, component: "comfyui", task_stage: "image", engine_name: "ComfyUI" }} /></div> : null}
      {notice ? <div className="notice workshop-wide-notice" role="status">{notice}</div> : null}
      <div className="workshop-embed-left image-workshop-controls">
        <div className="workshop-card image-model-section">
          <div className="workshop-card-heading">
            <div><span className="workshop-kicker">{t("imageModels.modelLabel")}</span><h3>{selectedModel?.name ?? t("imageModels.modelLoading")}</h3></div>
            {selectedModel ? <span className="image-model-badges">{selectedModel.custom ? <span className="badge local">{t("localModels.own")}</span> : null}<span className={"badge " + (selectedModel.installed ? "local" : selectedModel.compatible ? "" : "warning")}>{t(selectedModel.installed ? "common.installed" : selectedModel.custom ? (selectedModel.compatible ? "common.notInstalled" : "localModels.statusIncompatible") : selectedModel.compatible ? "common.notInstalled" : "imageModels.notCompatible")}</span></span> : null}
          </div>
          <Select
            value={selectedModelId}
            onChange={(value) => { setSelectedModelId(value); setNotice(null); }}
            options={models.map((model) => ({ value: model.id, label: model.name + (model.custom ? " · " + t("localModels.own") : "") + (model.installed ? " · ✓" : " · " + formatBytes(model.size_bytes)) }))}
            placeholder={t("imageModels.modelLoading")}
            disabled={models.length === 0 || downloadingModelId !== null}
          />
          {selectedModel ? (
            <>
              <p className="workshop-muted">{selectedModel.description}</p>
              {selectedModel.custom ? (
                <div className="image-model-meta">
                  <span>{formatBytes(selectedModel.size_bytes)}</span>
                  <span>{t("localModels.own")}</span>
                  <span>{t("localModels.ownLicense")}</span>
                </div>
              ) : (
                <div className="image-model-meta">
                  <span>{formatBytes(selectedModel.size_bytes)}</span>
                  <span>{t("imageModels.requirements", { ram: (selectedModel.min_ram_bytes / 1073741824).toFixed(1), vram: (selectedModel.recommended_vram_bytes / 1073741824).toFixed(1) })}</span>
                  <span>{t("imageModels.license", { license: selectedModel.license })}</span>
                </div>
              )}
              {selectedModel.custom ? <p className="local-model-path"><code title={selectedModel.path}>{selectedModel.path}</code></p> : null}
              {selectedModel.resource_note ? <p className="workshop-hint">{selectedModel.resource_note}</p> : null}
              <StorageSpaceSummary compact />
              {downloadingModelId === selectedModel.id ? (
                <div className="image-model-download" role="status">
                  <progress max={100} value={percent} aria-label={modelProgress?.message || t("imageModels.modelDownloading")} />
                  <span>{modelProgress?.message || t("imageModels.modelPreparing")} · {percent}% <DownloadRateLabel progress={{ downloaded: modelProgress?.downloaded_bytes, total: modelProgress?.total_bytes }} active={modelProgress?.phase === "download"} resetKey={selectedModel.id} /></span>
                  <button type="button" className="danger" onClick={() => void cancelDownload()} disabled={cancelRequested}>{cancelRequested ? t("imageModels.cancelling") : t("imageModels.cancel")}</button>
                </div>
              ) : null}
              <div className="form-actions">
                {!selectedModel.installed && !selectedModel.custom && downloadingModelId !== selectedModel.id ? <button type="button" className="primary" onClick={() => void downloadModel()} disabled={busy !== null || downloadingModelId !== null || !selectedModel.compatible}>{t("imageModels.download")}</button> : null}
                {selectedModel.installed && !selectedModel.custom && downloadingModelId !== selectedModel.id ? <button type="button" className="secondary" onClick={() => void removeModel()} disabled={busy !== null || downloadingModelId !== null}>{t("imageModels.remove")}</button> : null}
              </div>
            </>
          ) : <p className="workshop-muted">{t("imageModels.modelLoading")}</p>}
          <LocalModelsPanel kind="image" controller={localModels} compact />
        </div>

        <div className="image-engine-card">
          <div>
            <strong>{t("imageModels.engineTitle")}</strong>
            <span className={"badge " + (engine?.lifecycle === "running" ? "local" : engine?.lifecycle === "error" ? "cloud" : "")}>{t("music.engine." + (engine?.lifecycle ?? "not_installed"))}</span>
          </div>
          <p>{engine?.detail ?? t("imageModels.engineLoading")}</p>
          <div className="form-actions">
            {engine?.installed && !engineRunning ? <button type="button" className="secondary" onClick={() => void startEngine()} disabled={busy !== null}>{busy === "engine-start" ? t("music.engineStarting") : t("imageModels.engineStart")}</button> : null}
            {engineRunning ? <button type="button" className="secondary" onClick={() => void stopEngine()} disabled={busy !== null}>{busy === "engine-stop" ? t("music.engineStopping") : t("imageModels.engineStop")}</button> : null}
            {!engine?.installed && onOpenSetup ? <button type="button" className="secondary" onClick={onOpenSetup}>{t("imageModels.engineOpenSetup")}</button> : null}
          </div>
          {!engine?.installed ? <p className="workshop-hint">{t("imageModels.engineMissingHint")}</p> : null}
        </div>

        <div className="workshop-card image-prompt-card">
          <div className="workshop-field-head">
            <label htmlFor="image-workshop-prompt">{t("imageModels.prompt")}</label>
            <span>{prompt.length} / 4000</span>
          </div>
          <textarea id="image-workshop-prompt" rows={6} maxLength={4000} value={prompt} onChange={(event) => setPrompt(event.target.value)} placeholder={t("imageModels.promptPlaceholder")} />
          <div className="workshop-field-head">
            <label htmlFor="image-workshop-negative">{t("imageModels.negative")}</label>
            <span>{negativePrompt.length} / 2000</span>
          </div>
          <textarea id="image-workshop-negative" rows={2} maxLength={2000} value={negativePrompt} onChange={(event) => setNegativePrompt(event.target.value)} placeholder={t("imageModels.negativePlaceholder")} />
          <div className="workshop-settings-grid">
            <label>{t("imageModels.size")}<Select value={size} onChange={setSize} options={SIZES.map((value) => ({ value, label: value.replace("x", " × ") }))} /></label>
            <label>{t("imageModels.steps")}<input type="number" min={1} max={60} value={steps} onChange={(event) => setSteps(event.target.value)} /></label>
            <label>CFG<input type="number" min={0} max={20} step={0.5} value={cfg} onChange={(event) => setCfg(event.target.value)} /></label>
            <label>{t("imageModels.seed")}<input inputMode="numeric" value={seed} onChange={(event) => setSeed(event.target.value.replace(/\D/g, "").slice(0, 18))} /></label>
          </div>
          <div className="form-actions">
            <button type="button" className="primary workshop-generate-button" onClick={() => void generateImage()} disabled={!canGenerate}>
              <Icon name="image" size={17} />{busy === "generate" ? t("imageModels.generating") : t("imageModels.generate")}
            </button>
          </div>
          {!engine?.installed ? <p className="workshop-hint">{t("imageModels.engineMissingHint")}</p> : null}
        </div>
      </div>

      <div className="workshop-embed-right image-workshop-result">
        <div className="workshop-right-tabs" role="tablist" aria-label={t("workshop.right.label")}>
          <button type="button" role="tab" aria-selected={rightTab === "result"} className={rightTab === "result" ? "active" : ""} onClick={() => setRightTab("result")}><Icon name="image" size={16} />{t("workshop.right.result")}</button>
          <button type="button" role="tab" aria-selected={rightTab === "history"} className={rightTab === "history" ? "active" : ""} onClick={() => setRightTab("history")}><Icon name="history" size={16} />{t("workshop.right.history")}<span className="workshop-count">{jobs.length}</span></button>
        </div>

        {rightTab === "result" ? (
          !displayJob ? (
            <div className="workshop-empty-result">
              <div className="workshop-empty-icon"><Icon name="image" size={34} /></div>
              <h3>{t("imageModels.resultEmptyTitle")}</h3>
              <p>{t("imageModels.resultEmptyText")}</p>
            </div>
          ) : (
            <div className="workshop-result-card">
              <div className="workshop-result-head">
                <div>
                  <span className="workshop-kicker">#{displayJob.id} · {new Date(displayJob.created_at_unix_ms).toLocaleString(localeTag)}</span>
                  <h3>{displayJob.label}</h3>
                </div>
                <span className={"badge " + (displayJob.status === "completed" ? "local" : displayJob.status === "failed" ? "cloud" : "")}>{t("comfyQueue.status." + displayJob.status)}</span>
              </div>
              {displayJob.error ? <div className="notice error" role="alert">{displayJob.error}<ErrorActions seed={{ code: "image.job_failed", message: displayJob.error, component: "comfyui", task_stage: "image", engine_name: "ComfyUI", engine_status: displayJob.status }} /></div> : null}
              {displayJob.status === "completed" && previewUrl ? <img className="image-preview" src={previewUrl} alt={t("imageModels.previewAlt")} /> : null}
              {displayJob.status === "completed" && !previewUrl ? (
                <div className="image-preview-placeholder">
                  <Icon name="image" size={38} />
                  <span>{previewError ? t("imageModels.previewUnavailable") : displayFile ? t("imageModels.previewLoading") : t("imageModels.noFiles")}</span>
                </div>
              ) : null}
              {!["completed", "failed", "cancelled"].includes(displayJob.status) ? (
                <div className="image-preview-placeholder running">
                  <div className="workshop-spinner" aria-hidden="true" />
                  <span>{t("comfyQueue.status." + displayJob.status)}</span>
                </div>
              ) : null}
              <div className="workshop-result-meta">
                <span>{numberValue(parameters.width, 512)} × {numberValue(parameters.height, 512)}</span>
                <span>{t("imageModels.steps")} {numberValue(parameters.steps, Number(steps) || 20)}</span>
                <span>CFG {numberValue(parameters.cfg_scale, Number(cfg) || 7)}</span>
                <span>seed {numberValue(parameters.seed, Number(seed) || 0)}</span>
              </div>
              {displayJob.label ? <p className="workshop-prompt-preview">{String(parameters.prompt ?? displayJob.label)}</p> : null}
              {fileCount > 0 ? (
                <div className="workshop-files">
                  <span className="workshop-kicker">{t("imageModels.filesTitle")}</span>
                  {imageFiles(displayJob).map((file) => (
                    <div className="workshop-file-row" key={file.relative_path}>
                      <Icon name="file" size={15} />
                      <code title={file.relative_path}>{file.relative_path}</code>
                      <span>{formatBytes(file.bytes)}</span>
                    </div>
                  ))}
                </div>
              ) : null}
              <div className="form-actions">
                {jobActive ? <button type="button" className="danger" onClick={() => void cancelJob(displayJob.id)} disabled={busy !== null}>{t("imageModels.cancelJob")}</button> : null}
                {["failed", "cancelled"].includes(displayJob.status) ? <button type="button" className="secondary" onClick={() => void retryJob(displayJob.id)} disabled={busy !== null}>{t("imageModels.retryJob")}</button> : null}
                {displayJob.status === "completed" && fileCount === 0 ? <button type="button" className="secondary" onClick={() => void collectJob(displayJob.id)} disabled={busy !== null}>{busy === "collect-" + displayJob.id ? t("imageModels.collecting") : t("imageModels.collect")}</button> : null}
              </div>
            </div>
          )
        ) : (
          !jobs.length ? (
            <div className="workshop-empty-result compact"><div className="workshop-empty-icon"><Icon name="history" size={30} /></div><p>{t("imageModels.historyEmpty")}</p></div>
          ) : (
            <div className="workshop-history-list">
              {jobs.map((job) => {
                const terminal = TERMINAL.includes(job.status);
                return (
                  <article className={"workshop-history-item " + job.status} key={job.id}>
                    <div className="workshop-history-main">
                      <div className="workshop-history-title">
                        <strong>#{job.id} · {job.label}</strong>
                        <span className={"badge " + (job.status === "completed" ? "local" : job.status === "failed" ? "cloud" : "")}>{t("comfyQueue.status." + job.status)}</span>
                      </div>
                      <p>{String(job.parameters?.prompt ?? job.label)}</p>
                      <div className="workshop-result-meta"><span>{new Date(job.created_at_unix_ms).toLocaleString(localeTag)}</span>{imageFiles(job).length ? <span>{t("imageModels.savedFiles", { count: imageFiles(job).length })}</span> : null}</div>
                    </div>
                    <div className="workshop-history-actions">
                      <button type="button" className="secondary" onClick={() => openResult(job.id)}>{t("imageModels.openResult")}</button>
                      {!terminal ? <button type="button" className="danger" onClick={() => void cancelJob(job.id)} disabled={busy !== null}>{t("imageModels.cancelJob")}</button> : null}
                      {["failed", "cancelled"].includes(job.status) ? <button type="button" className="secondary" onClick={() => void retryJob(job.id)} disabled={busy !== null}>{t("imageModels.retryJob")}</button> : null}
                    </div>
                  </article>
                );
              })}
            </div>
          )
        )}
      </div>
    </div>
  );
}
