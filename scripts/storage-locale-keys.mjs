// Adds the data-location settings strings to the ten UAW locales.
// Russian and English are authored explicitly; the other languages inherit
// English for these new keys until a native translation is available.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");

const ru = {
  "storage.title": "Расположение данных",
  "storage.text": "Компоненты, модели, движки, история и медиа хранятся в одной папке данных. По умолчанию это папка с программой UAW.",
  "storage.source.portable": "Папка программы",
  "storage.source.legacy": "Прежняя папка",
  "storage.source.manual": "Выбрана вручную",
  "storage.source.environment": "Переменная окружения",
  "storage.activeLabel": "Сейчас используется",
  "storage.pendingLabel": "После перезапуска",
  "storage.defaultLabel": "Папка программы (по умолчанию)",
  "storage.manualLabel": "Выбранная папка",
  "storage.manualNone": "не выбрана",
  "storage.legacyHint": "Рядом с программой ещё нет данных, поэтому UAW продолжает работать с прежней папкой %LOCALAPPDATA%\\UAW, чтобы ничего не потерялось. Кнопка «Использовать папку программы» переключит данные на папку рядом с UAW.",
  "storage.envHint": "Папку данных задаёт переменная окружения UAW_DATA_ROOT, поэтому изменить её здесь нельзя. Снимите переменную и перезапустите UAW.",
  "storage.hint": "Новая папка начнёт использоваться после перезапуска UAW. Уже установленные компоненты, модели и история остаются в старой папке: автоматического переноса пока нет, он появится на этапе наведения порядка.",
  "storage.restartNotice": "Выбор сохранён. Перезапустите UAW, чтобы работать с новой папкой данных.",
  "storage.restartNow": "Перезапустить UAW",
  "storage.choose": "Выбрать папку…",
  "storage.chooseTitle": "Папка данных UAW",
  "storage.saving": "Сохраняем…",
  "storage.reset": "Вернуть по умолчанию",
  "storage.useProgram": "Использовать папку программы",
  "storage.savedTitle": "Расположение данных сохранено",
  "storage.savedText": "Выбор сохранён. Новая папка начнёт использоваться после перезапуска UAW.",
  "storage.errorTitle": "Не удалось изменить папку данных.",
  "storage.loading": "Определяем папку данных…",
  "storage.restartFailed": "Не удалось перезапустить UAW.",
};

const en = {
  "storage.title": "Data location",
  "storage.text": "Components, models, engines, history and media are stored in one data folder. By default it is the folder with the UAW program.",
  "storage.source.portable": "Program folder",
  "storage.source.legacy": "Previous folder",
  "storage.source.manual": "Chosen manually",
  "storage.source.environment": "Environment variable",
  "storage.activeLabel": "In use now",
  "storage.pendingLabel": "After restart",
  "storage.defaultLabel": "Program folder (default)",
  "storage.manualLabel": "Chosen folder",
  "storage.manualNone": "not chosen",
  "storage.legacyHint": "There is no data next to the program yet, so UAW keeps using the previous %LOCALAPPDATA%\\UAW folder to avoid losing anything. The Use program folder button switches the data to the folder next to UAW.",
  "storage.envHint": "The data folder is set by the UAW_DATA_ROOT environment variable, so it cannot be changed here. Unset the variable and restart UAW.",
  "storage.hint": "The new folder takes effect after UAW restarts. Installed components, models and history stay in the old folder: there is no automatic transfer yet, it is planned for the tidy-up stage.",
  "storage.restartNotice": "The choice is saved. Restart UAW to work with the new data folder.",
  "storage.restartNow": "Restart UAW",
  "storage.choose": "Choose folder…",
  "storage.chooseTitle": "UAW data folder",
  "storage.saving": "Saving…",
  "storage.reset": "Reset to default",
  "storage.useProgram": "Use program folder",
  "storage.savedTitle": "Data location saved",
  "storage.savedText": "The choice is saved. The new folder takes effect after UAW restarts.",
  "storage.errorTitle": "Could not change the data folder.",
  "storage.loading": "Detecting the data folder…",
  "storage.restartFailed": "Could not restart UAW.",
};

const locales = ["ru", "en", "zh", "hi", "es", "fr", "ar", "pt", "bn", "ur"];
for (const locale of locales) {
  const file = path.join(root, locale + ".json");
  const source = fs.readFileSync(file, "utf8");
  const current = JSON.parse(source);
  const additions = locale === "ru" ? ru : en;
  const merged = { ...current, ...additions };
  const closing = source.lastIndexOf("}");
  let body = source.slice(0, closing).replace(/\s*$/, "");
  if (!body.endsWith("{")) body += ",";
  const lines = Object.keys(additions)
    .filter((key) => !(key in current))
    .map((key) => "  " + JSON.stringify(key) + ": " + JSON.stringify(additions[key]));
  const next = lines.length ? body + "\n" + lines.join(",\n") + "\n}\n" : JSON.stringify(merged, null, 2) + "\n";
  JSON.parse(next);
  fs.writeFileSync(file, next, "utf8");
  console.log(locale + ": " + Object.keys(merged).length + " keys (+" + lines.length + ")");
}

