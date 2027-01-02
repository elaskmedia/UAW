import { invoke } from "@tauri-apps/api/core";
import { useEffect, useMemo, useState } from "react";
import { useI18n } from "./i18n";

export type DiagnosticInput = {
  code: string;
  message: string;
  stack?: string;
  component?: string;
  task_stage?: string;
  mode?: string;
  engine_name?: string;
  engine_version?: string;
  engine_status?: string;
  what_did?: string;
  expected?: string;
  happened?: string;
  repeats?: string;
  include_logs?: boolean;
  include_hardware?: boolean;
};

export type DiagnosticBundle = {
  report: {
    schema_version: number;
    generated_at_unix_ms: number;
    timezone_utc_offset_minutes: number;
    app: { version: string; build: string; operating_system: string };
    error: { code: string; message: string; component: string };
    system: unknown | null;
    events: unknown[] | null;
  };
  markdown: string;
};

type DiagnosticSaved = DiagnosticBundle & { file_name: string };
export type DiagnosticSeed = Pick<DiagnosticInput, "code" | "message" | "component" | "task_stage" | "mode" | "engine_name" | "engine_version" | "engine_status">;

export type SystemCheck = {
  schema_version: number;
  generated_at_unix_ms: number;
  status: "ready" | "attention" | "blocked";
  checks: Array<{ id: string; label: string; status: "ok" | "warning" | "blocked"; detail: string }>;
  blockers: string[];
};

export const DIAGNOSTIC_EVENT = "uaw://diagnostic-request";
export const DIAGNOSTIC_FORM_URL = "https://github.com/elaskmedia/UAW/issues/new?template=bug_report.yml";

export function diagnosticInput(seed: DiagnosticSeed, overrides: Partial<DiagnosticInput> = {}): DiagnosticInput {
  return {
    code: seed.code || "ui.error",
    message: seed.message,
    component: seed.component ?? "ui",
    task_stage: seed.task_stage,
    mode: seed.mode,
    engine_name: seed.engine_name,
    engine_version: seed.engine_version,
    engine_status: seed.engine_status,
    include_logs: true,
    include_hardware: true,
    ...overrides,
  };
}

export function requestDiagnostic(seed: DiagnosticSeed) {
  window.dispatchEvent(new CustomEvent<DiagnosticSeed>(DIAGNOSTIC_EVENT, { detail: seed }));
}

export function SystemCheckResult({ check }: { check: SystemCheck }) {
  const { t } = useI18n();
  const overall = check.status === "ready" ? t("diagnostics.systemCheckReady") : check.status === "attention" ? t("diagnostics.systemCheckAttention") : t("diagnostics.systemCheckBlocked");
  const statusLabel = (status: "ok" | "warning" | "blocked") => status === "ok" ? t("diagnostics.systemItemOk") : status === "warning" ? t("diagnostics.systemItemWarning") : t("diagnostics.systemCheckBlocked");
  return (
    <div className={`system-check-result status-${check.status}`} aria-live="polite">
      <div className="system-check-overall"><strong>{overall}</strong><span>{t("diagnostics.systemCheckUpdated")}</span></div>
      {check.blockers.length ? (
        <div className="system-check-blockers">
          <strong>{t("diagnostics.systemCheckBlockers")}</strong>
          <ul>{check.blockers.map((blocker) => <li key={blocker}>{blocker}</li>)}</ul>
        </div>
      ) : null}
      <div className="system-check-list">
        {check.checks.map((item) => (
          <article className={`system-check-item status-${item.status}`} key={item.id}>
            <div><strong>{item.label}</strong><span className={`badge ${item.status === "ok" ? "local" : item.status === "blocked" ? "warning" : ""}`}>{statusLabel(item.status)}</span></div>
            <p>{item.detail}</p>
          </article>
        ))}
      </div>
    </div>
  );
}

/** Two actions shown beside every visible error. Collection stays local. */
export function ErrorActions({ seed }: { seed: DiagnosticSeed }) {
  const { t } = useI18n();
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle");
  const input = useMemo(() => diagnosticInput(seed), [seed.code, seed.message, seed.component]);

  useEffect(() => {
    // The Rust side bounds and rotates the file and never sends it anywhere.
    void invoke("diagnostics_capture_error", { input: diagnosticInput(seed) }).catch(() => undefined);
  }, [seed.code, seed.message, seed.component]);

  async function copyReport() {
    try {
      const bundle = await invoke<DiagnosticBundle>("diagnostics_preview", { input });
      await navigator.clipboard.writeText(bundle.markdown);
      setCopyState("copied");
    } catch {
      setCopyState("failed");
    }
  }

  return (
    <div className="diagnostic-error-actions">
      <button type="button" className="secondary compact-action" onClick={() => requestDiagnostic(seed)}>{t("diagnostics.reportError")}</button>
      <button type="button" className="ghost compact-action" onClick={() => void copyReport()}>{copyState === "copied" ? t("diagnostics.copied") : t("diagnostics.copyReport")}</button>
      {copyState === "failed" ? <span role="status">{t("diagnostics.copyFailed")}</span> : null}
    </div>
  );
}

