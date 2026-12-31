import { useEffect, useRef, useState } from "react";
import { useI18n, type Translate } from "./i18n";

export type DownloadRateSample = {
  downloaded?: number | null;
  total?: number | null;
};

type DownloadRate = {
  bytesPerSecond: number | null;
  etaSeconds: number | null;
};

const EMPTY_RATE: DownloadRate = { bytesPerSecond: null, etaSeconds: null };

export function useDownloadRate(
  progress: DownloadRateSample | null | undefined,
  active: boolean,
  resetKey?: string | number,
): DownloadRate {
  const [rate, setRate] = useState<DownloadRate>(EMPTY_RATE);
  const tracker = useRef<{ key: string; at: number; downloaded: number; speed: number | null } | null>(null);
  const downloaded = progress?.downloaded;
  const total = progress?.total;
  const key = resetKey === undefined ? "download" : String(resetKey);

  useEffect(() => {
    if (!active || downloaded == null || !Number.isFinite(downloaded)) {
      tracker.current = null;
      setRate(EMPTY_RATE);
      return;
    }
    const now = performance.now();
    const previous = tracker.current;
    if (!previous || previous.key !== key || downloaded < previous.downloaded) {
      tracker.current = { key, at: now, downloaded, speed: null };
      setRate(EMPTY_RATE);
      return;
    }
    const elapsedMs = now - previous.at;
    const delta = downloaded - previous.downloaded;
    if (elapsedMs < 350 || delta <= 0) return;
    const instant = (delta * 1000) / elapsedMs;
    const speed = previous.speed === null ? instant : previous.speed * 0.6 + instant * 0.4;
    const etaSeconds = typeof total === "number" && total > downloaded && speed > 0
      ? (total - downloaded) / speed
      : null;
    tracker.current = { key, at: now, downloaded, speed };
    setRate({ bytesPerSecond: speed, etaSeconds });
  }, [active, downloaded, total, key]);

  return rate;
}

function formatRate(bytesPerSecond: number, t: Translate, localeTag: string): string {
  const units = [t("unit.bytes"), t("unit.kb"), t("unit.mb"), t("unit.gb")];
  let value = bytesPerSecond;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index += 1;
  }
  const fractionDigits = index === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : 2;
  const numeric = new Intl.NumberFormat(localeTag, { maximumFractionDigits: fractionDigits }).format(value);
  return t("download.speedValue", { value: numeric, unit: units[index] });
}

function formatDuration(seconds: number): string {
  const whole = Math.max(1, Math.ceil(seconds));
  const hours = Math.floor(whole / 3600);
  const minutes = Math.floor((whole % 3600) / 60);
  const remainder = whole % 60;
  if (hours > 0) return `${hours}:${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`;
  return `${minutes}:${String(remainder).padStart(2, "0")}`;
}

export function DownloadRateLabel({
  progress,
  active,
  resetKey,
}: {
  progress: DownloadRateSample | null | undefined;
  active: boolean;
  resetKey?: string | number;
}) {
  const { t, localeTag } = useI18n();
  const rate = useDownloadRate(progress, active, resetKey);
  if (!active || !rate.bytesPerSecond || rate.bytesPerSecond <= 0) return null;
  const speed = formatRate(rate.bytesPerSecond, t, localeTag);
  const remaining = rate.etaSeconds !== null && Number.isFinite(rate.etaSeconds)
    ? ` · ${t("download.remaining", { time: formatDuration(rate.etaSeconds) })}`
    : "";
  return <span className="download-rate" aria-live="off">{t("download.speed", { speed })}{remaining}</span>;
}
