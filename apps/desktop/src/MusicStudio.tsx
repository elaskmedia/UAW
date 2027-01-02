import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";
import { LocalModelsPanel, useLocalModels } from "./LocalModels";
import { RuntimeSetupControls, useRuntimeSetup } from "./RuntimeSetup";
import { Select } from "./Select";

type MusicParameters = {
  kind: string;
  prompt: string;
  lyrics: string;
  duration_seconds: number;
  language: string;
  seed: number;
  steps: number;
  cover_strength: number | null;
  repaint_start_seconds: number | null;
  repaint_end_seconds: number | null;
  source_audio: string | null;
  rights_confirmed: boolean;
  timeout_seconds: number;
};

type MusicJob = {
  id: number;
  label: string;
  kind: string;
  status: string;
  error: string | null;
  error_code: string | null;
  parameters: MusicParameters;
  provenance: Record<string, unknown> | null;
  outputs: { wav?: { relative_path: string; bytes: number; sha256: string }; exports?: Array<{ format: string; relative_path: string; bytes: number; sha256: string; decode_verified: boolean }> } | null;
  created_at_unix_ms: number;
  started_at_unix_ms: number | null;
  finished_at_unix_ms: number | null;
  updated_at_unix_ms: number;
};

type MusicEngine = {
  id: string;
  lifecycle: string;
  installed: boolean;
  endpoint: string | null;
  pid: number | null;
  detail: string;
  log_tail: string[];
  home: string | null;
  model_profile: string;
  model_license: string;
};

type MusicOverview = {
  engine: MusicEngine;
  jobs: MusicJob[];
  profile: string;
  license: string;
  supported_kinds: string[];
  unsupported_kinds: string[];
  max_duration_seconds: number;
  min_vram_gib: number;
};

type MusicAudioInput = { relative_path: string; name: string; bytes: number };

type GeneratedText = {
  text: string;
  provider_id: number;
  provider_name: string;
  model: string;
};

const SOURCE_KINDS = ["cover", "repaint", "continue"];
const TERMINAL = ["completed", "failed", "cancelled"];
const statusKey = (status: string) => "music.status." + status;
const kindKey = (kind: string) => "music.kind." + kind;
const lifecycleKey = (status: string) => "music.engine." + status;

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 Б";
  if (bytes >= 1024 * 1024 * 1024) return (bytes / 1073741824).toFixed(2) + " ГБ";
  if (bytes >= 1024 * 1024) return (bytes / 1048576).toFixed(1) + " МБ";
  if (bytes >= 1024) return Math.round(bytes / 1024) + " КБ";
  return bytes + " Б";
}

function shortHash(value: unknown): string {
  return typeof value === "string" && value.length > 16 ? value.slice(0, 16) + "…" : "—";
}

function finiteOrNull(value: string): number | null {
  const parsed = Number(value.replace(",", "."));
  return Number.isFinite(parsed) ? parsed : null;
}

