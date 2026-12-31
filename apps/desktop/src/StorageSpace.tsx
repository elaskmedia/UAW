import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n, type Translate } from "./i18n";

export type DiskSpaceInfo = {
  path: string;
  available_bytes: number | null;
  total_bytes: number | null;
};

export type StorageSpaceView = {
  data_root: string;
  program_dir: string;
  data_disk: DiskSpaceInfo;
  program_disk: DiskSpaceInfo;
  checked_at_unix_ms: number;
};

function formatBytes(bytes: number, t: Translate, localeTag: string): string {
  const gib = 1024 ** 3;
  const mib = 1024 ** 2;
  const kib = 1024;
  const value = bytes >= gib ? bytes / gib : bytes >= mib ? bytes / mib : bytes >= kib ? bytes / kib : bytes;
  const unit = bytes >= gib ? t("unit.gb") : bytes >= mib ? t("unit.mb") : bytes >= kib ? t("unit.kb") : t("unit.bytes");
  const digits = bytes >= mib ? 1 : 0;
  return `${new Intl.NumberFormat(localeTag, { maximumFractionDigits: digits, minimumFractionDigits: digits }).format(value)} ${unit}`;
}

function diskSummary(info: DiskSpaceInfo, t: Translate, localeTag: string): string {
  if (info.available_bytes == null) return t("storage.space.unavailable");
  const free = formatBytes(info.available_bytes, t, localeTag);
  if (info.total_bytes == null) return free;
  return t("storage.space.freeOfTotal", { free, total: formatBytes(info.total_bytes, t, localeTag) });
}

export function useStorageSpace(refreshKey?: string, intervalMs = 10000): StorageSpaceView | null {
  const [space, setSpace] = useState<StorageSpaceView | null>(null);

  useEffect(() => {
    let disposed = false;
    const load = () => {
      void invoke<StorageSpaceView>("storage_space_view")
        .then((value) => { if (!disposed) setSpace(value); })
        .catch(() => undefined);
    };
    load();
    const timer = window.setInterval(() => { if (!document.hidden) load(); }, intervalMs);
    const onVisible = () => { if (!document.hidden) load(); };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      disposed = true;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refreshKey, intervalMs]);

  return space;
}

export function StorageSpaceSummary({ compact = false, refreshKey }: { compact?: boolean; refreshKey?: string }) {
  const { t, localeTag } = useI18n();
  const space = useStorageSpace(refreshKey);
  if (!space) return null;
  const sameRoot = space.data_root.replace(/[\\/]+$/, "").toLowerCase() === space.program_dir.replace(/[\\/]+$/, "").toLowerCase();
  const dataLine = diskSummary(space.data_disk, t, localeTag);
  const programLine = diskSummary(space.program_disk, t, localeTag);
  return (
    <div className={`storage-space${compact ? " compact" : ""}`} data-storage-space="summary">
      {sameRoot ? (
        <span><span>{t("storage.space.sharedDisk")}</span><strong>{dataLine}</strong></span>
      ) : (
        <>
          <span><span>{t("storage.space.dataDisk")}</span><strong>{dataLine}</strong></span>
          <span><span>{t("storage.space.programDisk")}</span><strong>{programLine}</strong></span>
        </>
      )}
    </div>
  );
}
