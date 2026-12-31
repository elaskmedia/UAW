import { useRef } from "react";
import { useI18n } from "./i18n";
import { useDialogFocus } from "./useDialogFocus";

const HELP_STEPS = [
  { title: "help.connectTitle", text: "help.connectText" },
  { title: "help.chatTitle", text: "help.chatText" },
  { title: "help.workTitle", text: "help.workText" },
];

const LIMIT_SECTIONS = [
  "help.limits.documents",
  "help.limits.backups",
  "help.limits.tools",
  "help.limits.automation",
  "help.limits.security",
  "help.limits.localization",
];

export function HelpGuide({ onClose }: { onClose: () => void }) {
  const { t } = useI18n();
  const dialogRef = useRef<HTMLDivElement>(null);
  useDialogFocus(true, onClose, dialogRef);

  return (
    <div className="modal-backdrop glass-scrim" role="presentation" onClick={onClose}>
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
        <section className="help-limits" aria-labelledby="help-limits-title">
          <strong id="help-limits-title">{t("help.limits.title")}</strong>
          <p>{t("help.limits.intro")}</p>
          <ul>
            {LIMIT_SECTIONS.map((key) => <li key={key}>{t(key)}</li>)}
          </ul>
        </section>
        <button type="button" className="primary" onClick={onClose}>{t("help.gotIt")}</button>
      </div>
    </div>
  );
}
