import { useEffect, useRef } from "react";
import { useI18n } from "./i18n";

const HELP_STEPS = [
  { title: "help.connectTitle", text: "help.connectText" },
  { title: "help.chatTitle", text: "help.chatText" },
  { title: "help.workTitle", text: "help.workText" },
];

export function HelpGuide({ onClose }: { onClose: () => void }) {
  const { t } = useI18n();
  const dialogRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    dialogRef.current?.focus();
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") onCloseRef.current();
    };
    document.addEventListener("keydown", closeOnEscape);
    return () => document.removeEventListener("keydown", closeOnEscape);
  }, []);

  return (
    <div className="modal-backdrop" role="presentation" onClick={onClose}>
      <div
        ref={dialogRef}
        className="modal help-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="help-title"
        tabIndex={-1}
        onClick={(event) => event.stopPropagation()}
      >
        <button type="button" className="icon-button modal-close" aria-label={t("common.close")} onClick={onClose}>×</button>
        <h2 id="help-title">{t("help.title")}</h2>
        <p className="help-lead">{t("help.intro")}</p>

        <ol className="help-steps">
          {HELP_STEPS.map((step, index) => (
            <li key={step.title}>
              <span aria-hidden="true">{index + 1}</span>
              <div><strong>{t(step.title)}</strong><p>{t(step.text)}</p></div>
            </li>
          ))}
        </ol>

        <div className="help-sections">
          <section>
            <strong>{t("help.styleTitle")}</strong>
            <p>{t("help.styleText")}</p>
          </section>
          <section>
            <strong>{t("help.permissionsTitle")}</strong>
            <p>{t("help.permissionsText")}</p>
          </section>
          <section>
            <strong>{t("help.privacyTitle")}</strong>
            <p>{t("help.privacyText")}</p>
          </section>
        </div>
        <button type="button" className="primary" onClick={onClose}>{t("help.gotIt")}</button>
      </div>
    </div>
  );
}
