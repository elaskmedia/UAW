import { useEffect, useId, useRef, useState } from "react";
import { useI18n } from "./i18n";

const STYLE_VALUES = {
  precise: 0.2,
  balanced: 0.7,
  creative: 1.2,
} as const;

type StyleKey = keyof typeof STYLE_VALUES | "custom";

const normalize = (value: number) => Math.round(Math.max(0, Math.min(2, value)) * 10) / 10;

function styleKey(value: number): StyleKey {
  if (value <= 0.4) return "precise";
  if (value <= 0.95) return "balanced";
  if (Math.abs(value - STYLE_VALUES.creative) < 0.05) return "creative";
  return "custom";
}

type ResponseStyleControlProps = {
  value: number;
  advanced: boolean;
  disabled?: boolean;
  onChange: (value: number) => Promise<boolean> | void;
  onOpenHelp: () => void;
};

export function ResponseStyleControl({
  value,
  advanced,
  disabled = false,
  onChange,
  onOpenHelp,
}: ResponseStyleControlProps) {
  const { t } = useI18n();
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const valueRef = useRef(normalize(value));
  const lastCommitted = useRef(normalize(value));
  const draftRef = useRef(normalize(value));
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState(normalize(value));
  const [saving, setSaving] = useState(false);
  const popoverId = useId();
  const numeric = normalize(value);
  const activeKey = styleKey(numeric);
  const locked = disabled || saving;

  useEffect(() => {
    const next = normalize(value);
    valueRef.current = next;
    setDraft(next);
    draftRef.current = next;
    lastCommitted.current = next;
  }, [value]);

  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: PointerEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      triggerRef.current?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeOnEscape);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape);
    };
  }, [open]);

  const updateDraft = (next: number) => {
    const normalized = normalize(next);
    setDraft(normalized);
    draftRef.current = normalized;
  };

  const commit = async (next = draftRef.current) => {
    const normalized = normalize(next);
    if (locked || lastCommitted.current === normalized) return;
    lastCommitted.current = normalized;
    setSaving(true);
    try {
      const saved = await onChange(normalized);
      if (saved === false) {
        const previous = valueRef.current;
        lastCommitted.current = previous;
        draftRef.current = previous;
        setDraft(previous);
      }
    } catch {
      const previous = valueRef.current;
      lastCommitted.current = previous;
      draftRef.current = previous;
      setDraft(previous);
    } finally {
      setSaving(false);
    }
  };

  const choosePreset = (next: number) => {
    const normalized = normalize(next);
    updateDraft(normalized);
    void commit(normalized);
  };

  const styleLabel = activeKey === "custom"
    ? t("chat.styleCustom")
    : t(`chat.style${activeKey[0].toUpperCase()}${activeKey.slice(1)}`);

  return (
    <div ref={rootRef} className={`response-style ${open ? "open" : ""}`.trim()}>
      <button
        ref={triggerRef}
        type="button"
        className="response-style-trigger"
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? popoverId : undefined}
        aria-label={`${t("chat.style")}: ${styleLabel}`}
        title={t("chat.styleShortHint")}
        disabled={locked}
        onClick={() => setOpen((current) => !current)}
      >
        <span className={`response-style-dot ${activeKey}`} aria-hidden="true" />
        <span>{t("chat.style")}</span>
        <strong>{styleLabel}</strong>
      </button>
      {open ? (
        <div id={popoverId} className="response-style-popover origin-popover" role="dialog" aria-label={t("chat.styleTitle")}>
          <div className="response-style-heading">
            <div>
              <strong>{t("chat.styleTitle")}</strong>
              <p>{t("chat.styleIntro")}</p>
            </div>
            <button type="button" className="icon-button" aria-label={t("common.close")} onClick={() => { setOpen(false); triggerRef.current?.focus(); }}>×</button>
          </div>

          <div className="response-style-presets" role="group" aria-label={t("chat.style")}>
            {(Object.keys(STYLE_VALUES) as Array<keyof typeof STYLE_VALUES>).map((key) => (
              <button
                key={key}
                type="button"
                className={activeKey === key ? "selected" : ""}
                aria-pressed={activeKey === key}
                disabled={locked}
                onClick={() => choosePreset(STYLE_VALUES[key])}
              >
                <span className={`response-style-dot ${key}`} aria-hidden="true" />
                <span>
                  <strong>{t(`chat.style${key[0].toUpperCase()}${key.slice(1)}`)}</strong>
                  <small>{t(`chat.style${key[0].toUpperCase()}${key.slice(1)}Hint`)}</small>
                </span>
              </button>
            ))}
          </div>

          {advanced ? (
            <label className={`response-style-fine ${locked ? "locked" : ""}`.trim()}>
              <span>{t("chat.styleTemperature")}<output>{draft.toFixed(1)}</output></span>
              <input
                type="range"
                min="0"
                max="2"
                step="0.1"
                value={draft}
                disabled={locked}
                aria-valuetext={`${draft.toFixed(1)} — ${styleLabel}`}
                onChange={(event) => updateDraft(Number(event.target.value))}
                onPointerUp={() => void commit()}
                onPointerCancel={() => void commit()}
                onKeyUp={() => void commit()}
                onBlur={() => void commit()}
              />
              <span className="response-style-scale" aria-hidden="true"><span>{t("chat.stylePrecise")}</span><span>{t("chat.styleCreative")}</span></span>
            </label>
          ) : null}

          <div className="response-style-help">
            <strong>{t("chat.styleHelpTitle")}</strong>
            <p>{t("chat.styleHelp")}</p>
          </div>
          <button type="button" className="link-button" onClick={() => { setOpen(false); onOpenHelp(); }}>{t("chat.styleLearnMore")}</button>
        </div>
      ) : null}
    </div>
  );
}
