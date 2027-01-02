import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";
import { LocalModelsPanel, useLocalModels, type LocalModel } from "./LocalModels";
import { DownloadRateLabel } from "./DownloadMetrics";
import { StorageSpaceSummary } from "./StorageSpace";
import { Select } from "./Select";

type VideoParameters = {
  kind: string;
  prompt: string;
  negative_prompt: string;
  width: number;
  height: number;
  fps: number;
  frames: number;
  steps: number;
  cfg_scale: number;
  seed: number;
  source_image: string | null;
};

type VideoFile = {
  relative_path: string;
  node_id: string;
  content_type: string;
  bytes: number;
};

type VideoExport = {
  format: string;
  relative_path: string;
  bytes: number;
  decode_verified: boolean;
  probe?: VideoProbe;
};

type VideoProbe = {
  streams?: Array<{ codec_name?: string; width?: number; height?: number; r_frame_rate?: string; nb_frames?: string }>;
  format?: { duration?: string; format_name?: string };
};

type VideoOutputs = {
  prompt_id?: string;
  files?: VideoFile[];
  warnings?: string[];
  exports?: VideoExport[];
  probe?: VideoProbe;
};

type VideoJob = {
  id: number;
  label: string;
  kind: string;
  status: string;
  prompt_id: string | null;
  parameters: VideoParameters | null;
  provenance: Record<string, unknown> | null;
  outputs: VideoOutputs | null;
  error: string | null;
  attempts: number;
  created_at_unix_ms: number;
  started_at_unix_ms: number | null;
  finished_at_unix_ms: number | null;
  updated_at_unix_ms: number;
};

type VideoModel = {
  id: string;
  name: string;
  description: string;
  homepage: string;
  license: string;
  min_ram_bytes: number;
  min_vram_bytes: number;
  recommended_width: number;
  recommended_height: number;
  default_frames: number;
  default_fps: number;
  size_bytes: number;
  installed: boolean;
  integrity: string;
  compatible: boolean;
  resource_state: string;
  resource_note: string;
  files: Array<{ role: string; label: string; file_name: string; sha256: string; size_bytes: number; installed: boolean; integrity: string }>;
  custom?: boolean;
  custom_status?: string;
  path?: string;
};

type VideoOverview = {
  profile: string;
  workflow: string;
  license: string;
  supported_kinds: string[];
  unsupported_kinds: string[];
  model: { recommended_id: string; models: VideoModel[] };
  jobs: VideoJob[];
};

type EngineStatus = {
  lifecycle: string;
  installed: boolean;
  endpoint: string | null;
  pid: number | null;
  detail: string;
  log_tail: string[];
};

type OverviewResponse = {
  overview: VideoOverview;
  engine: EngineStatus;
  media: { available: boolean; version: string | null };
};

type VideoImageInput = { relative_path: string; name: string; bytes: number };
type DownloadProgress = { model_id: string; role: string; phase: string; downloaded_bytes: number; total_bytes: number; message: string };

const RESOLUTIONS = ["512x512", "512x384", "384x512", "640x384", "384x640"];
const TERMINAL = ["completed", "failed", "cancelled"];

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 Б";
  if (bytes >= 1024 * 1024 * 1024) return (bytes / 1073741824).toFixed(2) + " ГБ";
  if (bytes >= 1024 * 1024) return (bytes / 1048576).toFixed(1) + " МБ";
  if (bytes >= 1024) return Math.round(bytes / 1024) + " КБ";
  return bytes + " Б";
}

function stringValue(value: unknown): string {
  return typeof value === "string" ? value : "—";
}

function modelIntegrityKey(model: VideoModel): string {
  if (model.integrity === "ok") return "video.modelInstalled";
  if (model.integrity === "partial") return "video.modelPartial";
  if (model.integrity === "untracked") return "video.modelUntrusted";
  return "video.modelNotInstalled";
}

function probeDuration(probe: VideoProbe | undefined): string {
  const duration = Number(probe?.format?.duration);
  return Number.isFinite(duration) && duration > 0 ? duration.toFixed(2) + " с" : "—";
}