export function DiagnosticDialog({ seed, onClose }: { seed: DiagnosticSeed; onClose: () => void }) {
  const { t } = useI18n();
  const [whatDid, setWhatDid] = useState("");
  const [expected, setExpected] = useState("");
  const [happened, setHappened] = useState("");
  const [repeats, setRepeats] = useState("");
  const [includeLogs, setIncludeLogs] = useState(true);
  const [includeHardware, setIncludeHardware] = useState(true);
  const [bundle, setBundle] = useState<DiagnosticBundle | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [savedName, setSavedName] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const input = useMemo(() => diagnosticInput(seed, {
    what_did: whatDid,
    expected,
    happened,
    repeats,
    include_logs: includeLogs,
    include_hardware: includeHardware,
  }), [seed, whatDid, expected, happened, repeats, includeLogs, includeHardware]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => { if (event.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    let current = true;
    setError(null);
    setSavedName(null);
    const timer = window.setTimeout(() => {
      void invoke<DiagnosticBundle>("diagnostics_preview", { input })
        .then((next) => { if (current) { setBundle(next); setCopied(false); } })
        .catch((reason) => { if (current) setError(String(reason)); });
    }, 220);
    return () => { current = false; window.clearTimeout(timer); };
  }, [input]);

  async function copy() {
    if (!bundle) return;
    try {
      await navigator.clipboard.writeText(bundle.markdown);
      setCopied(true);
    } catch (reason) { setError(String(reason)); }
  }

  async function save() {
    setBusy(true);
    setError(null);
    try {
      const saved = await invoke<DiagnosticSaved>("diagnostics_save", { input });
      setBundle(saved);
      setSavedName(saved.file_name);
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(false); }
  }

  return (
    <div className="modal-backdrop glass-scrim" role="presentation" onClick={onClose}>
      <div className="modal diagnostic-dialog" role="dialog" aria-modal="true" aria-labelledby="diagnostic-title" onClick={(event) => event.stopPropagation()}>
        <button type="button" className="icon-button modal-close" aria-label={t("common.close")} onClick={onClose}>×</button>
        <h2 id="diagnostic-title">{t("diagnostics.title")}</h2>
        <p>{t("diagnostics.intro")}</p>
        <div className="diagnostic-code"><span>{t("diagnostics.event")}</span><code>{seed.code}</code></div>
        <p className="diagnostic-error-text" role="alert">{seed.message}</p>
        <div className="diagnostic-fields">
          <label>{t("diagnostics.whatDid")}<textarea value={whatDid} maxLength={4000} rows={2} onChange={(event) => setWhatDid(event.target.value)} /></label>
          <label>{t("diagnostics.expected")}<textarea value={expected} maxLength={4000} rows={2} onChange={(event) => setExpected(event.target.value)} /></label>
          <label>{t("diagnostics.happened")}<textarea value={happened} maxLength={4000} rows={2} onChange={(event) => setHappened(event.target.value)} /></label>
          <label>{t("diagnostics.repeats")}<input value={repeats} maxLength={500} onChange={(event) => setRepeats(event.target.value)} /></label>
        </div>
        <div className="diagnostic-includes">
          <label><input type="checkbox" checked={includeLogs} onChange={(event) => setIncludeLogs(event.target.checked)} />{t("diagnostics.includeLogs")}</label>
          <label><input type="checkbox" checked={includeHardware} onChange={(event) => setIncludeHardware(event.target.checked)} />{t("diagnostics.includeHardware")}</label>
        </div>
        <p className="diagnostic-privacy">{t("diagnostics.privacy")}</p>
        {error ? <p className="backup-inline-error" role="alert">{error}</p> : null}
        {bundle ? <pre className="diagnostic-preview" aria-label={t("diagnostics.preview")}>{bundle.markdown}</pre> : <p role="status">{t("diagnostics.loading")}</p>}
        {savedName ? <p role="status">{t("diagnostics.saved", { file: savedName })}</p> : null}
        <div className="form-actions diagnostic-actions">
          <button type="button" className="secondary" onClick={() => void copy()} disabled={!bundle}>{copied ? t("diagnostics.copied") : t("diagnostics.copyReport")}</button>
          <button type="button" className="secondary" onClick={() => void save()} disabled={!bundle || busy}>{busy ? t("diagnostics.saving") : t("diagnostics.saveReport")}</button>
          <a className="button secondary" href={DIAGNOSTIC_FORM_URL} target="_blank" rel="noreferrer">{t("diagnostics.openForm")}</a>
        </div>
        <p className="muted">{t("diagnostics.manualSend")}</p>
      </div>
    </div>
  );
}
