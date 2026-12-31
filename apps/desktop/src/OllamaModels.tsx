import { useI18n } from "./i18n";
import { LocalModelsPanel, useLocalModels } from "./LocalModels";
import { DownloadRateLabel } from "./DownloadMetrics";
import { StorageSpaceSummary } from "./StorageSpace";

export type OllamaModelEntry = {
  id: string;
  display_name: string;
  parameters: string;
  size_bytes: number;
  min_ram_bytes: number;
  recommended_vram_bytes: number;
  source_url: string;
  recommended: boolean;
  installed: boolean;
  custom?: boolean;
  path?: string | null;
  sha256?: string | null;
};

export type OllamaModelCatalog = {
  recommended_id: string;
  ollama_running: boolean;
  installed_models: string[];
  entries: OllamaModelEntry[];
};

export type OllamaModelPullProgress = {
  model: string;
  phase: string;
  completed_bytes: number | null;
  total_bytes: number | null;
  percent: number | null;
  done: boolean;
};

type InstallProgress = {
  downloaded: number;
  total: number | null;
  message: string;
};

type Props = {
  catalog: OllamaModelCatalog | null;
  selectedId: string | null;
  progress: Record<string, OllamaModelPullProgress>;
  busyModel: string | null;
  startingOllama: boolean;
  installMissing?: boolean;
  installingOllama?: boolean;
  installProgress?: InstallProgress | null;
  compact?: boolean;
  onSelect: (id: string) => void;
  onStartOllama: () => void;
  onInstallOllama?: () => void;
  onPull: (entry: OllamaModelEntry) => void;
  onCancel: (model: string) => void;
  onUse: (model: string) => void;
  onModelsChanged?: () => void;
};

