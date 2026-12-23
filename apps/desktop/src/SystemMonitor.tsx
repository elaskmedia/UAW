import { useEffect, useMemo, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Icon } from "./Icon";

export type SystemLoadSample = {
  sampled_at_unix_ms: number;
  cpu_percent: number | null;
  ram_total_bytes: number | null;
  ram_used_bytes: number | null;
  ram_available_bytes: number | null;
  storage_total_bytes: number | null;
  storage_free_bytes: number | null;
  logical_cores: number;
  uptime_seconds: number;
  ollama_running: boolean;
  active_generations: number;
};

type MonitorContext = { sample: SystemLoadSample | null; history: SystemLoadSample[] };
export type MonitorWidget = {
  id: string;
  title: string;
  description: string;
  defaultEnabled: boolean;
  render: (context: MonitorContext) => ReactNode;
};

const STORAGE_KEY = "uaw-monitor-widgets";
const HISTORY_LIMIT = 30;
const POLL_INTERVAL_MS = 2000;

const clampPercent = (value: number | null | undefined) => value == null ? null : Math.max(0, Math.min(100, value));
const usagePercent = (used: number | null, total: number | null) => used == null || !total ? null : clampPercent((used / total) * 100);
const gibibytes = (bytes: number | null) => bytes == null ? "нет данных" : (bytes / 1073741824).toFixed(1) + " ГиБ";
const clockText = (unixMs: number) => new Date(unixMs).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
function uptimeText(seconds: number) {
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days > 0) return days + " д " + hours + " ч";
  if (hours > 0) return hours + " ч " + minutes + " мин";
  return minutes + " мин";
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

function MetricCard({ label, value, hint, percent, icon }: { label: string; value: string; hint: string; percent: number | null; icon: "cpu" | "memory" | "disk" }) {
  const safe = percent == null ? null : Math.max(0, Math.min(100, percent));
  return (
    <article className="metric-card">
      <div className="metric-head"><span>{label}</span><span className={"metric-icon " + icon}><Icon name="monitor" size={16} /></span></div>
      <div className="metric-value">{value}</div>
      <div className="metric-track" aria-label={label + ": " + (safe == null ? "нет данных" : Math.round(safe) + "%")}>
        <span style={{ width: safe == null ? "0%" : Math.max(2, safe) + "%" }} />
      </div>
      <p>{hint}</p>
    </article>
  );
}

