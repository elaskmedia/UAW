import { useEffect, useRef, useState } from "react";
import { useI18n } from "./i18n";
import markAnimation from "./assets/uaw-mark-loop.webm";
import markPoster from "./assets/uaw-mark.png";
import splashAnimation from "./assets/uaw-splash.webm";
import splashPoster from "./assets/uaw-logo.png";

export type SplashPhase = "visible" | "leaving" | "hidden";

function useReducedMotion(): boolean {
  const [reduced, setReduced] = useState(() => typeof window !== "undefined" && window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  useEffect(() => {
    const query = window.matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => setReduced(query.matches);
    update();
    query.addEventListener("change", update);
    return () => query.removeEventListener("change", update);
  }, []);
  return reduced;
}

export function SplashScreen({ phase }: { phase: SplashPhase }) {
  const { t } = useI18n();
  const reducedMotion = useReducedMotion();
  const [videoFailed, setVideoFailed] = useState(false);
  if (phase === "hidden") return null;

  return (
    <div className={`splash-screen ${phase}`} role="status" aria-live="polite" aria-label={t("splash.loading")}>
      <div className="splash-content">
        <div className="splash-art">
          {reducedMotion || videoFailed ? (
            <img src={splashPoster} alt="UAW" />
          ) : (
            <video autoPlay muted loop playsInline preload="auto" poster={splashPoster} onError={() => setVideoFailed(true)} aria-hidden="true">
              <source src={splashAnimation} type="video/webm" />
            </video>
          )}
        </div>
        <div className="splash-loading">
          <span>{t("splash.loading")}</span>
          <div className="splash-progress" aria-hidden="true"><i /></div>
        </div>
      </div>
    </div>
  );
}

export function BrandMark() {
  const reducedMotion = useReducedMotion();
  const [videoFailed, setVideoFailed] = useState(false);
  const videoRef = useRef<HTMLVideoElement>(null);

  useEffect(() => {
    if (reducedMotion || videoFailed) return;
    const video = videoRef.current;
    if (!video) return;
    const play = () => {
      video.currentTime = 0;
      void video.play().catch(() => setVideoFailed(true));
    };
    const firstPlay = window.setTimeout(play, 850);
    const repeat = window.setInterval(play, 60_000);
    return () => {
      window.clearTimeout(firstPlay);
      window.clearInterval(repeat);
    };
  }, [reducedMotion, videoFailed]);

  return (
    <div className="brand-mark" aria-hidden="true">
      {reducedMotion || videoFailed ? (
        <img src={markPoster} alt="" />
      ) : (
        <video ref={videoRef} muted playsInline preload="metadata" poster={markPoster} onError={() => setVideoFailed(true)}>
          <source src={markAnimation} type="video/webm" />
        </video>
      )}
    </div>
  );
}
