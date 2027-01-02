import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";

export type RuntimeSetupKind = "acestep" | "cadquery";

export type RuntimeSetupPart = {
  id: string;
  label: string;
  installed: boolean;
  integrity: string;
  bytes: number;
};

export type RuntimeSetupStatus = {
  kind: string;
  state: string;
  installed: boolean;
  integrity: string;
  removable: boolean;
  detail: string;
  license: string;
  version: string;
  path: string | null;
  total_files: number;
  ready_files: number;
  download_total_bytes: number;
  download_remaining_bytes: number;
  min_free_bytes: number;
  min_ram_bytes: number;
  min_vram_bytes: number;
  parts: RuntimeSetupPart[];
};

export type RuntimeInstallProgress = {
  kind: string;
  phase: string;
  downloaded: number;
  total: number | null;
  message: string;
};

export type RuntimeSetupResult = {
  kind: string;
  installed: boolean;
  already_installed: boolean;
  path: string;
  bytes_downloaded: number;
};

export type RuntimeSetupController = {
  status: RuntimeSetupStatus | null;
  busy: boolean;
  cancelling: boolean;
  progress: RuntimeInstallProgress | null;
  error: string | null;
  notice: string | null;
  install: () => Promise<void>;
  cancel: () => Promise<void>;
  remove: () => Promise<void>;
  refresh: () => Promise<void>;
};

const KNOWN_STATES = ["ready", "partial", "damaged", "not_installed"];
const KNOWN_PHASES = ["prepare", "engine-download", "engine-extract", "weights-download", "download", "install", "verify", "done"];

function asStatus(value: unknown): RuntimeSetupStatus | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as RuntimeSetupStatus) : null;
}

export function formatRuntimeBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 Б";
  if (bytes >= 1024 * 1024 * 1024) return (bytes / 1073741824).toFixed(1).replace(".", ",") + " ГБ";
  if (bytes >= 1024 * 1024) return Math.round(bytes / 1048576) + " МБ";
  if (bytes >= 1024) return Math.round(bytes / 1024) + " КБ";
  return Math.round(bytes) + " Б";
}