export const MONITOR_WIDGETS: MonitorWidget[] = [
  {
    id: "metrics",
    title: "Основные показатели",
    description: "Карточки процессора, оперативной памяти и накопителя",
    defaultEnabled: true,
    render: ({ sample }) => {
      const cpu = clampPercent(sample?.cpu_percent);
      const ram = usagePercent(sample?.ram_used_bytes ?? null, sample?.ram_total_bytes ?? null);
      const diskUsed = sample?.storage_total_bytes != null && sample.storage_free_bytes != null ? sample.storage_total_bytes - sample.storage_free_bytes : null;
      const disk = usagePercent(diskUsed, sample?.storage_total_bytes ?? null);
      return (
        <div className="metric-grid">
          <MetricCard label="Процессор" value={cpu == null ? "Измеряем…" : Math.round(cpu) + "%"} hint={(sample?.logical_cores ?? "—") + " логических потоков"} percent={cpu} icon="cpu" />
          <MetricCard label="Оперативная память" value={ram == null ? "Нет данных" : Math.round(ram) + "%"} hint={sample ? "Занято " + gibibytes(sample.ram_used_bytes) + " из " + gibibytes(sample.ram_total_bytes) : "Ожидаем первый замер"} percent={ram} icon="memory" />
          <MetricCard label="Накопитель UAW" value={disk == null ? "Нет данных" : Math.round(disk) + "%"} hint={sample ? "Свободно " + gibibytes(sample.storage_free_bytes) + " из " + gibibytes(sample.storage_total_bytes) : "Ожидаем первый замер"} percent={disk} icon="disk" />
        </div>
      );
    },
  },
  {
    id: "chart",
    title: "Динамика за минуту",
    description: "График нагрузки процессора и занятой оперативной памяти",
    defaultEnabled: true,
    render: ({ history }) => {
      const cpuValues = history.map((item) => clampPercent(item.cpu_percent));
      const ramValues = history.map((item) => usagePercent(item.ram_used_bytes, item.ram_total_bytes));
      const cpuLatest = [...cpuValues].reverse().find((value) => value != null);
      const ramLatest = [...ramValues].reverse().find((value) => value != null);
      const hasData = cpuValues.some((value) => value != null) || ramValues.some((value) => value != null);
      return (
        <article className="monitor-card chart-card">
          <div className="monitor-card-head">
            <div><h3>Динамика за минуту</h3><p>Локальные измерения каждые 2 секунды</p></div>
            <div className="chart-legend"><span className="cpu"><i />CPU {cpuLatest == null ? "—" : Math.round(cpuLatest) + "%"}</span><span className="ram"><i />RAM {ramLatest == null ? "—" : Math.round(ramLatest) + "%"}</span></div>
          </div>
          {hasData ? (
            <div className="chart-wrap" aria-label="График нагрузки процессора и памяти">
              <div className="chart-guides"><span>100%</span><span>50%</span><span>0%</span></div>
              <svg viewBox="0 0 600 140" preserveAspectRatio="none" role="img">
                <line x1="0" y1="0" x2="600" y2="0" /><line x1="0" y1="70" x2="600" y2="70" /><line x1="0" y1="140" x2="600" y2="140" />
                <path className="spark-ram" d={sparklinePath(ramValues, 600, 140)} />
                <path className="spark-cpu" d={sparklinePath(cpuValues, 600, 140)} />
              </svg>
            </div>
          ) : <div className="chart-empty">Собираем первые показатели…</div>}
        </article>
      );
    },
  },
  {
    id: "runtime",
    title: "Локальный режим",
    description: "Ollama, активные генерации и время работы компьютера",
    defaultEnabled: true,
    render: ({ sample }) => (
      <article className="monitor-card runtime-card">
        <div className="monitor-card-head"><div><h3>Локальный режим</h3><p>Состояние среды без обращения к облаку</p></div><span className={"status-pill " + (sample?.ollama_running ? "online" : "")}>{sample?.ollama_running ? "Ollama работает" : "Ollama не запущена"}</span></div>
        <div className="runtime-grid">
          <div><span>Активные генерации</span><strong>{sample?.active_generations ?? 0}</strong><small>Диалоги, которые сейчас отвечают</small></div>
          <div><span>Время работы</span><strong>{sample ? uptimeText(sample.uptime_seconds) : "—"}</strong><small>С момента включения компьютера</small></div>
          <div><span>Последний замер</span><strong>{sample ? clockText(sample.sampled_at_unix_ms) : "—"}</strong><small>Данные остаются на этом устройстве</small></div>
        </div>
      </article>
    ),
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
    void collect();
    timer = window.setInterval(() => void collect(), POLL_INTERVAL_MS);
    return () => { cancelled = true; if (timer !== undefined) window.clearInterval(timer); };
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
        <p>Показатели обновляются локально каждые 2 секунды. Вкладку можно расширять новыми карточками через общий реестр виджетов.</p>
        <button className="secondary" onClick={() => setConfigOpen((open) => !open)}>Настроить виджеты</button>
      </div>
      {configOpen ? (
        <div className="monitor-config">
          <div><strong>Видимость разделов</strong><p>Скрытые разделы продолжат учитываться в замерах, но не будут занимать экран.</p></div>
          <div className="monitor-config-list">
            {MONITOR_WIDGETS.map((widget) => (
              <label key={widget.id} className="monitor-toggle">
                <input type="checkbox" checked={enabled.has(widget.id)} onChange={() => toggle(widget.id)} />
                <span><strong>{widget.title}</strong><small>{widget.description}</small></span>
              </label>
            ))}
          </div>
        </div>
      ) : null}
      {error ? <div className="alert error monitor-alert"><strong>Мониторинг недоступен</strong><span>{error}</span></div> : null}
      {activeWidgets.length ? <div className="monitor-widgets">
        {activeWidgets.map((widget) => (
          <section className="monitor-widget" key={widget.id} data-widget={widget.id}>{widget.render({ sample, history })}</section>
        ))}
      </div> : <div className="panel monitor-empty"><h3>Все разделы скрыты</h3><p>Откройте «Настроить виджеты» и включите нужные карточки.</p></div>}
      <p className="monitor-footnote">CPU рассчитывается по разнице системных счётчиков Windows. Память и свободное место читаются напрямую. Нагрузка GPU появится отдельным расширением, когда будет доступен надёжный локальный источник для всех видеокарт.</p>
    </div>
  );
}

