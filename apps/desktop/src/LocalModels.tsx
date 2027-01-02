import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";

export type LocalModelKind = "image" | "video" | "music" | "cad" | "text";

export type LocalModelFile = {
  role: string | null;
  label: string | null;
  file_name: string;
  relative_path: string;
  path: string;
  size_bytes: number;
  modified_at_unix_ms: number;
  sha256: string;
  verified_at_unix_ms: number;
};

export type LocalModel = {
  id: string;
  kind: LocalModelKind;
  name: string;
  custom: boolean;
  status: "ready" | "incompatible" | "missing" | string;
  compatible: boolean;
  hidden: boolean;
  reason: string | null;
  file_name: string;
  relative_path: string;
  path: string;
  size_bytes: number;
  modified_at_unix_ms: number;
  sha256: string;
  discovered_at_unix_ms: number;
  verified_at_unix_ms: number;
  files: LocalModelFile[];
  ollama_model?: string | null;
};

export type LocalModelDirectory = { label: string; path: string };

export type LocalModelLocation = {
  kind: LocalModelKind;
  directories: LocalModelDirectory[];
  accepted: string[];
  hint: string;
  engine_installed: boolean;
};

export type LocalModelKindView = {
  kind: LocalModelKind;
  location: LocalModelLocation;
  models: LocalModel[];
  scanned_at_unix_ms: number | null;
};

export type LocalModelsController = {
  view: LocalModelKindView | null;
  busy: string | null;
  error: string | null;
  scan: () => Promise<void>;
  openFolder: () => Promise<void>;
  setHidden: (id: string, hidden: boolean) => Promise<void>;
  forget: (id: string) => Promise<void>;
  importOllama: (id: string) => Promise<void>;
};

export function formatModelBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 Б";
  if (bytes >= 1024 * 1024 * 1024) return (bytes / 1073741824).toFixed(2) + " ГБ";
  if (bytes >= 1024 * 1024) return (bytes / 1048576).toFixed(1) + " МБ";
  if (bytes >= 1024) return Math.round(bytes / 1024) + " КБ";
  return bytes + " Б";
}

/** Общее состояние своих моделей: скан по запросу, открытие папок, скрытие и удаление из списка. */
export function useLocalModels(kind: LocalModelKind, onChanged?: () => void): LocalModelsController {
  const [view, setView] = useState<LocalModelKindView | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  const changed = useRef(onChanged);
  changed.current = onChanged;

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  const apply = useCallback((next: LocalModelKindView) => {
    if (alive.current) setView(next);
  }, []);

  const scan = useCallback(async () => {
    setBusy("scan");
    setError(null);
    try {
      const next = await invoke<LocalModelKindView>("local_models_scan", { kind });
      apply(next);
    } catch (reason) {
      if (alive.current) setError(String(reason));
    } finally {
      if (alive.current) setBusy(null);
    }
  }, [apply, kind]);

  useEffect(() => {
    void scan();
  }, [scan]);

  const openFolder = useCallback(async () => {
    setBusy("open");
    setError(null);
    try {
      const location = await invoke<LocalModelLocation>("local_models_open", { kind });
      if (alive.current) {
        setView((current) => current ? { ...current, location } : { kind, location, models: [], scanned_at_unix_ms: null });
      }
    } catch (reason) {
      if (alive.current) setError(String(reason));
    } finally {
      if (alive.current) setBusy(null);
    }
  }, [kind]);

  const setHidden = useCallback(async (id: string, hidden: boolean) => {
    setBusy("hide:" + id);
    setError(null);
    try {
      const models = await invoke<LocalModel[]>("local_models_set_hidden", { id, hidden });
      if (alive.current) setView((current) => current ? { ...current, models } : current);
      changed.current?.();
    } catch (reason) {
      if (alive.current) setError(String(reason));
    } finally {
      if (alive.current) setBusy(null);
    }
  }, []);

  const forget = useCallback(async (id: string) => {
    setBusy("forget:" + id);
    setError(null);
    try {
      const models = await invoke<LocalModel[]>("local_models_forget", { id });
      if (alive.current) setView((current) => current ? { ...current, models } : current);
      changed.current?.();
    } catch (reason) {
      if (alive.current) setError(String(reason));
    } finally {
      if (alive.current) setBusy(null);
    }
  }, []);

  const importOllama = useCallback(async (id: string) => {
    setBusy("import:" + id);
    setError(null);
    try {
      await invoke<LocalModel>("local_models_import_ollama", { id });
      const next = await invoke<LocalModelKindView>("local_models_list", { kind });
      apply(next);
      changed.current?.();
    } catch (reason) {
      if (alive.current) setError(String(reason));
    } finally {
      if (alive.current) setBusy(null);
    }
  }, [apply, kind]);

  return { view, busy, error, scan, openFolder, setHidden, forget, importOllama };
}

type PanelProps = {
  kind: LocalModelKind;
  controller: LocalModelsController;
  allowImport?: boolean;
  compact?: boolean;
};