export function useRuntimeSetup(kind: RuntimeSetupKind, onChanged?: () => void): RuntimeSetupController {
  const { t } = useI18n();
  const [status, setStatus] = useState<RuntimeSetupStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [progress, setProgress] = useState<RuntimeInstallProgress | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const operationRef = useRef<string | null>(null);
  const busyRef = useRef(false);
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;

  const refresh = useCallback(async () => {
    try {
      const next = await invoke<RuntimeSetupStatus | null>("runtime_setup_status", { kind });
      setStatus(asStatus(next));
    } catch (reason) {
      setError(String(reason));
    }
  }, [kind]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<RuntimeInstallProgress>("uaw://runtime-setup-progress", (event) => {
      const payload = event.payload;
      if (!payload || payload.kind !== kind) return;
      setProgress(payload);
    })
      .then((dispose) => {
        if (typeof dispose !== "function") return;
        if (disposed) dispose();
        else unlisten = dispose;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [kind]);

  useEffect(() => {
    const timer = window.setInterval(() => {
      if (!document.hidden && !busyRef.current) void refresh();
    }, 4000);
    const onVisible = () => {
      if (!document.hidden && !busyRef.current) void refresh();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refresh]);

  const install = useCallback(async () => {
    if (busyRef.current) return;
    const operationId = kind + "-" + Date.now() + "-" + Math.random().toString(36).slice(2, 8);
    operationRef.current = operationId;
    busyRef.current = true;
    setBusy(true);
    setCancelling(false);
    setError(null);
    setNotice(null);
    setProgress({ kind, phase: "prepare", downloaded: 0, total: null, message: "" });
    try {
      const result = await invoke<RuntimeSetupResult>("runtime_setup_install", { kind, operationId });
      setNotice(result && result.already_installed ? t("runtimeSetup.alreadyInstalled") : t("runtimeSetup.installedNotice"));
      setProgress(null);
    } catch (reason) {
      const message = String(reason);
      if (message.includes("runtime-install-cancelled") || message.includes("download cancelled")) {
        setNotice(t("runtimeSetup.cancelled"));
      } else {
        setError(message);
      }
      setProgress(null);
    } finally {
      operationRef.current = null;
      busyRef.current = false;
      setBusy(false);
      setCancelling(false);
      await refresh();
      onChangedRef.current?.();
    }
  }, [kind, refresh, t]);

  const cancel = useCallback(async () => {
    const operationId = operationRef.current;
    if (!operationId) return;
    setCancelling(true);
    try {
      await invoke<boolean>("runtime_setup_cancel", { operationId });
    } catch (reason) {
      setError(String(reason));
    }
  }, []);

  const remove = useCallback(async () => {
    if (busyRef.current) return;
    if (!window.confirm(t("runtimeSetup.confirmRemove"))) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await invoke<RuntimeSetupStatus | null>("runtime_setup_remove", { kind });
      setStatus(asStatus(next));
      setNotice(t("runtimeSetup.removed"));
    } catch (reason) {
      setError(String(reason));
    } finally {
      busyRef.current = false;
      setBusy(false);
      await refresh();
      onChangedRef.current?.();
    }
  }, [kind, refresh, t]);

  return { status, busy, cancelling, progress, error, notice, install, cancel, remove, refresh };
}

function RuntimeSetupBody({ kind, controller }: { kind: RuntimeSetupKind; controller: RuntimeSetupController }) {
  const { t } = useI18n();
  const { status, busy, cancelling, progress, error, notice, install, cancel, remove, refresh } = controller;
  if (!status) {
    return (
      <>
        <div className="card-top"><strong>{t("runtimeSetup.title." + kind)}</strong><span className="badge">{t("runtimeSetup.state.loading")}</span></div>
        {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "runtime.setup_error", message: error, component: "runtime", task_stage: "setup" }} /></div> : null}
      </>
    );
  }
  const stateKey = KNOWN_STATES.includes(status.state) ? status.state : "partial";
  const verified = status.installed && status.integrity === "ok";
  const phaseKey = progress && KNOWN_PHASES.includes(progress.phase) ? progress.phase : "prepare";
  const percent = progress && progress.total && progress.total > 0
    ? Math.max(0, Math.min(100, Math.round((progress.downloaded / progress.total) * 100)))
    : null;
  const installLabel = status.state === "damaged"
    ? t("runtimeSetup.restore")
    : status.state === "partial"
      ? t("runtimeSetup.continue")
      : status.state === "ready" && status.integrity !== "ok"
        ? t("runtimeSetup.verify")
        : t("runtimeSetup.install");
  const requirements = kind === "acestep" ? t("runtimeSetup.acestepRequirements") : t("runtimeSetup.cadqueryRequirements");
  const sizeText = kind === "acestep"
    ? t("runtimeSetup.acestepSize", { size: formatRuntimeBytes(status.download_total_bytes || status.download_remaining_bytes) })
    : t("runtimeSetup.cadquerySize");
  return (
    <>
      <div className="card-top">
        <strong>{t("runtimeSetup.title." + kind)}</strong>
        <span className={"badge " + (verified ? "local" : stateKey === "damaged" ? "warning" : "")}>{t("runtimeSetup.state." + stateKey)}</span>
      </div>
      <p className="muted">{t("runtimeSetup.description." + kind)}</p>
      <p className="muted small">{status.version} · {t("runtimeSetup.licenseLabel")}: {status.license}</p>
      <p className="muted small">{sizeText}</p>
      {kind === "acestep" && status.total_files > 0
        ? <p className="muted small">{t("runtimeSetup.filesReady", { ready: status.ready_files, total: status.total_files })}</p>
        : null}
      <p className="muted small">{requirements}</p>
      {!verified ? <p className="muted small">{t("runtimeSetup.stateText." + stateKey)}</p> : null}
      {busy && progress ? (
        <div className="install-progress" role="status" aria-live="polite">
          <div className="install-bar"><span style={{ width: (percent ?? 100) + "%" }} /></div>
          <span className="muted">
            {t("runtimeSetup.phase." + phaseKey)}
            {percent !== null ? " · " + percent + "%" : ""}
            {progress.total ? " · " + formatRuntimeBytes(progress.downloaded) + " / " + formatRuntimeBytes(progress.total) : ""}
          </span>
        </div>
      ) : null}
      {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "runtime.components_error", message: error, component: "runtime", task_stage: "setup" }} /></div> : null}
      {notice ? <div className="notice" role="status">{notice}</div> : null}
      <div className="form-actions">
        {busy ? (
          <button type="button" className="danger" onClick={() => void cancel()} disabled={cancelling}>{cancelling ? t("runtimeSetup.cancelling") : t("runtimeSetup.cancel")}</button>
        ) : (
          <>
            {!verified ? <button type="button" className="primary" onClick={() => void install()}>{installLabel}</button> : null}
            <button type="button" className="secondary" onClick={() => void refresh()}>{t("runtimeSetup.refresh")}</button>
            {status.removable ? <button type="button" className="secondary" onClick={() => void remove()}>{t("runtimeSetup.remove")}</button> : null}
          </>
        )}
      </div>
    </>
  );
}

export function RuntimeSetupCard({ kind }: { kind: RuntimeSetupKind }) {
  const controller = useRuntimeSetup(kind);
  return (
    <article className="component-card runtime-setup-card">
      <RuntimeSetupBody kind={kind} controller={controller} />
    </article>
  );
}

export function RuntimeSetupControls({ kind, controller }: { kind: RuntimeSetupKind; controller: RuntimeSetupController }) {
  if (!controller.status && !controller.busy) return null;
  return (
    <div className="runtime-setup runtime-setup-compact">
      <RuntimeSetupBody kind={kind} controller={controller} />
    </div>
  );
}

