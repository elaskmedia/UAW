/**
 * Единый файл для настройки бренда UAW.
 * Здесь меняются контакты автора и способы связи по проекту.
 */

export type ContactLink = { label: string; value: string; href?: string };
export type SupportContact = { id: "email" | "telegram"; value: string; href: string };

export const APP_INFO = {
  name: "UAW",
  fullName: "Universal AI Workstation",
  releaseChannel: "openBeta" as const,
  version: "1.0.1",
  tagline: "Персональная AI-студия для Windows",
  description:
    "UAW объединяет в одном окне чат с локальными и облачными моделями, работу с документами, инструменты, внешние движки и мониторинг нагрузки компьютера. Локальный режим работает без интернета. Облачный режим использует только тех провайдеров, которых подключили вы.",
  pricing:
    "UAW бесплатна. Вы платите только выбранным облачным провайдерам за их модели по их тарифам. Локальные модели бесплатны.",
  contacts: [
    { label: "Автор", value: "elask" },
    { label: "Email", value: "e1askphoto@yandex.ru", href: "mailto:e1askphoto@yandex.ru" },
  ] as ContactLink[],
};

export const SUPPORT = {
  contacts: [
    { id: "email", value: "e1askphoto@yandex.ru", href: "mailto:e1askphoto@yandex.ru" },
    { id: "telegram", value: "t.me/elaskphoto", href: "https://t.me/elaskphoto" },
  ] as SupportContact[],
};

