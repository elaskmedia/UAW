import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import ru from "./locales/ru.json";
import en from "./locales/en.json";
import zh from "./locales/zh.json";
import hi from "./locales/hi.json";
import es from "./locales/es.json";
import fr from "./locales/fr.json";
import ar from "./locales/ar.json";
import pt from "./locales/pt.json";
import bn from "./locales/bn.json";
import ur from "./locales/ur.json";

export type Locale = "ru" | "en" | "zh" | "hi" | "es" | "fr" | "ar" | "pt" | "bn" | "ur";

export type LanguageOption = {
  code: Locale;
  nativeName: string;
  englishName: string;
  localeTag: string;
  dir: "ltr" | "rtl";
};

export const LANGUAGES: LanguageOption[] = [
  { code: "ru", nativeName: "Русский", englishName: "Russian", localeTag: "ru-RU", dir: "ltr" },
  { code: "en", nativeName: "English", englishName: "English", localeTag: "en-US", dir: "ltr" },
  { code: "zh", nativeName: "简体中文", englishName: "Chinese (Simplified)", localeTag: "zh-CN", dir: "ltr" },
  { code: "hi", nativeName: "हिन्दी", englishName: "Hindi", localeTag: "hi-IN", dir: "ltr" },
  { code: "es", nativeName: "Español", englishName: "Spanish", localeTag: "es-ES", dir: "ltr" },
  { code: "fr", nativeName: "Français", englishName: "French", localeTag: "fr-FR", dir: "ltr" },
  { code: "ar", nativeName: "العربية", englishName: "Arabic", localeTag: "ar-SA", dir: "rtl" },
  { code: "pt", nativeName: "Português", englishName: "Portuguese", localeTag: "pt-BR", dir: "ltr" },
  { code: "bn", nativeName: "বাংলা", englishName: "Bengali", localeTag: "bn-BD", dir: "ltr" },
  { code: "ur", nativeName: "اردو", englishName: "Urdu", localeTag: "ur-PK", dir: "rtl" },
];

const catalogs: Record<Locale, Record<string, string>> = { ru, en, zh, hi, es, fr, ar, pt, bn, ur };
const STORAGE_KEY = "uaw-locale";

function isLocale(value: string | null): value is Locale {
  return LANGUAGES.some((language) => language.code === value);
}

function initialLocale(): Locale {
  const saved = localStorage.getItem(STORAGE_KEY);
  if (isLocale(saved)) return saved;
  return "ru";
}

export type Translate = (key: string, vars?: Record<string, string | number>) => string;
type I18nValue = { locale: Locale; setLocale: (locale: Locale) => void; t: Translate; language: LanguageOption; localeTag: string; dir: "ltr" | "rtl" };

const I18nContext = createContext<I18nValue | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocale] = useState<Locale>(initialLocale);
  const language = LANGUAGES.find((item) => item.code === locale) ?? LANGUAGES[0];

  useEffect(() => {
    const root = document.documentElement;
    root.lang = language.localeTag;
    root.dir = language.dir;
    localStorage.setItem(STORAGE_KEY, locale);
  }, [locale, language.localeTag, language.dir]);

  const t = useCallback<Translate>((key, vars) => {
    const template = catalogs[locale][key] ?? catalogs.en[key] ?? catalogs.ru[key] ?? key;
    if (!vars) return template;
    return template.replace(/\{(\w+)\}/g, (match, name: string) => name in vars ? String(vars[name]) : match);
  }, [locale]);

  const value = useMemo(() => ({ locale, setLocale, t, language, localeTag: language.localeTag, dir: language.dir }), [locale, t, language]);
  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nValue {
  const value = useContext(I18nContext);
  if (!value) throw new Error("useI18n must be used inside I18nProvider");
  return value;
}
