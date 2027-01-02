import { useEffect, useMemo, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Icon } from "./Icon";
import { useI18n, type Translate } from "./i18n";
import { ErrorActions } from "./diagnostics";

export type SystemLoadSample = {
  sampled_at_unix_ms: number;
  cpu_percent: number | null;
  gpu_percent: number | null;
  gpu_status: "available" | "measuring" | "unavailable";
  ram_total_bytes: number | null;
  ram_used_bytes: number | null;
  ram_available_bytes: number | null;
  storage_total_bytes: number | null;
  storage_free_bytes: number | null;
  logical_cores: number;
  uptime_seconds: number;
  ollama_running: boolean;
  ollama_endpoint: string;
  ollama_status: string;
  comfy_endpoint: string | null;
  comfy_status: string;
  comfy_pid: number | null;
  active_generations: number;
  tokens_per_second: number | null;
  last_generation: {
    provider: string;
    model: string;
    mode?: "local" | "cloud";
    output_tokens: number;
    tokens_per_second: number;
    duration_ms: number;
    completed_at_unix_ms: number;
  } | null;
};

type MonitorContext = { sample: SystemLoadSample | null; history: SystemLoadSample[]; t: Translate; localeTag: string };
export type MonitorWidget = {
  id: string;
  titleKey: string;
  descriptionKey: string;
  defaultEnabled: boolean;
  render: (context: MonitorContext) => ReactNode;
};

const STORAGE_KEY = "uaw-monitor-widgets";
const HISTORY_LIMIT = 30;
const POLL_INTERVAL_MS = 2000;

const clampPercent = (value: number | null | undefined) => value == null ? null : Math.max(0, Math.min(100, value));
const usagePercent = (used: number | null, total: number | null) => used == null || !total ? null : clampPercent((used / total) * 100);
const gibibytes = (bytes: number | null, t: Translate) => bytes == null ? t("common.noData") : (bytes / 1073741824).toFixed(1) + " " + t("unit.gib");
const clockText = (unixMs: number, localeTag: string) => new Date(unixMs).toLocaleTimeString(localeTag, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
const serverStatusKey = (status: string) => {
  if (["online", "running"].includes(status)) return "server.running";
  if (status === "starting") return "server.starting";
  if (status === "error") return "server.error";
  if (status === "not_installed") return "server.notInstalled";
  if (status === "stopped") return "server.stopped";
  return "server.offline";
};
function uptimeText(seconds: number, t: Translate) {
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days > 0) return t("time.daysShort", { n: days }) + t("time.hoursShort", { n: hours }).trim();
  if (hours > 0) return t("time.hoursShort", { n: hours }) + t("time.minutesShort", { n: minutes });
  return t("time.minutesShort", { n: minutes });
}

function sparklinePath(values: Array<number | null>, width: number, height: number) {
  const step = values.length > 1 ? width / (values.length - 1) : width;
  let drawing = false;
  let d = "";
  values.forEach((raw, index) => {
    if (raw == null) { drawing = false; return; }
    const x = index * step;
    const y = height - (Math.max(0, Math.min(100, raw)) / 100) * height;
    d += (drawing ? " L " : " M ") + x.toFixed(1) + " " + y.toFixed(1);
    drawing = true;
  });
  return d.trim();
}

function MetricCard({ label, value, hint, percent, icon, ariaLabel }: { label: string; value: string; hint: string; percent: number | null; icon: "cpu" | "memory" | "disk" | "gpu"; ariaLabel: string }) {
  const safe = percent == null ? null : Math.max(0, Math.min(100, percent));
  return (
    <article className="metric-card">
      <div className="metric-head"><span>{label}</span><span className={"metric-icon " + icon}><Icon name="monitor" size={16} /></span></div>
      <div className="metric-value">{value}</div>
      <div className="metric-track" aria-label={ariaLabel}>
        <span style={{ width: safe == null ? "0%" : Math.max(2, safe) + "%" }} />
      </div>
      <p>{hint}</p>
    </article>
  );
}