export function MusicStudio({ embedded = false, instrumentalOnly = false }: { embedded?: boolean; instrumentalOnly?: boolean } = {}) {
  const { t, localeTag } = useI18n();
  const [overview, setOverview] = useState<MusicOverview | null>(null);
  const [inputs, setInputs] = useState<MusicAudioInput[]>([]);
  const [kind, setKind] = useState("song");
  const [description, setDescription] = useState("");
  const [lyrics, setLyrics] = useState("");
  const [duration, setDuration] = useState("30");
  const [language, setLanguage] = useState("en");
  const [seed, setSeed] = useState("");
  const [steps, setSteps] = useState("8");
  const [coverStrength, setCoverStrength] = useState("0.7");
  const [repaintStart, setRepaintStart] = useState("0");
  const [repaintEnd, setRepaintEnd] = useState("-1");
  const [sourceAudio, setSourceAudio] = useState("");
  const [rights, setRights] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const localModels = useLocalModels("music");

  const refresh = useCallback(async () => {
    try {
      const [next, available] = await Promise.all([
        invoke<MusicOverview>("p7_music_overview", { limit: 40 }),
        invoke<MusicAudioInput[]>("p7_music_inputs"),
      ]);
      setOverview(next);
      const list = Array.isArray(available) ? available : [];
      setInputs(list);
      setSourceAudio((current) => (current && list.some((item) => item.relative_path === current) ? current : (list[0]?.relative_path ?? "")));
    } catch (reason) {
      setError(String(reason));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => { if (!document.hidden) void refresh(); }, 2000);
    const onVisible = () => { if (!document.hidden) void refresh(); };
    document.addEventListener("visibilitychange", onVisible);
    return () => { window.clearInterval(timer); document.removeEventListener("visibilitychange", onVisible); };
  }, [refresh]);

  const acestepSetup = useRuntimeSetup("acestep", refresh);

  const effectiveKind = instrumentalOnly ? "instrumental" : kind;
  const needsSource = SOURCE_KINDS.includes(effectiveKind);
  const showsLyrics = effectiveKind !== "instrumental";
  const engine = overview?.engine;
  const isRunning = engine?.lifecycle === "running" || engine?.lifecycle === "starting";

  const kindOptions = useMemo(() => (overview?.supported_kinds ?? ["song", "instrumental", "cover", "repaint", "continue"]).map((value) => ({ value, label: t(kindKey(value)) })), [overview?.supported_kinds, t]);
  const inputOptions = useMemo(() => inputs.map((item) => ({ value: item.relative_path, label: item.name + " · " + formatBytes(item.bytes) })), [inputs]);

  async function run(label: string, operation: () => Promise<void>) {
    setBusy(label);
    setError(null);
    try { await operation(); } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function startEngine() {
    await run("engine-start", async () => { await invoke("p7_music_engine_start"); });
  }

  async function stopEngine() {
    await run("engine-stop", async () => { await invoke("p7_music_engine_stop"); });
  }

  async function importAudio() {
    setError(null);
    try {
      const selected = await open({
        title: t("music.chooseAudioTitle"),
        multiple: false,
        directory: false,
        filters: [{ name: t("music.audioFilter"), extensions: ["wav", "flac", "mp3", "ogg"] }],
      });
      if (typeof selected !== "string") return;
      setBusy("import");
      const imported = await invoke<MusicAudioInput>("p7_music_import_audio", { sourcePath: selected });
      setSourceAudio(imported.relative_path);
      setRights(false);
      setNotice(t("music.imported", { name: imported.name }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function submit() {
    const numericDuration = finiteOrNull(duration);
    const numericSteps = finiteOrNull(steps);
    const parsedSource = needsSource ? sourceAudio : null;
    if (!description.trim() || numericDuration === null || numericSteps === null) return;
    if (needsSource && (!parsedSource || !rights)) return;
    const parameters = {
      kind: effectiveKind,
      description: description.trim(),
      lyrics: showsLyrics ? lyrics : null,
      duration_seconds: numericDuration,
      language,
      seed: seed.trim() ? finiteOrNull(seed) : null,
      steps: numericSteps,
      cover_strength: effectiveKind === "cover" ? finiteOrNull(coverStrength) : null,
      repaint_start_seconds: effectiveKind === "repaint" || effectiveKind === "continue" ? finiteOrNull(repaintStart) : null,
      repaint_end_seconds: effectiveKind === "repaint" ? finiteOrNull(repaintEnd) : null,
      source_audio: parsedSource,
      rights_confirmed: needsSource ? rights : false,
    };
    await run("enqueue", async () => {
      const job = await invoke<MusicJob>("p7_music_enqueue", { input: parameters });
      setNotice(t("music.queuedNotice", { id: job.id }));
    });
  }

  async function cancelJob(id: number) {
    await run("cancel-" + id, async () => { await invoke("p7_music_cancel", { id }); setNotice(t("music.cancelledNotice", { id })); });
  }

  async function retryJob(id: number) {
    await run("retry-" + id, async () => { const job = await invoke<MusicJob>("p7_music_retry", { id }); setNotice(t("music.queuedNotice", { id: job.id })); });
  }

  async function exportJob(id: number, format: string) {
    await run("export-" + id + "-" + format, async () => {
      await invoke<MusicJob>("p7_music_export", { id, format });
      setNotice(t("music.exportedNotice", { format: format.toUpperCase(), id }));
    });
  }

  async function generateLyrics(improve: boolean) {
    const idea = description.trim();
    const draft = lyrics.trim();
    if (!idea && !(improve && draft)) {
      setError(t("music.lyricsNeedIdea"));
      return;
    }
    const systemPrompt = [
      "Ты — автор текстов песен.",
      "Верни только готовый текст песни с понятной структурой [Verse], [Chorus], [Bridge].",
      "Не добавляй пояснений, заголовков, кавычек и списка изменений.",
    ].join(" ");
    const promptParts = [
      improve
        ? "Улучши черновик текста песни: сохрани основную историю и идею, сделай рифмы и ритм естественнее, усиль припев."
        : "Сочини новый текст песни по описанию.",
      "Язык текста: " + (language.trim() || "en") + ".",
      "Длительность песни: " + (duration.trim() || "30") + " секунд.",
      idea ? "Идея и описание: " + idea : "Описание не указано, опирайся на черновик ниже.",
      draft ? "Черновик:\n" + draft : "",
    ].filter(Boolean);
    setBusy("lyrics");
    setError(null);
    setNotice(null);
    try {
      const result = await invoke<GeneratedText>("p1_generate_text", {
        input: {
          prompt: promptParts.join("\n\n"),
          system_prompt: systemPrompt,
          temperature: 0.85,
          max_tokens: 1200,
        },
      });
      setLyrics(result.text);
      setNotice(t("music.lyricsReady", { provider: result.provider_name, model: result.model }));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(null);
    }
  }

  const submitDisabled = busy !== null
    || !description.trim()
    || finiteOrNull(duration) === null
    || finiteOrNull(steps) === null
    || (needsSource && (!sourceAudio || !rights));

  return (
    <section className={"music-studio" + (embedded ? " workshop-embed" : "") + (instrumentalOnly ? " instrumental-only" : "")}>
      <div className="section-heading">
        <div><h2>{t("music.title")}</h2><p>{t("music.subtitle")}</p></div>
        <span className="badge local">{t("music.localBadge")}</span>
      </div>
      {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "music.error", message: error, component: "acestep", task_stage: "music", engine_name: "ACE-Step" }} /></div> : null}
      {notice ? <div className="notice" role="status">{notice}</div> : null}

      <div className="music-grid">
        <div className="panel">
          <div className="music-heading-row">
            <div><h2>{t("music.engineTitle")}</h2><p>{overview?.profile ?? "ACE-Step 1.5"}</p></div>
            <span className={"badge " + (engine?.lifecycle === "running" ? "local" : engine?.lifecycle === "error" ? "cloud" : "")}>{t(lifecycleKey(engine?.lifecycle ?? "not_installed"))}</span>
          </div>
          <p>{engine?.detail ?? t("music.engineLoading")}</p>
          <dl className="music-facts">
            <div><dt>{t("music.licenseLabel")}</dt><dd>{overview?.license ?? "MIT"}</dd></div>
            <div><dt>{t("music.minVram")}</dt><dd>{overview ? overview.min_vram_gib + " ГБ" : "—"}</dd></div>
            <div><dt>{t("music.maxDuration")}</dt><dd>{overview ? overview.max_duration_seconds + " с" : "—"}</dd></div>
            {engine?.endpoint ? <div><dt>API</dt><dd><bdi>{engine.endpoint}</bdi></dd></div> : null}
          </dl>
          <div className="form-actions">
            {!isRunning ? <button type="button" className="primary" onClick={() => void startEngine()} disabled={busy !== null || acestepSetup.busy || !engine?.installed || (acestepSetup.status !== null && !acestepSetup.status.installed)}>{busy === "engine-start" ? t("music.engineStarting") : t("music.engineStart")}</button> : null}
            {isRunning ? <button type="button" className="danger" onClick={() => void stopEngine()} disabled={busy !== null}>{busy === "engine-stop" ? t("music.engineStopping") : t("music.engineStop")}</button> : null}
          </div>
          <p className="music-hint">{t("music.engineHint")}</p>
          <RuntimeSetupControls kind="acestep" controller={acestepSetup} />
          {engine?.log_tail?.length ? <details><summary>{t("music.engineLog")}</summary><pre>{engine.log_tail.join("\n")}</pre></details> : null}
          <LocalModelsPanel kind="music" controller={localModels} compact />
        </div>

        <div className="panel music-compose-panel">
          <h2>{t("music.composeTitle")}</h2>
          <p>{t("music.composeHint")}</p>
          <div className="settings-grid">
            {instrumentalOnly
              ? <div className="workshop-kind-summary"><span className="badge local">{t("music.instrumentalOnlyBadge")}</span><strong>{t("music.instrumentalOnlyTitle")}</strong></div>
              : <label>{t("music.kindLabel")}<Select value={kind} onChange={(value) => { setKind(value); setNotice(null); }} options={kindOptions} /></label>}
            <label>{t("music.durationLabel")}<input type="number" min={10} max={300} step={1} value={duration} onChange={(event) => setDuration(event.target.value)} /></label>
          </div>
          {needsSource ? (
            <div className="music-source">
              <label>{t("music.sourceLabel")}<Select value={sourceAudio} onChange={setSourceAudio} options={inputOptions} placeholder={t("music.noInputs")} disabled={inputs.length === 0} /></label>
              <button type="button" className="secondary" onClick={() => void importAudio()} disabled={busy !== null}>{busy === "import" ? t("music.importing") : t("music.chooseAudio")}</button>
              <label className="music-check"><input type="checkbox" checked={rights} onChange={(event) => setRights(event.target.checked)} /><span>{t("music.rights")}</span></label>
            </div>
          ) : null}
          <label className="music-field">{t(instrumentalOnly ? "music.instrumentalOnlyDescriptionLabel" : "music.descriptionLabel")}<textarea rows={3} value={description} onChange={(event) => setDescription(event.target.value)} placeholder={t(instrumentalOnly ? "music.instrumentalOnlyPlaceholder" : "music.descriptionPlaceholder")} /></label>
          {showsLyrics ? (
            <div className="music-field">
              <div className="music-field-head">
                <label htmlFor="music-lyrics">{t("music.lyricsLabel")}</label>
                <div className="lyrics-actions">
                  <button type="button" className="secondary" onClick={() => void generateLyrics(false)} disabled={busy !== null || (!description.trim() && !lyrics.trim())}>{busy === "lyrics" ? t("music.lyricsGenerating") : t("music.lyricsGenerate")}</button>
                  <button type="button" className="secondary" onClick={() => void generateLyrics(true)} disabled={busy !== null || !lyrics.trim()}>{t("music.lyricsImprove")}</button>
                </div>
              </div>
              <textarea id="music-lyrics" rows={4} value={lyrics} onChange={(event) => setLyrics(event.target.value)} placeholder={t("music.lyricsPlaceholder")} />
            </div>
          ) : null}
          <details className="music-advanced">
            <summary>{t("music.advanced")}</summary>
            <div className="settings-grid">
              <label>{t("music.languageLabel")}<input value={language} onChange={(event) => setLanguage(event.target.value)} placeholder="en" /></label>
              <label>{t("music.seedLabel")}<input type="number" min={0} max={4294967295} value={seed} onChange={(event) => setSeed(event.target.value)} placeholder={t("music.seedPlaceholder")} /></label>
              <label>{t("music.stepsLabel")}<input type="number" min={1} max={20} value={steps} onChange={(event) => setSteps(event.target.value)} /></label>
              {effectiveKind === "cover" ? <label>{t("music.coverStrengthLabel")}<input type="number" min={0} max={1} step={0.05} value={coverStrength} onChange={(event) => setCoverStrength(event.target.value)} /></label> : null}
              {effectiveKind === "repaint" || effectiveKind === "continue" ? <label>{t("music.repaintStartLabel")}<input type="number" min={0} step={0.5} value={repaintStart} onChange={(event) => setRepaintStart(event.target.value)} /></label> : null}
              {effectiveKind === "repaint" ? <label>{t("music.repaintEndLabel")}<input type="number" min={-1} step={0.5} value={repaintEnd} onChange={(event) => setRepaintEnd(event.target.value)} /></label> : null}
            </div>
            <p className="music-hint">{t(needsSource ? "music.rightsHint" : "music.simpleHint")}</p>
          </details>
          <div className="form-actions">
            <button type="button" className="primary" onClick={() => void submit()} disabled={submitDisabled}>{busy === "enqueue" ? t("music.submitting") : t(instrumentalOnly ? "music.instrumentalOnlySubmit" : "music.submit")}</button>
          </div>
          <p className="music-note">{t(instrumentalOnly ? "music.instrumentalOnlyHint" : "music.vocalUnsupported")}</p>
        </div>
      </div>

      <div className="panel music-history-panel">
        <div className="section-heading">
          <div><h2>{t("music.historyTitle")}</h2><p>{t("music.historyHint")}</p></div>
          <span className="badge">{t("music.jobCount", { count: overview?.jobs.length ?? 0 })}</span>
        </div>
        {overview?.jobs.length ? <div className="music-jobs">
          {overview.jobs.map((job) => {
            const provenance = job.provenance ?? {};
            const exportsList = Array.isArray(job.outputs?.exports) ? job.outputs?.exports ?? [] : [];
            const isTerminal = TERMINAL.includes(job.status);
            return <article className={"music-job " + job.status} key={job.id}>
              <div className="music-job-head">
                <div>
                  <span className="music-job-id">#{job.id} · {t(kindKey(job.kind))}</span>
                  <strong>{job.label}</strong>
                </div>
                <span className={"badge " + (job.status === "completed" ? "local" : job.status === "failed" ? "cloud" : "")}>{t(statusKey(job.status))}</span>
              </div>
              <div className="music-job-meta">
                <span>{new Date(job.created_at_unix_ms).toLocaleString(localeTag)}</span>
                <span>{job.parameters.duration_seconds} с</span>
                <span>{t("music.seedValue", { seed: job.parameters.seed })}</span>
                <span>{t("music.stepsValue", { steps: job.parameters.steps })}</span>
              </div>
              {job.error ? <div className="music-job-error" role="status">{job.error}<ErrorActions seed={{ code: "music.job_failed", message: job.error, component: "acestep", task_stage: "music", engine_name: "ACE-Step", engine_status: job.status }} /></div> : null}
              {job.status === "completed" && job.outputs?.wav ? <div className="music-job-result">
                <dl className="music-provenance">
                  <div><dt>{t("music.modelLabel")}</dt><dd>{String(provenance.dit_model ?? "acestep-v15-turbo")}</dd></div>
                  <div><dt>{t("music.engineVersionLabel")}</dt><dd>{String(provenance.engine_version ?? "1.5.0")} · {String(provenance.engine_commit ?? "").slice(0, 8)}</dd></div>
                  <div><dt>{t("music.licenseLabel")}</dt><dd>{String(provenance.license ?? "MIT")}</dd></div>
                  <div><dt>{t("music.wavLabel")}</dt><dd>{formatBytes(job.outputs.wav.bytes)} · <code>{shortHash(job.outputs.wav.sha256)}</code></dd></div>
                </dl>
                <p className="music-path" title={job.outputs.wav.relative_path}>{t("music.savedAs")}: <code>{job.outputs.wav.relative_path}</code></p>
                {exportsList.length ? <ul className="music-exports">{exportsList.map((item, index) => <li key={item.relative_path + "-" + index}><span className="badge local">{item.format.toUpperCase()}</span><code>{item.relative_path}</code><span>{formatBytes(item.bytes)} · {item.decode_verified ? t("music.verified") : t("music.unverified")}</span></li>)}</ul> : null}
                <div className="music-export-row">
                  {["mp3", "ogg", "flac"].map((format) => <button type="button" key={format} className="secondary" disabled={busy !== null} onClick={() => void exportJob(job.id, format)}>{busy === "export-" + job.id + "-" + format ? t("music.exporting", { format: format.toUpperCase() }) : t("music.export", { format: format.toUpperCase() })}</button>)}
                </div>
              </div> : null}
              <div className="form-actions">
                {!isTerminal ? <button type="button" className="danger" onClick={() => void cancelJob(job.id)} disabled={busy !== null}>{t("music.cancel")}</button> : null}
                {job.status === "failed" || job.status === "cancelled" ? <button type="button" className="secondary" onClick={() => void retryJob(job.id)} disabled={busy !== null}>{t("music.retry")}</button> : null}
              </div>
            </article>;
          })}
        </div> : <p className="music-empty">{t("music.empty")}</p>}
      </div>
    </section>
  );
}
