import type { ReactNode } from "react";

export type IconName =
  | "chat" | "models" | "settings" | "tools" | "documents"
  | "monitor" | "setup" | "support" | "info" | "help" | "sun" | "moon" | "language"
  | "file" | "folder" | "backup" | "export" | "import" | "lock" | "music" | "video"
  | "workshop" | "image" | "audio" | "history" | "cad";

const paths: Record<IconName, ReactNode> = {
  chat: <><path d="M5 5.5h14v10H9l-4 3v-13Z"/><path d="M8.5 9.5h7M8.5 12.5h4"/></>,
  models: <><rect x="4" y="4" width="16" height="16" rx="4"/><path d="M9 12h6M12 9v6"/><circle cx="12" cy="12" r="6.5"/></>,
  settings: <><path d="M4 7h10M18 7h2M4 17h2M10 17h10"/><circle cx="16" cy="7" r="2"/><circle cx="8" cy="17" r="2"/></>,
  tools: <><path d="M14.5 5.5a4 4 0 0 0-5 5L5 15l4 4 4.5-4.5a4 4 0 0 0 5-5l-2.5 2.5-3-1-1-3 2.5-2.5Z"/></>,
  documents: <><path d="M7 3.5h7l4 4v13H7z"/><path d="M14 3.5v4h4M10 12h5M10 15.5h5"/></>,
  monitor: <><path d="M3 12h4l2.5-6 4 12 2.5-6H21"/></>,
  setup: <><rect x="6" y="6" width="12" height="12" rx="2"/><path d="M9 2.5v3.5M15 2.5v3.5M9 18v3.5M15 18v3.5M2.5 9H6M2.5 15H6M18 9h3.5M18 15h3.5"/><rect x="9.5" y="9.5" width="5" height="5" rx="1"/></>,
  support: <path d="M20.5 9.5c0 5-8.5 10.5-8.5 10.5S3.5 14.5 3.5 9.5A4.5 4.5 0 0 1 12 7.2a4.5 4.5 0 0 1 8.5 2.3Z"/>,
  info: <><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 7.8v.2"/></>,
  help: <><circle cx="12" cy="12" r="9"/><path d="M9.6 9.2a2.5 2.5 0 1 1 3.7 2.2c-.9.5-1.3 1-1.3 2M12 16.8v.2"/></>,
  sun: <><circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M18.7 5.3l-1.4 1.4M6.7 17.3l-1.4 1.4"/></>,
  moon: <path d="M19.5 15.2A8 8 0 0 1 8.8 4.5a8.2 8.2 0 1 0 10.7 10.7Z"/>,
  language: <><circle cx="12" cy="12" r="9"/><path d="M3.5 12h17M12 3c2.4 2.5 3.6 5.5 3.6 9s-1.2 6.5-3.6 9c-2.4-2.5-3.6-5.5-3.6-9S9.6 5.5 12 3Z"/></>,
  file: <><path d="M7 3.5h7l4 4v13H7z"/><path d="M14 3.5v4h4"/></>,
  folder: <path d="M3.5 7.5a2 2 0 0 1 2-2h4l2 2h7a2 2 0 0 1 2 2v7.5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2Z"/>,
  backup: <><path d="M5 8a7.5 7.5 0 1 1-1 7"/><path d="M5 4v4H1"/><path d="M12 8v4l2.7 1.6"/></>,
  export: <><path d="M12 15V4M8 8l4-4 4 4"/><path d="M5 13v5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-5"/></>,
  import: <><path d="M12 4v11M8 11l4 4 4-4"/><path d="M5 13v5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-5"/></>,
  lock: <><rect x="5" y="10" width="14" height="10" rx="2.5"/><path d="M8.5 10V7.5a3.5 3.5 0 0 1 7 0V10M12 14v2.5"/></>,
  music: <><path d="M9 18V6l10-2v12"/><circle cx="7" cy="18" r="2"/><circle cx="17" cy="16" r="2"/></>,
  video: <><rect x="3.5" y="6" width="13" height="12" rx="2"/><path d="m16.5 10 4-2v8l-4-2z"/></>,
  workshop: <><path d="M3.5 9.5 12 4l8.5 5.5v8A2.5 2.5 0 0 1 18 20H6a2.5 2.5 0 0 1-2.5-2.5z"/><path d="M8 4.5h8v4H8zM3.5 10h17M10 12.5h4"/></>,
  image: <><rect x="3.5" y="4.5" width="17" height="15" rx="3"/><circle cx="8.5" cy="9.5" r="1.5"/><path d="m5 17 4.5-4.5 3.5 3.5 2.5-2.5L20 17.5"/></>,
  audio: <><path d="M4 10v4M8 7v10M12 4v16M16 8v8M20 10v4"/></>,
  history: <><path d="M4.5 8.5A8 8 0 1 1 4 15"/><path d="M4.5 4.5v4h4M12 8v4l2.7 1.6"/></>,
  cad: <><path d="M12 3 4.5 7.2v9.6L12 21l7.5-4.2V7.2z"/><path d="M4.5 7.2 12 11.4l7.5-4.2M12 11.4V21"/></>,
};

export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg className="ui-icon" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {paths[name]}
    </svg>
  );
}

