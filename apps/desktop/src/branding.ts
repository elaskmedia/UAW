/**
 * Единый файл для настройки бренда UAW.
 * Здесь меняются контакты автора и реквизиты для поддержки проекта.
 */

export type ContactLink = { label: string; value: string; href?: string };
export type SupportMethod = { id: string; title: string; details: string; hint?: string };

export const APP_INFO = {
  name: "UAW",
  fullName: "Universal AI Workstation",
  version: "0.1.0",
  tagline: "Персональная AI-студия для Windows",
  description:
    "UAW объединяет в одном окне чат с локальными и облачными моделями, работу с документами, инструменты, внешние движки и управление компьютером. Локальный режим работает без интернета. Облачный режим использует только тех провайдеров, которых подключили вы.",
  pricing:
    "UAW бесплатна. Вы платите только выбранным облачным провайдерам за их модели по их тарифам. Локальные модели бесплатны.",
  contacts: [
    { label: "Автор", value: "elask" },
    { label: "Email", value: "e1askphoto@yandex.ru", href: "mailto:e1askphoto@yandex.ru" },
  ] as ContactLink[],
};

export const SUPPORT = {
  title: "Поддержать проект",
  intro:
    "UAW бесплатна и развивается благодаря сообществу. Если программа оказалась полезной, вы можете поддержать разработку удобным способом — спасибо!",
  methods: [
    { id: "contact", title: "Написать автору", details: "e1askphoto@yandex.ru", hint: "Вопросы, отзывы и предложения" },
    { id: "card", title: "Перевод на карту", details: "", hint: "Добавьте номер карты в SUPPORT.methods (branding.ts)" },
    { id: "sbp", title: "СБП по номеру телефона", details: "", hint: "Добавьте номер телефона в SUPPORT.methods (branding.ts)" },
    { id: "crypto", title: "USDT (TRC-20)", details: "", hint: "Добавьте адрес кошелька в SUPPORT.methods (branding.ts)" },
  ] as SupportMethod[],
};