export function LocalModelsPanel({ kind, controller, allowImport = false, compact = false }: PanelProps) {
  const { t, localeTag } = useI18n();
  const { view, busy, error } = controller;
  const models = view?.models ?? [];
  const visible = models.filter((model) => !model.hidden);
  const hidden = models.filter((model) => model.hidden);
  const location = view?.location;
  const statusLabel = (model: LocalModel) => model.status === "ready"
    ? t("localModels.statusReady")
    : model.status === "missing"
      ? t("localModels.statusMissing")
      : t("localModels.statusIncompatible");
  async function forget(model: LocalModel) {
    if (!window.confirm(t("localModels.confirmForget", { name: model.name }))) return;
    await controller.forget(model.id);
  }
  return (
    <section className={compact ? "local-models-panel compact" : "local-models-panel"} aria-label={t("localModels.title")}>
      <div className="local-models-head">
        <div>
          <h3>{t("localModels.titleKind." + kind)}</h3>
          <p className="workshop-hint">{location?.hint ?? t("localModels.loading")}</p>
        </div>
        <div className="form-actions local-models-actions">
          <button type="button" className="secondary" onClick={() => void controller.openFolder()} disabled={busy !== null}>{busy === "open" ? t("localModels.opening") : t("localModels.openLocation")}</button>
          <button type="button" className="secondary" onClick={() => void controller.scan()} disabled={busy !== null}>{busy === "scan" ? t("localModels.scanning") : t("localModels.refresh")}</button>
        </div>
      </div>
      {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "local_models.error", message: error, component: "local-models", task_stage: "models" }} /></div> : null}
      {location?.directories.length ? (
        <div className="local-models-paths">
          {location.directories.map((directory) => (
            <div className="local-models-path-row" key={directory.path}>
              <span className="local-models-path-label">{directory.label}</span>
              <code title={directory.path}>{directory.path}</code>
            </div>
          ))}
        </div>
      ) : null}
      {location && !location.engine_installed ? <p className="music-note">{t("localModels.engineMissing." + kind)}</p> : null}
      {location?.accepted.length ? <p className="workshop-hint">{t("localModels.accepted")}: {location.accepted.join(" · ")}</p> : null}
      {visible.length ? (
        <div className="local-models-list">
          {visible.map((model) => (
            <article className={"local-model-card " + model.status} key={model.id}>
              <div className="local-model-head">
                <strong>{model.name}</strong>
                <span className="badge local">{t("localModels.own")}</span>
                <span className={"badge " + (model.status === "ready" ? "local" : model.status === "missing" ? "" : "warning")}>{statusLabel(model)}</span>
                {model.ollama_model ? <span className="badge local">{t("localModels.connected")}</span> : null}
              </div>
              <p className="local-model-path"><code title={model.path}>{model.path}</code></p>
              <div className="local-model-meta">
                <span>{formatModelBytes(model.size_bytes)}</span>
                {model.sha256 ? <span title={model.sha256}>{t("localModels.sha")}: <code>{model.sha256.slice(0, 16)}…</code></span> : null}
                {model.verified_at_unix_ms ? <span>{t("localModels.checkedAt", { date: new Date(model.verified_at_unix_ms).toLocaleString(localeTag) })}</span> : null}
                {model.files.length > 1 ? <span>{t("localModels.fileCount", { count: model.files.length })}</span> : null}
              </div>
              {model.reason ? <div className="music-job-error" role="status">{model.reason}<ErrorActions seed={{ code: "local_models.incompatible", message: model.reason, component: "local-models", task_stage: "models" }} /></div> : null}
              {model.files.length > 1 ? (
                <details className="music-advanced">
                  <summary>{t("localModels.files")}</summary>
                  <ul className="local-model-files">
                    {model.files.map((file) => (
                      <li key={file.relative_path}>
                        <span>{file.label ?? file.role ?? file.file_name}</span>
                        <code title={file.path}>{file.file_name}</code>
                        <span>{formatModelBytes(file.size_bytes)}</span>
                        {file.sha256 ? <code title={file.sha256}>{file.sha256.slice(0, 16)}…</code> : null}
                      </li>
                    ))}
                  </ul>
                </details>
              ) : null}
              <div className="form-actions">
                {allowImport && model.status === "ready" && !model.ollama_model ? (
                  <button type="button" className="primary" onClick={() => void controller.importOllama(model.id)} disabled={busy !== null}>{busy === "import:" + model.id ? t("localModels.importing") : t("localModels.importOllama")}</button>
                ) : null}
                <button type="button" className="secondary" onClick={() => void controller.setHidden(model.id, true)} disabled={busy !== null}>{t("localModels.hide")}</button>
                <button type="button" className="danger" onClick={() => void forget(model)} disabled={busy !== null}>{t("localModels.forget")}</button>
              </div>
            </article>
          ))}
        </div>
      ) : <p className="workshop-muted">{location && !location.engine_installed ? t("localModels.engineMissingHint") : t("localModels.empty")}</p>}
      {hidden.length ? (
        <details className="local-models-hidden">
          <summary>{t("localModels.hiddenCount", { count: hidden.length })}</summary>
          {hidden.map((model) => (
            <div className="local-model-hidden-row" key={model.id}>
              <span>{model.name}</span>
              <button type="button" className="secondary" onClick={() => void controller.setHidden(model.id, false)} disabled={busy !== null}>{t("localModels.restore")}</button>
            </div>
          ))}
        </details>
      ) : null}
    </section>
  );
}