export const MONITOR_WIDGETS: MonitorWidget[] = [
  {
    id: "metrics",
    titleKey: "monitor.widgetMetrics",
    descriptionKey: "monitor.widgetMetricsDesc",
    defaultEnabled: true,
    render: ({ sample, t }) => {
      const cpu = clampPercent(sample?.cpu_percent);
      const gpu = clampPercent(sample?.gpu_percent);
      const ram = usagePercent(sample?.ram_used_bytes ?? null, sample?.ram_total_bytes ?? null);
      const diskUsed = sample?.storage_total_bytes != null && sample.storage_free_bytes != null ? sample.storage_total_bytes - sample.storage_free_bytes : null;
      const disk = usagePercent(diskUsed, sample?.storage_total_bytes ?? null);
      const cpuValue = cpu == null ? t("monitor.measuring") : Math.round(cpu) + "%";
      const ramValue = ram == null ? t("common.noData") : Math.round(ram) + "%";
      const diskValue = disk == null ? t("common.noData") : Math.round(disk) + "%";
      const gpuValue = gpu == null
        ? sample?.gpu_status === "measuring" ? t("monitor.measuring") : t("common.noData")
        : Math.round(gpu) + "%";
      return (
        <div className="metric-grid">
          <MetricCard label={t("monitor.cpu")} value={cpuValue} hint={t("monitor.logicalThreads", { count: sample?.logical_cores ?? "—" })} percent={cpu} icon="cpu" ariaLabel={t("monitor.cardAria", { label: t("monitor.cpu"), value: cpuValue })} />
          <MetricCard label={t("monitor.ram")} value={ramValue} hint={sample ? t("monitor.ramValueHint", { used: gibibytes(sample.ram_used_bytes, t), total: gibibytes(sample.ram_total_bytes, t) }) : t("monitor.awaitingSample")} percent={ram} icon="memory" ariaLabel={t("monitor.cardAria", { label: t("monitor.ram"), value: ramValue })} />
          <MetricCard label={t("monitor.disk")} value={diskValue} hint={sample ? t("monitor.diskHint", { free: gibibytes(sample.storage_free_bytes, t), total: gibibytes(sample.storage_total_bytes, t) }) : t("monitor.awaitingSample")} percent={disk} icon="disk" ariaLabel={t("monitor.cardAria", { label: t("monitor.disk"), value: diskValue })} />
          <MetricCard label={t("monitor.gpu")} value={gpuValue} hint={sample?.gpu_status === "available" ? t("monitor.gpuHint") : sample?.gpu_status === "measuring" ? t("monitor.awaitingSample") : t("monitor.gpuUnavailable")} percent={gpu} icon="gpu" ariaLabel={t("monitor.cardAria", { label: t("monitor.gpu"), value: gpuValue })} />
        </div>
      );
    },
  },
  {
    id: "chart",
    titleKey: "monitor.widgetChart",
    descriptionKey: "monitor.widgetChartDesc",
    defaultEnabled: true,
    render: ({ history, t }) => {
      const cpuValues = history.map((item) => clampPercent(item.cpu_percent));
      const gpuValues = history.map((item) => clampPercent(item.gpu_percent));
      const ramValues = history.map((item) => usagePercent(item.ram_used_bytes, item.ram_total_bytes));
      const cpuLatest = [...cpuValues].reverse().find((value) => value != null);
      const ramLatest = [...ramValues].reverse().find((value) => value != null);
      const gpuLatest = [...gpuValues].reverse().find((value) => value != null);
      const hasData = cpuValues.some((value) => value != null) || ramValues.some((value) => value != null) || gpuValues.some((value) => value != null);
      return (
        <article className="monitor-card chart-card">
          <div className="monitor-card-head">
            <div><h3>{t("monitor.chartTitle")}</h3><p>{t("monitor.chartSubtitle")}</p></div>
            <div className="chart-legend"><span className="cpu"><i />{t("monitor.legendCpu", { value: cpuLatest == null ? "—" : Math.round(cpuLatest) + "%" })}</span><span className="ram"><i />{t("monitor.legendRam", { value: ramLatest == null ? "—" : Math.round(ramLatest) + "%" })}</span><span className="gpu"><i />{t("monitor.legendGpu", { value: gpuLatest == null ? "—" : Math.round(gpuLatest) + "%" })}</span></div>
          </div>
          {hasData ? (
            <div className="chart-wrap" aria-label={t("monitor.chartAria")}>
              <div className="chart-guides"><span>100%</span><span>50%</span><span>0%</span></div>
              <svg viewBox="0 0 600 140" preserveAspectRatio="none" role="img">
                <line x1="0" y1="0" x2="600" y2="0" /><line x1="0" y1="70" x2="600" y2="70" /><line x1="0" y1="140" x2="600" y2="140" />
                <path className="spark-ram" d={sparklinePath(ramValues, 600, 140)} />
                <path className="spark-gpu" d={sparklinePath(gpuValues, 600, 140)} />
                <path className="spark-cpu" d={sparklinePath(cpuValues, 600, 140)} />
              </svg>
            </div>
          ) : <div className="chart-empty">{t("monitor.collecting")}</div>}
        </article>
      );
    },
  },
  {
    id: "runtime",
    titleKey: "monitor.widgetRuntime",
    descriptionKey: "monitor.widgetRuntimeDesc",
    defaultEnabled: true,
    render: ({ sample, t, localeTag }) => (
      <article className="monitor-card runtime-card">
        <div className="monitor-card-head"><div><h3>{t("monitor.localTitle")}</h3><p>{t("monitor.localSubtitle")}</p></div><span className={"status-pill " + (sample?.ollama_running ? "online" : "")}>{sample?.ollama_running ? t("monitor.ollamaRunning") : t("monitor.ollamaStopped")}</span></div>
        <div className="runtime-grid">
          <div><span>{t("monitor.activeGenerations")}</span><strong>{sample?.active_generations ?? 0}</strong><small>{t("monitor.activeGenerationsHint")}</small></div>
          <div><span>{t("monitor.uptime")}</span><strong>{sample ? uptimeText(sample.uptime_seconds, t) : "—"}</strong><small>{t("monitor.uptimeHint")}</small></div>
          <div><span>{t("monitor.lastSample")}</span><strong>{sample ? clockText(sample.sampled_at_unix_ms, localeTag) : "—"}</strong><small>{t("monitor.lastSampleHint")}</small></div>
        </div>
      </article>
    ),
  },
  {
    id: "servers",
    titleKey: "monitor.widgetServers",
    descriptionKey: "monitor.widgetServersDesc",
    defaultEnabled: true,
    render: ({ sample, t, localeTag }) => {
      const ollamaStatus = sample?.ollama_status ?? (sample?.ollama_running ? "online" : "offline");
      const comfyStatus = sample?.comfy_status ?? "not_installed";
      const last = sample?.last_generation ?? null;
      const speed = last ? `${last.tokens_per_second.toFixed(1)} ${t("monitor.tokensPerSecond")}` : t("common.noData");
      return (
        <article className="monitor-card servers-card">
          <div className="monitor-card-head">
            <div><h3>{t("monitor.serversTitle")}</h3><p>{t("monitor.serversSubtitle")}</p></div>
            <span className="server-speed"><strong>{speed}</strong><small>{t("monitor.lastGenerationSpeed")}</small></span>
          </div>
          <div className="server-grid">
            <section className="server-card">
              <div className="server-card-head"><div><span className="server-kind">LLM</span><h4>Ollama</h4></div><span className={`status-pill ${ollamaStatus === "online" ? "online" : ""}`}>{t(serverStatusKey(ollamaStatus))}</span></div>
              <code>{sample?.ollama_endpoint ?? "http://127.0.0.1:11434"}</code>
              <div className="server-facts">
                <div><span>{t("monitor.activeGenerations")}</span><strong>{sample?.active_generations ?? 0}</strong></div>
                <div><span>{t("monitor.lastModel")}</span><strong title={last?.model}>{last?.model ?? "—"}</strong></div>
                <div><span>{t("monitor.lastRequest")}</span><strong>{last ? clockText(last.completed_at_unix_ms, localeTag) : "—"}</strong></div>
              </div>
              {last ? <p>{t("monitor.generationSummary", { provider: last.provider, tokens: last.output_tokens, ms: last.duration_ms })}</p> : <p>{t("monitor.noGenerationYet")}</p>}
            </section>
            <section className="server-card">
              <div className="server-card-head"><div><span className="server-kind">IMAGE</span><h4>ComfyUI</h4></div><span className={`status-pill ${comfyStatus === "running" ? "online" : ""}`}>{t(serverStatusKey(comfyStatus))}</span></div>
              <code>{sample?.comfy_endpoint ?? t("monitor.endpointNotAssigned")}</code>
              <div className="server-facts">
                <div><span>{t("monitor.processPid")}</span><strong>{sample?.comfy_pid ?? "—"}</strong></div>
                <div><span>{t("monitor.serverMode")}</span><strong>Loopback</strong></div>
                <div><span>{t("monitor.runtimeOwner")}</span><strong>UAW</strong></div>
              </div>
              <p>{t("monitor.comfyHint")}</p>
            </section>
          </div>
        </article>
      );
    },
  },
];

