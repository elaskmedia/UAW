import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";
import { LocalModelsPanel, useLocalModels } from "./LocalModels";
import { RuntimeSetupControls, useRuntimeSetup } from "./RuntimeSetup";
import { Select } from "./Select";

type CadParameters = Record<string, string | number> & { template: string };

type CadTemplate = {
  id: string;
  name: string;
  description: string;
  defaults: CadParameters;
  license: string;
  script_sha256: string;
};

type CadEngine = {
  id: string;
  name: string;
  role: string;
  license: string;
  required_version: string;
  installed: boolean;
  compatible: boolean;
  version: string | null;
  detail: string;
  executable: string | null;
};

type CadValidation = {
  kind: string;
  units: string;
  vertices: number | null;
  faces: number | null;
  watertight: boolean | null;
  is_volume: boolean | null;
  degenerate_faces: number | null;
  euler_number: number | null;
  mesh_volume_mm3: number | null;
  brep_volume_mm3: number | null;
  extents_mm: number[];
  expected_extents_mm: number[] | null;
  step_solids: number | null;
  step_volume_mm3: number | null;
  step_valid: boolean | null;
  tolerance_mm: number;
  volume_tolerance_ratio: number;
};

type CadOutputFile = {
  role: string;
  file_name: string;
  relative_path: string;
  bytes: number;
  sha256: string;
};

type CadJob = {
  id: number;
  kind: string;
  template: string | null;
  label: string;
  status: string;
  parameters: Record<string, unknown>;
  provenance: Record<string, unknown> | null;
  outputs: { files?: CadOutputFile[]; validation?: CadValidation } | null;
  validation: CadValidation | null;
  error: string | null;
  error_code: string | null;
  created_at_unix_ms: number;
  started_at_unix_ms: number | null;
  finished_at_unix_ms: number | null;
  updated_at_unix_ms: number;
};

type CadInput = {
  relative_path: string;
  name: string;
  bytes: number;
  kind: string;
};

type CadOverview = {
  engines: CadEngine[];
  templates: CadTemplate[];
  jobs: CadJob[];
  input_formats: string[];
  blender_targets: string[];
};

const TERMINAL = ["completed", "failed", "cancelled"];
const MESH_TARGETS = ["stl", "obj", "glb"];

const TEMPLATE_FIELDS: Record<string, string[]> = {
  mounting_plate: ["width", "depth", "thickness", "corner_radius", "hole_diameter", "hole_inset"],
  l_bracket: ["width", "depth", "height", "thickness", "base_hole_diameter", "wall_hole_diameter", "hole_inset"],
};

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 Б";
  if (bytes >= 1024 * 1024 * 1024) return (bytes / 1073741824).toFixed(2) + " ГБ";
  if (bytes >= 1024 * 1024) return (bytes / 1048576).toFixed(1) + " МБ";
  if (bytes >= 1024) return Math.round(bytes / 1024) + " КБ";
  return bytes + " Б";
}

function stringValue(value: unknown): string {
  return typeof value === "string" && value.length ? value : "—";
}

