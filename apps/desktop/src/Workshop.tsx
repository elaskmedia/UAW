import { useEffect, useState, type KeyboardEvent } from "react";
import { Icon, type IconName } from "./Icon";
import { useI18n } from "./i18n";
import { ImageTool } from "./ImageTool";
import { MusicStudio } from "./MusicStudio";
import { VideoStudio } from "./VideoStudio";

export type WorkshopTool = "image" | "video" | "sound" | "music";

type WorkshopProps = {
  seasonal?: boolean;
  onOpenSetup?: () => void;
};

const TOOLS: Array<{ id: WorkshopTool; icon: IconName; labelKey: string }> = [
  { id: "image", icon: "image", labelKey: "workshop.tool.image" },
  { id: "video", icon: "video", labelKey: "workshop.tool.video" },
  { id: "sound", icon: "audio", labelKey: "workshop.tool.sound" },
  { id: "music", icon: "music", labelKey: "workshop.tool.music" },
];

const STORAGE_KEY = "uaw-workshop-tool";

function initialTool(): WorkshopTool {
  const saved = localStorage.getItem(STORAGE_KEY);
  return TOOLS.some((tool) => tool.id === saved) ? saved as WorkshopTool : "image";
}

export function Workshop({ seasonal = false, onOpenSetup }: WorkshopProps) {
  const { t } = useI18n();
  const [tool, setTool] = useState<WorkshopTool>(initialTool);

  useEffect(() => {
    localStorage.setItem(STORAGE_KEY, tool);
  }, [tool]);

  function onTabKeyDown(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const nextIndex = event.key === "Home"
      ? 0
      : event.key === "End"
        ? TOOLS.length - 1
        : (index + (event.key === "ArrowRight" ? 1 : -1) + TOOLS.length) % TOOLS.length;
    const next = TOOLS[nextIndex].id;
    setTool(next);
    window.requestAnimationFrame(() => document.getElementById("workshop-tab-" + next)?.focus());
  }

  return (
    <section className="workshop" data-tool={tool}>
      {seasonal ? (
        <div className="workshop-snow" aria-hidden="true">
          {Array.from({ length: 9 }, (_, index) => <i key={index} />)}
        </div>
      ) : null}
      <header className="workshop-head">
        <div>
          <h2>{t("workshop.title")}</h2>
          <p>{t("workshop.subtitle")}</p>
        </div>
        <div className="workshop-badges">
          {seasonal ? <span className="badge winter">{t("workshop.seasonBadge")}</span> : null}
          <span className="badge local">{t("workshop.localBadge")}</span>
        </div>
      </header>

      <div className="workshop-frame">
        <div className="workshop-tabs" role="tablist" aria-label={t("workshop.toolsLabel")}>
          {TOOLS.map((item, index) => (
            <button
              key={item.id}
              id={"workshop-tab-" + item.id}
              type="button"
              role="tab"
              aria-selected={tool === item.id}
              aria-controls="workshop-tool-panel"
              tabIndex={tool === item.id ? 0 : -1}
              className={tool === item.id ? "active" : ""}
              onClick={() => setTool(item.id)}
              onKeyDown={(event) => onTabKeyDown(event, index)}
            >
              <Icon name={item.icon} size={17} />
              <span>{t(item.labelKey)}</span>
            </button>
          ))}
        </div>

        <div id="workshop-tool-panel" className="workshop-tabpanel" role="tabpanel" aria-labelledby={"workshop-tab-" + tool}>
          {tool === "image" ? <ImageTool onOpenSetup={onOpenSetup} /> : null}
          {tool === "video" ? <VideoStudio embedded /> : null}
          {tool === "sound" ? <MusicStudio embedded instrumentalOnly /> : null}
          {tool === "music" ? <MusicStudio embedded /> : null}
        </div>
      </div>
    </section>
  );
}