function initialWidgets() {
  try {
    const stored = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null") as string[] | null;
    if (Array.isArray(stored)) return new Set(stored.filter((id) => MONITOR_WIDGETS.some((widget) => widget.id === id)));
  } catch { /* use defaults */ }
  return new Set(MONITOR_WIDGETS.filter((widget) => widget.defaultEnabled).map((widget) => widget.id));
}

export function SystemMonitor() {
  const { t, localeTag } = useI18n();
  const [sample, setSample] = useState<SystemLoadSample | null>(null);
  const [history, setHistory] = useState<SystemLoadSample[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [configOpen, setConfigOpen] = useState(false);
  const [enabled, setEnabled] = useState<Set<string>>(initialWidgets);

  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    const collect = async () => {
      try {
        const next = await invoke<SystemLoadSample>("p5_system_load");
        if (cancelled) return;
        setSample(next);
        setHistory((current) => [...current, next].slice(-HISTORY_LIMIT));
        setError(null);
      } catch (reason) {
        if (!cancelled) setError(String(reason));
      }
    };
    const tick = async () => {
      if (cancelled) return;
      if (!document.hidden) await collect();
      if (!cancelled) timer = window.setTimeout(() => void tick(), POLL_INTERVAL_MS);
    };
    const onVisibility = () => {
      if (cancelled || document.hidden) return;
      if (timer !== undefined) window.clearTimeout(timer);
      void tick();
    };
    void tick();
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, []);

  useEffect(() => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify([...enabled]));
  }, [enabled]);

  const activeWidgets = useMemo(() => MONITOR_WIDGETS.filter((widget) => enabled.has(widget.id)), [enabled]);
  const toggle = (id: string) => setEnabled((current) => {
    const next = new Set(current);
    if (next.has(id)) next.delete(id); else next.add(id);
    return next;
  });

  return (
    <div className="page-scroll monitor-page">
      <div className="section-heading monitor-heading">
        <p>{t("monitor.subtitle")}</p>
        <button className="secondary" onClick={() => setConfigOpen((open) => !open)}>{t("monitor.configure")}</button>
      </div>
      {configOpen ? (
        <div className="monitor-config">
          <div><strong>{t("monitor.configTitle")}</strong><p>{t("monitor.configText")}</p></div>
          <div className="monitor-config-list">
            {MONITOR_WIDGETS.map((widget) => (
              <label key={widget.id} className="monitor-toggle">
                <input type="checkbox" checked={enabled.has(widget.id)} onChange={() => toggle(widget.id)} />
                <span><strong>{t(widget.titleKey)}</strong><small>{t(widget.descriptionKey)}</small></span>
              </label>
            ))}
          </div>
        </div>
      ) : null}
      {error ? <div className="alert error monitor-alert"><strong>{t("monitor.unavailableTitle")}</strong><span>{error}</span><ErrorActions seed={{ code: "monitor.unavailable", message: error, component: "system-monitor", task_stage: "monitor" }} /></div> : null}
      {activeWidgets.length ? <div className="monitor-widgets">
        {activeWidgets.map((widget) => (
          <section className="monitor-widget" key={widget.id} data-widget={widget.id}>{widget.render({ sample, history, t, localeTag })}</section>
        ))}
      </div> : <div className="panel monitor-empty"><h3>{t("monitor.emptyTitle")}</h3><p>{t("monitor.emptyText")}</p></div>}
      <p className="monitor-footnote">{t("monitor.footnote")}</p>
    </div>
  );
}