export function VideoStudio({ embedded = false }: { embedded?: boolean } = {}) {
  const { t } = useI18n();
  const [data, setData] = useState<OverviewResponse | null>(null);
  const [inputs, setInputs] = useState<VideoImageInput[]>([]);
  const [kind, setKind] = useState("text_to_video");
  const [prompt, setPrompt] = useState("");
  const [negativePrompt, setNegativePrompt] = useState("");
  const [resolution, setResolution] = useState("512x512");
  const [frames, setFrames] = useState("25");
  const [fps, setFps] = useState("24");
  const [steps, setSteps] = useState("20");
  const [cfgScale, setCfgScale] = useState("5");
  const [seed, setSeed] = useState("42");
  const [sourceImage, setSourceImage] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [downloadOperation, setDownloadOperation] = useState<string | null>(null);
  const [progress, setProgress] = useState<DownloadProgress | null>(null);
  const [selectedModelId, setSelectedModelId] = useState("wan22-ti2v-5b-fp16");
  const localModels = useLocalModels("video");

  const refresh = useCallback(async () => {
    try {
      const [next, available] = await Promise.all([
        invoke<OverviewResponse>("p8_video_overview", { limit: 40 }),
        invoke<VideoImageInput[]>("p8_video_inputs"),
      ]);
      setData(next);
      const list = Array.isArray(available) ? available : [];
      setInputs(list);
      setSourceImage((current) => (current && list.some((item) => item.relative_path === current) ? current : (list[0]?.relative_path ?? "")));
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
    void listen<DownloadProgress>("p8-video-model-progress", (event) => {
      if (event.payload.model_id === "wan22-ti2v-5b-fp16") setProgress(event.payload);
    }).then((dispose) => { unlisten = dispose; });
    return () => { window.clearInterval(timer); document.removeEventListener("visibilitychange", onVisible); unlisten?.(); };
  }, [refresh]);

  const catalogModel = data?.overview.model.models[0];
  const ownVideoModels: VideoModel[] = (localModels.view?.models ?? [])
    .filter((item: LocalModel) => !item.hidden && item.kind === "video")
    .map((item: LocalModel): VideoModel => ({
      id: item.id,
      name: item.name,
      description: t("localModels.videoModelDescription"),
      homepage: "",
      license: t("localModels.ownLicense"),
      min_ram_bytes: catalogModel?.min_ram_bytes ?? 0,
      min_vram_bytes: catalogModel?.min_vram_bytes ?? 0,
      recommended_width: catalogModel?.recommended_width ?? 512,
      recommended_height: catalogModel?.recommended_height ?? 512,
      default_frames: catalogModel?.default_frames ?? 25,
      default_fps: catalogModel?.default_fps ?? 24,
      size_bytes: item.size_bytes,
      installed: item.status === "ready",
      integrity: item.status,
      compatible: item.status === "ready",
      resource_state: "custom",
      resource_note: item.reason ?? "",
      files: item.files.map((file) => ({
        role: file.role ?? "file",
        label: file.label ?? file.file_name,
        file_name: file.file_name,
        sha256: file.sha256,
        size_bytes: file.size_bytes,
        installed: item.status === "ready",
        integrity: item.status,
      })),
      custom: true,
      custom_status: item.status,
      path: item.path,
    }));
  const models: VideoModel[] = catalogModel ? [catalogModel, ...ownVideoModels] : ownVideoModels;
  const model = models.find((item) => item.id === selectedModelId) ?? models.find((item) => item.installed) ?? models[0];
  useEffect(() => {
    if (models.length && !models.some((item) => item.id === selectedModelId)) {
      setSelectedModelId((models.find((item) => item.installed) ?? models[0]).id);
    }
  }, [models, selectedModelId]);
  const engine = data?.engine;
  const isRunning = engine?.lifecycle === "running" || engine?.lifecycle === "starting";
  const kindOptions = useMemo(() => (data?.overview.supported_kinds ?? ["text_to_video", "image_to_video"]).map((value) => ({ value, label: t("video.kind." + value) })), [data?.overview.supported_kinds, t]);
  const inputOptions = useMemo(() => inputs.map((item) => ({ value: item.relative_path, label: item.name + " · " + formatBytes(item.bytes) })), [inputs]);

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
    if (!model || model.custom) return;
    const operationId = "video-model-" + Date.now();
    setDownloadOperation(operationId);
    setProgress(null);
    await run("model-download", async () => {
      await invoke("p8_video_model_download", { modelId: model.id, operationId });
      setNotice(t("video.modelReady"));
    });
    setDownloadOperation(null);
  }

  async function cancelDownload() {
    if (!downloadOperation) return;
    await invoke<boolean>("p8_video_model_download_cancel", { operationId: downloadOperation });
  }

  async function removeModel() {
    if (!model || model.custom) return;
    await run("model-remove", async () => {
      await invoke("p8_video_model_remove", { modelId: model.id });
      setNotice(t("video.modelRemoved"));
    });
  }

  async function importImage() {
    setError(null);
    try {
      const selected = await open({
        title: t("video.chooseImageTitle"),
        multiple: false,
        directory: false,
        filters: [{ name: t("video.imageFilter"), extensions: ["png", "jpg", "jpeg", "webp"] }],
      });
      if (typeof selected !== "string") return;
      setBusy("import");
      const imported = await invoke<VideoImageInput>("p8_video_import_image", { sourcePath: selected });
      setSourceImage(imported.relative_path);
      setNotice(t("video.imported", { name: imported.name }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function submit() {
    const [width, height] = resolution.split("x").map(Number);
    const numericFrames = Number(frames);
    const numericFps = Number(fps);
    const numericSteps = Number(steps);
    const numericCfg = Number(cfgScale.replace(",", "."));
    const numericSeed = Number(seed);
    if (!prompt.trim() || !Number.isFinite(numericSeed)) return;
    if (kind === "image_to_video" && !sourceImage) return;
    await run("enqueue", async () => {
      const job = await invoke<VideoJob>("p8_video_enqueue", {
        input: {
          kind,
          prompt: prompt.trim(),
          negative_prompt: negativePrompt.trim(),
          width,
          height,
          fps: numericFps,
          frames: numericFrames,
          steps: numericSteps,
          cfg_scale: numericCfg,
          seed: numericSeed,
          source_image: kind === "image_to_video" ? sourceImage : null,
          model_id: model?.id ?? null,
        },
      });
      setNotice(t("video.queuedNotice", { id: job.id }));
    });
  }

  async function cancelJob(id: number) {
    await run("cancel-" + id, async () => { await invoke<VideoJob>("p8_video_cancel", { id }); setNotice(t("video.cancelNotice", { id })); });
  }

  async function retryJob(id: number) {
    await run("retry-" + id, async () => { const job = await invoke<VideoJob>("p8_video_retry", { id }); setNotice(t("video.queuedNotice", { id: job.id })); });
  }

  async function exportJob(id: number) {
    await run("export-" + id, async () => { await invoke<VideoJob>("p8_video_export", { id }); setNotice(t("video.exportedNotice", { id })); });
  }

  const downloading = busy === "model-download";
  const percent = progress && progress.total_bytes > 0 ? Math.min(100, Math.round(progress.downloaded_bytes * 100 / progress.total_bytes)) : 0;
  const submitDisabled = busy !== null
    || !prompt.trim()
    || !model?.installed
    || !model?.compatible
    || !Number.isFinite(Number(seed))
    || (kind === "image_to_video" && !sourceImage);

  return (
    <section className={"music-studio video-studio" + (embedded ? " workshop-embed" : "")}>
      <div className="section-heading">
        <div><h2>{t("video.title")}</h2><p>{t("video.subtitle")}</p></div>
        <span className="badge local">{t("video.localBadge")}</span>
      </div>
      {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "video.error", message: error, component: "comfyui", task_stage: "video", engine_name: "ComfyUI" }} /></div> : null}
      {notice ? <div className="notice" role="status">{notice}</div> : null}

      <div className="music-grid">
        <div className="panel">
          <div className="music-heading-row">
            <div><h2>{t("video.engineTitle")}</h2><p>{data?.overview.profile ?? "Wan2.2 TI2V-5B · ComfyUI"}</p></div>
            <span className={"badge " + (engine?.lifecycle === "running" ? "local" : engine?.lifecycle === "error" ? "cloud" : "")}>{t("music.engine." + (engine?.lifecycle ?? "not_installed"))}</span>
          </div>
          <p>{engine?.detail ?? t("video.engineLoading")}</p>
          <dl className="music-facts">
            <div><dt>{t("video.workflow")}</dt><dd>{data?.overview.workflow ?? "—"}</dd></div>
            <div><dt>{t("video.licenseLabel")}</dt><dd>{data?.overview.license ?? "Apache-2.0"}</dd></div>
            <div><dt>FFmpeg</dt><dd>{data?.media.available ? (data.media.version?.split(" ").slice(0, 3).join(" ") ?? "—") : t("video.ffmpegMissing")}</dd></div>
            {engine?.endpoint ? <div><dt>API</dt><dd><bdi>{engine.endpoint}</bdi></dd></div> : null}
          </dl>
          <div className="form-actions">
            {!isRunning ? <button type="button" className="primary" onClick={() => void startEngine()} disabled={busy !== null || !engine?.installed}>{busy === "engine-start" ? t("music.engineStarting") : t("video.engineStart")}</button> : null}
            {isRunning ? <button type="button" className="danger" onClick={() => void stopEngine()} disabled={busy !== null || downloading}>{busy === "engine-stop" ? t("music.engineStopping") : t("video.engineStop")}</button> : null}
          </div>
          <p className="music-hint">{t("video.engineHint")}</p>
          {engine?.log_tail?.length ? <details><summary>{t("music.engineLog")}</summary><pre>{engine.log_tail.join("\n")}</pre></details> : null}
        </div>

        <div className="panel">
          <div className="music-heading-row">
            <div><h2>{t("video.modelTitle")}</h2><p>{model?.name ?? "Wan2.2 TI2V-5B FP16"}</p></div>
            <span className={"badge " + (model?.installed ? "local" : model?.integrity === "untracked" ? "cloud" : "")}>{t(model?.custom ? (model.custom_status === "ready" ? "video.modelInstalled" : "video.modelNotInstalled") : model ? modelIntegrityKey(model) : "video.modelNotInstalled")}</span>
          </div>
          <div className="model-choice-head">
            <Select
              value={model?.id ?? ""}
              onChange={(value) => { setSelectedModelId(value); setNotice(null); }}
              options={models.map((item) => ({ value: item.id, label: item.name + (item.custom ? " · " + t("localModels.own") : "") + (item.installed ? " · ✓" : "") }))}
              placeholder={t("video.modelLoading")}
              disabled={models.length === 0 || downloading}
            />
            {model?.custom ? <span className="badge local">{t("localModels.own")} · {model.custom_status === "ready" ? t("localModels.statusReady") : t("localModels.statusIncompatible")}</span> : null}
          </div>
          <p>{model?.description ?? t("video.modelLoading")}</p>
          <dl className="music-facts">
            <div><dt>{t("video.modelSize")}</dt><dd>{formatBytes(model?.size_bytes ?? 0)}</dd></div>
            <div><dt>{t("video.minVram")}</dt><dd>{t("video.vramClass")}</dd></div>
            <div><dt>{t("video.minRam")}</dt><dd>{formatBytes(model?.min_ram_bytes ?? 0)}</dd></div>
            <div><dt>{t("video.licenseLabel")}</dt><dd>{model?.license ?? "Apache-2.0"}</dd></div>
          </dl>
          <StorageSpaceSummary compact />
          {model ? <p className="music-hint">{model.resource_note}</p> : null}
          {model?.files.length ? <ul className="music-exports">
            {model.files.map((file) => <li key={file.role}><span className={"badge " + (file.installed ? "local" : "")}>{t(file.installed ? "video.fileReady" : "video.fileMissing")}</span><span>{file.label} · {formatBytes(file.size_bytes)}</span><code title={file.sha256}>{file.sha256.slice(0, 16)}…</code></li>)}
          </ul> : null}
          {downloading ? <div className="video-download" role="status">
            <progress max={100} value={percent} aria-label={progress?.message ?? t("video.modelDownloading")} />
            <span>{progress?.message ?? t("video.modelDownloading")} · {percent}% <DownloadRateLabel progress={{ downloaded: progress?.downloaded_bytes, total: progress?.total_bytes }} active={progress?.phase === "download"} resetKey={model?.id} /></span>
            <button type="button" className="danger" onClick={() => void cancelDownload()}>{t("video.modelCancel")}</button>
          </div> : null}
          <div className="form-actions">
            {!model?.custom && !model?.installed && !downloading ? <button type="button" className="primary" onClick={() => void downloadModel()} disabled={busy !== null || model?.compatible === false}>{t(model?.integrity === "not_installed" ? "video.modelDownload" : "video.modelRepair")}</button> : null}
            {!model?.custom && model?.installed && !downloading ? <button type="button" className="secondary" onClick={() => void removeModel()} disabled={busy !== null}>{busy === "model-remove" ? t("video.modelRemoving") : t("video.modelRemove")}</button> : null}
          </div>
          <p className="music-hint">{t("video.modelHint")}</p>
          <LocalModelsPanel kind="video" controller={localModels} compact />
        </div>
      </div>

      <div className="panel video-compose-panel">
        <h2>{t("video.composeTitle")}</h2>
        <p>{t("video.composeHint")}</p>
        <div className="settings-grid">
          <label>{t("video.kindLabel")}<Select value={kind} onChange={(value) => { setKind(value); setNotice(null); }} options={kindOptions} /></label>
          <label>{t("video.resolutionLabel")}<Select value={resolution} onChange={setResolution} options={RESOLUTIONS.map((value) => ({ value, label: value.replace("x", "×") }))} /></label>
        </div>
        <label className="music-field">{t("video.promptLabel")}<textarea value={prompt} onChange={(event) => setPrompt(event.target.value)} placeholder={t("video.promptPlaceholder")} maxLength={4000} /></label>
        {kind === "image_to_video" ? <div className="music-source">
          <label>{t("video.sourceLabel")}<Select value={sourceImage} onChange={setSourceImage} options={inputOptions} placeholder={t("video.noInputs")} disabled={inputs.length === 0} /></label>
          <button type="button" className="secondary" onClick={() => void importImage()} disabled={busy !== null}>{busy === "import" ? t("video.importing") : t("video.chooseImage")}</button>
        </div> : null}
        <details className="music-advanced">
          <summary>{t("video.advancedLabel")}</summary>
          <div className="settings-grid">
            <label>{t("video.framesLabel")}<Select value={frames} onChange={setFrames} options={["9", "17", "25", "33", "41"].map((value) => ({ value, label: value + " · " + (Number(value) / Number(fps)).toFixed(2) + " с" }))} /></label>
            <label>{t("video.fpsLabel")}<Select value={fps} onChange={setFps} options={["8", "12", "16", "24"].map((value) => ({ value, label: value }))} /></label>
            <label>{t("video.stepsLabel")}<input type="number" min={1} max={30} step={1} value={steps} onChange={(event) => setSteps(event.target.value)} /></label>
            <label>{t("video.cfgLabel")}<input type="number" min={0} max={10} step={0.5} value={cfgScale} onChange={(event) => setCfgScale(event.target.value)} /></label>
            <label>{t("video.seedLabel")}<input type="number" min={0} max={9007199254740991} step={1} value={seed} onChange={(event) => setSeed(event.target.value)} /></label>
          </div>
          <label className="music-field">{t("video.negativeLabel")}<textarea value={negativePrompt} onChange={(event) => setNegativePrompt(event.target.value)} placeholder={t("video.negativePlaceholder")} maxLength={2000} /></label>
        </details>
        <p className="music-note">{t("video.silentHint")}</p>
        <div className="form-actions">
          <button type="button" className="primary" onClick={() => void submit()} disabled={submitDisabled}>{busy === "enqueue" ? t("video.enqueuing") : t("video.enqueue")}</button>
        </div>
      </div>

      <div className="panel video-history-panel">
        <div className="music-heading-row">
          <div><h2>{t("video.historyTitle")}</h2><p>{t("video.historyHint")}</p></div>
          <span className="music-job-id">{data?.overview.jobs.length ?? 0}</span>
        </div>
        {!data?.overview.jobs.length ? <p className="music-empty">{t("video.empty")}</p> : <div className="music-jobs">
          {data.overview.jobs.map((job) => {
            const parameters = job.parameters;
            const terminal = TERMINAL.includes(job.status);
            const files = job.outputs?.files?.filter((file) => file.content_type.startsWith("video/")) ?? [];
            const exported = job.outputs?.exports?.[0];
            const provenanceModels = Array.isArray(job.provenance?.models) ? job.provenance.models as Array<Record<string, unknown>> : [];
            return <article className={"music-job " + job.status} key={job.id}>
              <div className="music-job-head">
                <div><strong>{job.label}</strong><span className="music-job-id">#{job.id} · {t("video.kind." + (parameters?.kind ?? "text_to_video"))}</span></div>
                <span className={"badge " + (job.status === "completed" ? "local" : job.status === "failed" ? "cloud" : "")}>{t("video.status." + job.status)}</span>
              </div>
              {parameters ? <>
                <p className="music-path">{parameters.prompt}</p>
                <div className="music-job-meta">
                  <span>{parameters.width}×{parameters.height}</span>
                  <span>{parameters.frames} {t("video.framesUnit")} · {parameters.fps} FPS · {(parameters.frames / parameters.fps).toFixed(2)} с</span>
                  <span>{parameters.steps} {t("video.stepsUnit")} · CFG {parameters.cfg_scale}</span>
                  <span>seed {parameters.seed}</span>
                </div>
              </> : null}
              {job.error ? <div className="music-job-error">{job.error}<ErrorActions seed={{ code: "video.job_failed", message: job.error, component: "comfyui", task_stage: "video", engine_name: "ComfyUI", engine_status: job.status }} /></div> : null}
              {terminal || job.status === "queued" || job.status === "submitted" || job.status === "running" ? <div className="form-actions">
                {!terminal ? <button type="button" className="danger" onClick={() => void cancelJob(job.id)} disabled={busy !== null}>{t("video.cancel")}</button> : null}
                {terminal ? <button type="button" className="secondary" onClick={() => void retryJob(job.id)} disabled={busy !== null || !model?.installed}>{t("video.retry")}</button> : null}
                {job.status === "completed" && files.length ? <button type="button" className="primary" onClick={() => void exportJob(job.id)} disabled={busy !== null || !data?.media.available}>{busy === "export-" + job.id ? t("video.exporting") : t("video.export")}</button> : null}
              </div> : null}
              {job.provenance || files.length || exported ? <details className="music-advanced">
                <summary>{t("video.detailsTitle")}</summary>
                <div className="music-provenance">
                  <div><dt>{t("video.modelLabel")}</dt><dd>{stringValue(job.provenance?.model_name)}</dd></div>
                  <div><dt>{t("video.engineVersion")}</dt><dd>{stringValue((job.provenance?.engine as Record<string, unknown> | undefined)?.version)}</dd></div>
                  <div><dt>{t("video.workflowHash")}</dt><dd><code title={stringValue(job.provenance?.workflow_sha256)}>{stringValue(job.provenance?.workflow_sha256).slice(0, 16)}…</code></dd></div>
                  <div><dt>{t("video.licenseLabel")}</dt><dd>{stringValue(job.provenance?.license)}</dd></div>
                </div>
                {provenanceModels.length ? <ul className="music-exports">{provenanceModels.map((file, index) => <li key={index}><span>{stringValue(file.role)} · {stringValue(file.file_name)}</span><code title={stringValue(file.sha256)}>{stringValue(file.sha256).slice(0, 16)}…</code></li>)}</ul> : null}
                {files.map((file) => <p className="music-path" key={file.relative_path}>{t("video.sourceVideo")}: <code>{file.relative_path}</code> · {formatBytes(file.bytes)}</p>)}
                {exported ? <>
                  <p className="music-path">{t("video.exportReady")}: <code>{exported.relative_path}</code> · {formatBytes(exported.bytes)}</p>
                  <p className="music-job-meta"><span>{probeDuration(exported.probe)}</span><span>{stringValue(exported.probe?.streams?.[0]?.codec_name)}</span><span>{stringValue(exported.probe?.streams?.[0]?.width)}×{stringValue(exported.probe?.streams?.[0]?.height)}</span><span>{stringValue(exported.probe?.streams?.[0]?.nb_frames)} {t("video.framesUnit")}</span><span>{exported.decode_verified ? t("video.decodeVerified") : ""}</span></p>
                </> : null}
                {job.provenance?.source_image ? <p className="music-path">{t("video.sourceImage")}: <code>{stringValue((job.provenance.source_image as Record<string, unknown>).relative_path)}</code></p> : null}
              </details> : null}
            </article>;
          })}
        </div>}
      </div>
    </section>
  );
}