export function OllamaModels({
  catalog,
  selectedId,
  progress,
  busyModel,
  startingOllama,
  installMissing = false,
  installingOllama = false,
  installProgress = null,
  compact = false,
  onSelect,
  onStartOllama,
  onInstallOllama,
  onPull,
  onCancel,
  onUse,
  onModelsChanged,
}: Props) {
  const { t } = useI18n();
  const localModels = useLocalModels("text", onModelsChanged);
  const rootClass = compact ? "model-setup compact" : "model-setup model-panel";
  const sizeLabel = (bytes: number) => bytes >= 1073741824
    ? `${(bytes / 1073741824).toFixed(1)} ${t("unit.gb")}`
    : `${Math.round(bytes / 1048576)} ${t("unit.mb")}`;
  const ramLabel = (bytes: number) => `${Math.round(bytes / 1073741824)} ${t("unit.gib")}`;

  if (!catalog) {
    return <section className={rootClass}><p className="model-loading">{t("models.loading")}</p></section>;
  }

  if (!catalog.ollama_running) {
    return (
      <section className={rootClass}>
        {!compact ? <div className="model-heading"><h2>{t("models.title")}</h2><p>{t("models.subtitle")}</p></div> : null}
        <p className="model-offline">{t("models.ollamaStopped")}</p>
        <button className="primary wide" onClick={onStartOllama} disabled={startingOllama}>
          {startingOllama ? t("welcome.checkingOllama") : t("welcome.connectOllama")}
        </button>
        {installMissing && onInstallOllama ? (
          <button className="secondary wide" onClick={onInstallOllama} disabled={installingOllama}>
            {installingOllama ? t("welcome.downloadingOllama") : t("welcome.installOllama")}
          </button>
        ) : null}
        {installingOllama && installProgress ? (
          <div className="install-progress">
            <div className="install-bar"><span style={{ width: installProgress.total ? `${Math.min(100, Math.round((installProgress.downloaded / installProgress.total) * 100))}%` : "100%" }} /></div>
            <span className="muted">{installProgress.message}{installProgress.total ? ` · ${Math.min(100, Math.round((installProgress.downloaded / installProgress.total) * 100))}%` : ""}</span>
          </div>
        ) : null}
        <LocalModelsPanel kind="text" controller={localModels} allowImport compact />
      </section>
    );
  }

  const selected = catalog.entries.find((entry) => entry.id === selectedId)
    ?? catalog.entries.find((entry) => entry.id === catalog.recommended_id)
    ?? catalog.entries[0];
  if (!selected) return null;

  const current = progress[selected.id];
  const pulling = busyModel === selected.id || (current !== undefined && !current.done);
  const percent = Math.max(0, Math.min(100, Math.round(current?.percent ?? 0)));
  const phase = current?.done
    ? "ready"
    : current?.phase && ["preparing", "downloading", "verifying", "finalizing"].includes(current.phase)
      ? current.phase
      : "preparing";
  const progressDetail = current?.completed_bytes != null
    ? `${sizeLabel(current.completed_bytes)} / ${sizeLabel(current.total_bytes ?? selected.size_bytes)}`
    : "";

  return (
    <section className={rootClass} aria-label={t("models.title")}>
      {!compact ? <div className="model-heading"><h2>{t("models.title")}</h2><p>{t("models.subtitle")}</p></div> : null}

      <div className="model-choice">
        <div className="model-choice-head">
          <div>
            <div className="model-name-row">
              <strong>{selected.display_name}</strong>
              {selected.custom ? <span className="model-badge installed">{t("models.custom")}</span> : null}
              {selected.recommended ? <span className="model-badge recommended">{t("models.recommended")}</span> : null}
              {selected.installed ? <span className="model-badge installed">{t("models.installed")}</span> : null}
            </div>
            <span className="model-meta">
              {selected.custom ? (
                <>{t("models.downloadSize", { size: sizeLabel(selected.size_bytes) })}<i aria-hidden="true">·</i>{t("models.custom")}</>
              ) : (
                <>{t("models.downloadSize", { size: sizeLabel(selected.size_bytes) })}<i aria-hidden="true">·</i>{t("models.requirements", { ram: ramLabel(selected.min_ram_bytes) })}</>
              )}
            </span>
            {selected.custom && selected.path ? <span className="model-meta local-model-path"><code title={selected.path}>{selected.path}</code></span> : null}
          </div>
          <span className="model-parameters">{selected.parameters}</span>
        </div>

        <StorageSpaceSummary compact={compact} />
        {pulling ? (
          <div className="model-progress" role="status" aria-live="polite">
            <div className="model-progress-label"><span>{t(`models.${phase}`)}</span><strong>{percent}%</strong></div>
            <div className="install-bar"><span style={{ width: `${percent}%` }} /></div>
            {progressDetail ? <small>{progressDetail}</small> : null}
            <DownloadRateLabel progress={{ downloaded: current?.completed_bytes, total: current?.total_bytes ?? selected.size_bytes }} active={phase === "downloading"} resetKey={selected.id} />
          </div>
        ) : null}

        {selected.installed ? (
          <button className="primary wide" onClick={() => onUse(selected.id)} disabled={busyModel !== null}>
            {t("models.use")}
          </button>
        ) : pulling ? (
          <button className="secondary wide" onClick={() => onCancel(selected.id)}>
            {t("models.cancel")}
          </button>
        ) : (
          <button className="primary wide" onClick={() => onPull(selected)} disabled={busyModel !== null}>
            {t("models.downloadAndStart")}
          </button>
        )}

        <details className="model-picker">
          <summary>{t("models.other")}</summary>
          <div className="model-options">
            {catalog.entries.map((entry) => (
              <button
                key={entry.id}
                type="button"
                className={entry.id === selected.id ? "model-option active" : "model-option"}
                aria-pressed={entry.id === selected.id}
                onClick={() => onSelect(entry.id)}
              >
                <span>
                  <strong>{entry.display_name}</strong>
                  {entry.custom ? <em>{t("models.custom")}</em> : null}
                  {entry.recommended ? <em>{t("models.recommended")}</em> : null}
                  {entry.installed ? <em>{t("models.installed")}</em> : null}
                </span>
                <small>{entry.custom ? `${sizeLabel(entry.size_bytes)} · ${entry.path ?? ""}` : `${sizeLabel(entry.size_bytes)} · ${t("models.requirements", { ram: ramLabel(entry.min_ram_bytes) })}`}</small>
              </button>
            ))}
          </div>
        </details>
      </div>

      <p className="model-hint">{t("models.offlineHint")}</p>
      <LocalModelsPanel kind="text" controller={localModels} allowImport compact />
    </section>
  );
}