function recordValue(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

function fieldsFor(template: CadTemplate): string[] {
  const known = TEMPLATE_FIELDS[template.id];
  if (known) return known;
  return Object.keys(template.defaults).filter((key) => key !== "template");
}

function defaultFields(template: CadTemplate): Record<string, string> {
  const next: Record<string, string> = {};
  for (const key of fieldsFor(template)) {
    const value = template.defaults[key];
    next[key] = value === undefined ? "" : String(value);
  }
  return next;
}

function engineBadgeKey(engine: CadEngine): string {
  if (!engine.installed) return "cad.engineMissing";
  if (!engine.compatible) return "cad.engineIncompatible";
  return "cad.engineReady";
}

export function CadStudio() {
  const { t, localeTag } = useI18n();
  const [data, setData] = useState<CadOverview | null>(null);
  const [inputs, setInputs] = useState<CadInput[]>([]);
  const [templateId, setTemplateId] = useState("");
  const [fields, setFields] = useState<Record<string, string>>({});
  const [source, setSource] = useState("");
  const [target, setTarget] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const initialized = useRef(false);
  const localModels = useLocalModels("cad");

  const numberFormat = useMemo(() => new Intl.NumberFormat(localeTag, { maximumFractionDigits: 1 }), [localeTag]);
  const formatNumber = useCallback((value: number | null | undefined, digits = 1): string => {
    if (value === null || value === undefined || !Number.isFinite(value)) return "—";
    if (digits === 1) return numberFormat.format(value);
    return value.toFixed(digits);
  }, [numberFormat]);
  const formatExtents = useCallback((values: number[] | null | undefined): string => {
    if (!values || values.length === 0) return "—";
    return values.map((value) => formatNumber(value, 2)).join(" × ") + " " + t("cad.unitMm");
  }, [formatNumber, t]);

  const refresh = useCallback(async () => {
    try {
      const [overview, available] = await Promise.all([
        invoke<CadOverview>("p9_cad_overview", { limit: 40 }),
        invoke<CadInput[]>("p9_cad_inputs"),
      ]);
      setData(overview);
      setInputs(Array.isArray(available) ? available : []);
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

  useEffect(() => {
    if (initialized.current || !data?.templates.length) return;
    initialized.current = true;
    const first = data.templates[0];
    setTemplateId(first.id);
    setFields(defaultFields(first));
  }, [data]);

  const refreshAfterCadSetup = useCallback(async () => {
    try {
      const overview = await invoke<CadOverview>("p9_cad_overview", { limit: 40, refreshEngines: true });
      if (overview && typeof overview === "object" && !Array.isArray(overview)) setData(overview);
    } catch (reason) {
      setError(String(reason));
    }
  }, []);
  const cadquerySetup = useRuntimeSetup("cadquery", () => { void refreshAfterCadSetup(); });

  const templates = data?.templates ?? [];
  const engines = data?.engines ?? [];
  const activeTemplate = templates.find((item) => item.id === templateId) ?? templates[0];
  const blender = engines.find((item) => item.id === "blender");
  const freecad = engines.find((item) => item.id === "freecad");
  const cadquery = engines.find((item) => item.id === "cadquery");
  const cadqueryReady = Boolean(cadquery?.installed && cadquery?.compatible);
  const blenderReady = Boolean(blender?.installed && blender?.compatible);
  const freecadReady = Boolean(freecad?.installed && freecad?.compatible);

  const activeFields = activeTemplate ? fieldsFor(activeTemplate) : [];
  const numericValues = useMemo(() => {
    const parsed: Record<string, number> = {};
    let valid = activeFields.length > 0;
    for (const key of activeFields) {
      const raw = (fields[key] ?? "").trim().replace(",", ".");
      const value = raw === "" ? Number.NaN : Number(raw);
      if (!Number.isFinite(value)) valid = false;
      parsed[key] = value;
    }
    return { parsed, valid };
  }, [activeFields, fields]);

  const templateOptions = useMemo(() => templates.map((item) => ({ value: item.id, label: t("cad.template." + item.id) || item.name })), [templates, t]);
  const ownCad = useMemo(() => new Map((localModels.view?.models ?? []).map((item) => [item.relative_path, item])), [localModels.view]);
  const visibleInputs = useMemo(() => inputs.filter((item) => { const own = ownCad.get(item.relative_path); return !own || own.status === "ready"; }), [inputs, ownCad]);
  const inputOptions = useMemo(() => visibleInputs.map((item) => ({ value: item.relative_path, label: item.name + " · " + item.kind.toUpperCase() + " · " + formatBytes(item.bytes) + (ownCad.has(item.relative_path) ? " · " + t("localModels.own") : "") })), [visibleInputs, ownCad, t]);
  const selectedInput = visibleInputs.find((item) => item.relative_path === source) ?? null;
  const targetOptions = useMemo(() => {
    if (!selectedInput) return [];
    if (selectedInput.kind === "fcstd") return ["step"];
    const allowed = data?.blender_targets?.length ? data.blender_targets : MESH_TARGETS;
    return allowed.filter((value) => value !== selectedInput.kind);
  }, [selectedInput, data?.blender_targets]);
  const effectiveTarget = targetOptions.includes(target) ? target : (targetOptions[0] ?? "");
  const targetReady = selectedInput?.kind === "fcstd" ? freecadReady : blenderReady;
  const targetOptionsForSelect = useMemo(() => targetOptions.map((value) => ({ value, label: value.toUpperCase() })), [targetOptions]);

  async function run(label: string, operation: () => Promise<void>) {
    setBusy(label);
    setError(null);
    try { await operation(); } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function refreshEngines() {
    setBusy("engines");
    setError(null);
    try {
      const overview = await invoke<CadOverview>("p9_cad_overview", { limit: 40, refreshEngines: true });
      setData(overview);
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); }
  }

  function pickTemplate(id: string) {
    const next = templates.find((item) => item.id === id);
    if (!next) return;
    setTemplateId(id);
    setFields(defaultFields(next));
    setNotice(null);
  }

  async function enqueueParametric() {
    if (!activeTemplate || !numericValues.valid) return;
    const parameters: CadParameters = { template: activeTemplate.id };
    for (const key of activeFields) parameters[key] = numericValues.parsed[key];
    await run("enqueue", async () => {
      const job = await invoke<CadJob>("p9_cad_enqueue_parametric", { parameters });
      setNotice(t("cad.queuedNotice", { id: job.id }));
    });
  }

  async function importModel() {
    setError(null);
    try {
      const selected = await open({
        title: t("cad.chooseModelTitle"),
        multiple: false,
        directory: false,
        filters: [{ name: t("cad.modelFilter"), extensions: ["stl", "obj", "glb", "fcstd"] }],
      });
      if (typeof selected !== "string") return;
      setBusy("import");
      const imported = await invoke<CadInput>("p9_cad_import_model", { sourcePath: selected });
      setSource(imported.relative_path);
      setTarget("");
      setNotice(t("cad.importedNotice", { name: imported.name }));
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function enqueueConversion() {
    if (!selectedInput || !effectiveTarget) return;
    await run("convert", async () => {
      const job = await invoke<CadJob>("p9_cad_enqueue_conversion", { source: selectedInput.relative_path, targetFormat: effectiveTarget });
      setNotice(t("cad.queuedNotice", { id: job.id }));
    });
  }

  async function cancelJob(id: number) {
    await run("cancel-" + id, async () => {
      await invoke<CadJob>("p9_cad_cancel", { id });
      setNotice(t("cad.cancelNotice", { id }));
    });
  }

  async function retryJob(id: number) {
    await run("retry-" + id, async () => {
      const job = await invoke<CadJob>("p9_cad_retry", { id });
      setNotice(t("cad.queuedNotice", { id: job.id }));
    });
  }

  function jobCanRetry(job: CadJob): boolean {
    if (job.kind === "parametric") return cadqueryReady;
    if (job.kind === "freecad_step") return freecadReady;
    return blenderReady;
  }

  const submitDisabled = busy !== null || cadquerySetup.busy || !cadqueryReady || !activeTemplate || !numericValues.valid;
  const convertDisabled = busy !== null || !selectedInput || !effectiveTarget || !targetReady;

  return (
    <section className="music-studio cad-studio">
      <div className="section-heading">
        <div><h2>{t("cad.title")}</h2><p>{t("cad.subtitle")}</p></div>
        <span className="badge local">{t("cad.localBadge")}</span>
      </div>
      {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "cad.error", message: error, component: "cad", task_stage: "cad" }} /></div> : null}
      {notice ? <div className="notice" role="status">{notice}</div> : null}

      <div className="panel">
        <div className="music-heading-row">
          <div><h2>{t("cad.engineTitle")}</h2><p>{t("cad.engineHint")}</p></div>
          <button type="button" className="secondary" onClick={() => void refreshEngines()} disabled={busy !== null}>{busy === "engines" ? t("cad.engineRefreshing") : t("cad.engineRefresh")}</button>
        </div>
        <div className="music-grid cad-engines">
          {engines.map((engine) => <article className="music-job" key={engine.id}>
            <div className="music-job-head">
              <div><strong>{engine.name}</strong><span className="music-job-id">{engine.license} · {engine.role}</span></div>
              <span className={"badge " + (engine.installed && engine.compatible ? "local" : engine.installed ? "warning" : "")}>{t(engineBadgeKey(engine))}</span>
            </div>
            <div className="music-job-meta">
              <span>{t("cad.engineVersion")}: {engine.version ?? "—"}</span>
              <span>{t("cad.engineRequired")}: {engine.required_version}</span>
            </div>
            <p className="music-hint">{engine.detail}</p>
            {engine.id === "cadquery" ? <RuntimeSetupControls kind="cadquery" controller={cadquerySetup} /> : null}
          </article>)}
          {!engines.length ? <p className="music-empty">{t("cad.loading")}</p> : null}
        </div>
      </div>

      <div className="music-grid">
        <div className="panel">
          <div className="music-heading-row">
            <div><h2>{t("cad.designTitle")}</h2><p>{t("cad.designHint")}</p></div>
            <span className={"badge " + (cadqueryReady ? "local" : "")}>{cadqueryReady ? t("cad.engineReady") : t("cad.engineMissing")}</span>
          </div>
          {activeTemplate ? <>
            <div className="settings-grid">
              <label>{t("cad.templateLabel")}
                <Select value={activeTemplate.id} onChange={pickTemplate} options={templateOptions} disabled={busy !== null} />
              </label>
            </div>
            <p className="music-hint">{activeTemplate.description}</p>
            <div className="settings-grid">
              {activeFields.map((key) => <label key={key}>{t("cad.field." + key)}
                <input
                  type="number"
                  inputMode="decimal"
                  step="0.5"
                  value={fields[key] ?? ""}
                  onChange={(event) => setFields((current) => ({ ...current, [key]: event.target.value }))}
                  disabled={busy !== null}
                />
              </label>)}
            </div>
            <p className="music-hint">{t("cad.holesHint")}</p>
            {!cadqueryReady ? <p className="music-note">{cadquery?.detail ?? t("cad.designUnavailable")}</p> : null}
            {!cadqueryReady ? <RuntimeSetupControls kind="cadquery" controller={cadquerySetup} /> : null}
            <div className="form-actions">
              <button type="button" className="primary" onClick={() => void enqueueParametric()} disabled={submitDisabled}>{busy === "enqueue" ? t("cad.enqueuing") : t("cad.enqueue")}</button>
            </div>
            {!numericValues.valid ? <p className="music-hint">{t("cad.paramInvalid")}</p> : null}
          </> : <p className="music-empty">{t("cad.loading")}</p>}
        </div>

        <div className="panel">
          <div className="music-heading-row">
            <div><h2>{t("cad.conversionTitle")}</h2><p>{t("cad.conversionHint")}</p></div>
          </div>
          <div className="music-source">
            <label>{t("cad.sourceLabel")}
              <Select value={source} onChange={(value) => { setSource(value); setTarget(""); }} options={inputOptions} placeholder={t("cad.noInputs")} disabled={visibleInputs.length === 0 || busy !== null} />
            </label>
            <button type="button" className="secondary" onClick={() => void importModel()} disabled={busy !== null}>{busy === "import" ? t("cad.importing") : t("cad.chooseModel")}</button>
          </div>
          <div className="settings-grid">
            <label>{t("cad.targetLabel")}
              <Select value={effectiveTarget} onChange={setTarget} options={targetOptionsForSelect} placeholder={t("cad.noTargets")} disabled={!selectedInput || targetOptionsForSelect.length === 0 || busy !== null} />
            </label>
          </div>
          {selectedInput && !targetReady ? <p className="music-note">{(selectedInput.kind === "fcstd" ? freecad : blender)?.detail}</p> : null}
          <p className="music-hint">{t("cad.conversionNote")}</p>
          <div className="form-actions">
            <button type="button" className="primary" onClick={() => void enqueueConversion()} disabled={convertDisabled}>{busy === "convert" ? t("cad.converting") : t("cad.convert")}</button>
          </div>
          <LocalModelsPanel kind="cad" controller={localModels} compact />
        </div>
      </div>

      <div className="panel">
        <div className="music-heading-row">
          <div><h2>{t("cad.historyTitle")}</h2><p>{t("cad.historyHint")}</p></div>
          <span className="music-job-id">{data?.jobs.length ?? 0}</span>
        </div>
        {!data?.jobs.length ? <p className="music-empty">{t("cad.empty")}</p> : <div className="music-jobs">
          {data.jobs.map((job) => {
            const parameters = recordValue(job.parameters) ?? {};
            const terminal = TERMINAL.includes(job.status);
            const validation = job.validation ?? job.outputs?.validation ?? null;
            const files = (job.outputs?.files ?? []).filter((file) => file.role !== "report");
            const report = (job.outputs?.files ?? []).find((file) => file.role === "report");
            const provenance = recordValue(job.provenance);
            const engineInfo = recordValue(provenance?.engine);
            const validatorInfo = recordValue(provenance?.validator);
            const sourceInfo = recordValue(provenance?.source);
            const isParametric = job.kind === "parametric";
            const jobTemplate = job.template ? templates.find((item) => item.id === job.template) : undefined;
            const extraFields = jobTemplate
              ? fieldsFor(jobTemplate).filter((key) => !["width", "depth", "height", "thickness"].includes(key))
              : [];
            return <article className={"music-job " + job.status} key={job.id}>
              <div className="music-job-head">
                <div><strong>{job.label}</strong><span className="music-job-id">#{job.id} · {t("cad.kind." + job.kind)}</span></div>
                <span className={"badge " + (job.status === "completed" ? "local" : job.status === "failed" ? "cloud" : "")}>{t("cad.status." + job.status)}</span>
              </div>
              <div className="music-job-meta">
                {isParametric ? extraFields.map((key) => <span key={key}>{t("cad.field." + key).replace(", " + t("cad.unitMm"), "")}: {formatNumber(Number(parameters[key]), 2)}</span>) : null}
                {!isParametric ? <span>{String(parameters.source_kind ?? "").toUpperCase()} → {String(parameters.target_kind ?? "").toUpperCase()}</span> : null}
                {!isParametric && typeof parameters.source === "string" ? <span className="music-path"><code>{parameters.source}</code></span> : null}
              </div>
              {job.error ? <div className="music-job-error">{job.error}<ErrorActions seed={{ code: "cad.job_failed", message: job.error, component: "cad", task_stage: "cad", engine_name: "Blender/FreeCAD/CadQuery" }} /></div> : null}
              {validation ? <div className="music-job-meta">
                <span>{t("cad.dimensions")}: {formatExtents(validation.extents_mm)}</span>
                {validation.expected_extents_mm ? <span>{t("cad.expected")}: {formatExtents(validation.expected_extents_mm)}</span> : null}
                {validation.mesh_volume_mm3 !== null ? <span>{t("cad.meshVolume")}: {formatNumber(validation.mesh_volume_mm3)} {t("cad.unitMm3")}</span> : null}
                {validation.brep_volume_mm3 !== null ? <span>{t("cad.brepVolume")}: {formatNumber(validation.brep_volume_mm3)} {t("cad.unitMm3")}</span> : null}
                {validation.step_volume_mm3 !== null ? <span>{t("cad.stepVolume")}: {formatNumber(validation.step_volume_mm3)} {t("cad.unitMm3")}</span> : null}
                {validation.watertight !== null ? <span>{t("cad.watertight")}: {validation.watertight ? t("cad.yes") : t("cad.no")}</span> : null}
                {validation.is_volume !== null ? <span>{t("cad.isVolume")}: {validation.is_volume ? t("cad.yes") : t("cad.no")}</span> : null}
                {validation.step_solids !== null ? <span>{t("cad.solids")}: {validation.step_solids}</span> : null}
                {validation.step_valid !== null ? <span>{t("cad.stepValid")}: {validation.step_valid ? t("cad.yes") : t("cad.no")}</span> : null}
              </div> : null}
              <div className="form-actions">
                {!terminal ? <button type="button" className="danger" onClick={() => void cancelJob(job.id)} disabled={busy !== null}>{t("cad.cancel")}</button> : null}
                {terminal ? <button type="button" className="secondary" onClick={() => void retryJob(job.id)} disabled={busy !== null || !jobCanRetry(job)}>{t("cad.retry")}</button> : null}
              </div>
              {validation || provenance || files.length ? <details className="music-advanced">
                <summary>{t("cad.detailsTitle")}</summary>
                {validation ? <div className="music-provenance">
                  <div><dt>{t("cad.validationTitle")}</dt><dd>{validation.kind} · {validation.units}</dd></div>
                  {validation.vertices !== null ? <div><dt>{t("cad.vertices")}</dt><dd>{validation.vertices}</dd></div> : null}
                  {validation.faces !== null ? <div><dt>{t("cad.faces")}</dt><dd>{validation.faces}</dd></div> : null}
                  {validation.degenerate_faces !== null ? <div><dt>{t("cad.degenerate")}</dt><dd>{validation.degenerate_faces}</dd></div> : null}
                  {validation.euler_number !== null ? <div><dt>{t("cad.euler")}</dt><dd>{validation.euler_number}</dd></div> : null}
                  <div><dt>{t("cad.tolerance")}</dt><dd>{validation.tolerance_mm} {t("cad.unitMm")}</dd></div>
                  <div><dt>{t("cad.volumeTolerance")}</dt><dd>{formatNumber(validation.volume_tolerance_ratio * 100, 0)}%</dd></div>
                </div> : null}
                {provenance ? <div className="music-provenance">
                  <div><dt>{t("cad.engineName")}</dt><dd>{stringValue(engineInfo?.name)}</dd></div>
                  <div><dt>{t("cad.engineVersion")}</dt><dd>{stringValue(engineInfo?.version)}</dd></div>
                  <div><dt>{t("cad.validator")}</dt><dd>{stringValue(validatorInfo?.name)} {stringValue(validatorInfo?.version)}</dd></div>
                  <div><dt>{t("cad.license")}</dt><dd>{stringValue(provenance.license)}</dd></div>
                  {provenance.template ? <div><dt>{t("cad.templateLabel")}</dt><dd>{stringValue(provenance.template)}</dd></div> : null}
                  {provenance.script_sha256 ? <div><dt>{t("cad.scriptHash")}</dt><dd><code title={stringValue(provenance.script_sha256)}>{stringValue(provenance.script_sha256).slice(0, 16)}…</code></dd></div> : null}
                  {provenance.sandbox ? <div><dt>{t("cad.sandbox")}</dt><dd>{stringValue(provenance.sandbox)}</dd></div> : null}
                  {provenance.units ? <div><dt>{t("cad.units")}</dt><dd>{stringValue(provenance.units)}</dd></div> : null}
                  {sourceInfo ? <div><dt>{t("cad.sourceModel")}</dt><dd><code>{stringValue(sourceInfo.relative_path)}</code></dd></div> : null}
                </div> : null}
                {files.length ? <ul className="music-exports">
                  {files.map((file) => <li key={file.relative_path}>
                    <span className="badge local">{file.role}</span>
                    <span>{t("cad.files")}: <code>{file.relative_path}</code> · {formatBytes(file.bytes)}</span>
                    <code title={file.sha256}>{file.sha256.slice(0, 16)}…</code>
                  </li>)}
                  {report ? <li><span className="badge">{report.role}</span><span><code>{report.relative_path}</code> · {formatBytes(report.bytes)}</span></li> : null}
                </ul> : null}
              </details> : null}
            </article>;
          })}
        </div>}
      </div>
    </section>
  );
}
