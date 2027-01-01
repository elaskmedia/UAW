// Runtime setup (stage 1, 1 January 2027): ACE-Step and CadQuery install from UI.
// Russian and English are authored; other locales inherit English.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");

const ruAdditions = {
  "runtimeSetup.title.acestep": "ACE-Step 1.5 — локальная музыка",
  "runtimeSetup.title.cadquery": "CadQuery 2.8.0 и trimesh 5.2.6",
  "runtimeSetup.description.acestep": "Портативный движок и MIT-веса turbo-модели, текстового энкодера, VAE и LM 0.6B. UAW скачает, проверит SHA-256 и разложит всё сам.",
  "runtimeSetup.description.cadquery": "Локальная среда Python для параметрических деталей. UAW создаёт окружение на встроенном Python и ставит закреплённые пакеты сам.",
  "runtimeSetup.licenseLabel": "Лицензия",
  "runtimeSetup.acestepSize": "Скачивание: ≈ {size} (движок и веса)",
  "runtimeSetup.cadquerySize": "Скачивание: ≈ 1,2 ГБ пакетов",
  "runtimeSetup.acestepRequirements": "Нужны видеокарта от 6 ГБ VRAM, 16 ГБ ОЗУ и около 18 ГБ свободного места на диске.",
  "runtimeSetup.cadqueryRequirements": "Нужно около 3 ГБ свободного места на диске. Системный Python и терминал не требуются.",
  "runtimeSetup.filesReady": "Файлы весов: готово {ready} из {total}",
  "runtimeSetup.state.loading": "Проверяем…",
  "runtimeSetup.state.ready": "Установлено",
  "runtimeSetup.state.partial": "Не полностью",
  "runtimeSetup.state.damaged": "Повреждено",
  "runtimeSetup.state.not_installed": "Не установлено",
  "runtimeSetup.stateText.ready": "Всё готово к работе.",
  "runtimeSetup.stateText.partial": "Установка не завершена. Нажмите «Продолжить установку»: уже скачанное сохранится.",
  "runtimeSetup.stateText.damaged": "Некоторые файлы не прошли проверку. Нажмите «Восстановить»: UAW заново скачает повреждённые части.",
  "runtimeSetup.stateText.not_installed": "Нажмите «Установить»: UAW скачает всё необходимое и проверит контрольные суммы.",
  "runtimeSetup.install": "Установить",
  "runtimeSetup.continue": "Продолжить установку",
  "runtimeSetup.restore": "Восстановить",
  "runtimeSetup.verify": "Проверить SHA-256",
  "runtimeSetup.refresh": "Обновить статус",
  "runtimeSetup.remove": "Удалить",
  "runtimeSetup.cancel": "Отменить",
  "runtimeSetup.cancelling": "Останавливаем…",
  "runtimeSetup.installing": "Устанавливаем…",
  "runtimeSetup.starting": "Подготовка установки…",
  "runtimeSetup.cancelled": "Установка остановлена. Скачанное сохранено — при следующем запуске загрузка продолжится с того же места.",
  "runtimeSetup.installedNotice": "Установка завершена. Всё готово к работе.",
  "runtimeSetup.alreadyInstalled": "Уже установлено и проверено.",
  "runtimeSetup.removed": "Удалено. Файлы движка и загрузки очищены.",
  "runtimeSetup.confirmRemove": "Удалить компонент и скачанные файлы? Потом его можно установить заново.",
  "runtimeSetup.phase.prepare": "Подготовка",
  "runtimeSetup.phase.engine-download": "Загрузка движка ACE-Step",
  "runtimeSetup.phase.engine-extract": "Распаковка движка",
  "runtimeSetup.phase.weights-download": "Загрузка весов",
  "runtimeSetup.phase.download": "Загрузка пакетов",
  "runtimeSetup.phase.install": "Установка пакетов",
  "runtimeSetup.phase.verify": "Проверка SHA-256 и версий",
  "runtimeSetup.phase.done": "Готово",
};

const enAdditions = {
  "runtimeSetup.title.acestep": "ACE-Step 1.5 — local music",
  "runtimeSetup.title.cadquery": "CadQuery 2.8.0 and trimesh 5.2.6",
  "runtimeSetup.description.acestep": "Portable engine and MIT weights for the turbo model, text encoder, VAE and LM 0.6B. UAW downloads, verifies SHA-256 and places everything itself.",
  "runtimeSetup.description.cadquery": "Local Python environment for parametric parts. UAW creates it on the bundled Python and installs the pinned packages itself.",
  "runtimeSetup.licenseLabel": "License",
  "runtimeSetup.acestepSize": "Download: ≈ {size} (engine and weights)",
  "runtimeSetup.cadquerySize": "Download: ≈ 1.2 GB of packages",
  "runtimeSetup.acestepRequirements": "Requires a GPU with 6 GB VRAM, 16 GB RAM and about 18 GB of free disk space.",
  "runtimeSetup.cadqueryRequirements": "Requires about 3 GB of free disk space. No system Python or terminal is needed.",
  "runtimeSetup.filesReady": "Weight files: {ready} of {total} ready",
  "runtimeSetup.state.loading": "Checking…",
  "runtimeSetup.state.ready": "Installed",
  "runtimeSetup.state.partial": "Incomplete",
  "runtimeSetup.state.damaged": "Damaged",
  "runtimeSetup.state.not_installed": "Not installed",
  "runtimeSetup.stateText.ready": "Everything is ready.",
  "runtimeSetup.stateText.partial": "Installation is incomplete. Press Continue installation: downloaded files are kept.",
  "runtimeSetup.stateText.damaged": "Some files failed verification. Press Restore: UAW downloads the damaged parts again.",
  "runtimeSetup.stateText.not_installed": "Press Install: UAW downloads everything needed and verifies checksums.",
  "runtimeSetup.install": "Install",
  "runtimeSetup.continue": "Continue installation",
  "runtimeSetup.restore": "Restore",
  "runtimeSetup.verify": "Verify SHA-256",
  "runtimeSetup.refresh": "Refresh status",
  "runtimeSetup.remove": "Remove",
  "runtimeSetup.cancel": "Cancel",
  "runtimeSetup.cancelling": "Cancelling…",
  "runtimeSetup.installing": "Installing…",
  "runtimeSetup.starting": "Preparing installation…",
  "runtimeSetup.cancelled": "Installation stopped. Downloaded data is kept — the next run resumes from the same place.",
  "runtimeSetup.installedNotice": "Installation complete. Everything is ready.",
  "runtimeSetup.alreadyInstalled": "Already installed and verified.",
  "runtimeSetup.removed": "Removed. Engine files and downloads are cleaned up.",
  "runtimeSetup.confirmRemove": "Remove the component and its downloaded files? You can install it again later.",
  "runtimeSetup.phase.prepare": "Preparing",
  "runtimeSetup.phase.engine-download": "Downloading the ACE-Step engine",
  "runtimeSetup.phase.engine-extract": "Extracting the engine",
  "runtimeSetup.phase.weights-download": "Downloading weights",
  "runtimeSetup.phase.download": "Downloading packages",
  "runtimeSetup.phase.install": "Installing packages",
  "runtimeSetup.phase.verify": "Verifying SHA-256 and versions",
  "runtimeSetup.phase.done": "Done",
};

const ruUpdates = {
  "cad.engineHint": "Blender 4.5.12 и FreeCADCmd 26.3 устанавливаются в разделе «Оборудование и движки». CadQuery 2.8.0 и trimesh 5.2.6 — локальная среда для параметрических деталей: нажмите «Установить» в карточке CadQuery здесь или в разделе «Оборудование и движки».",
  "localModels.engineMissing.music": "Движок ACE-Step 1.5 не найден. Нажмите «Установить» на экране музыки или в разделе «Оборудование и движки».",
  "help.limits.tools": "Творческие инструменты и ПК: управление ПК не восстанавливает сессии после перезапуска и не захватывает экран, трассы, буфер обмена или загрузки. Музыка не поддерживает vocal-to-BGM. Видео использует один беззвучный профиль. 3D и CAD не открывают текстовый .gltf и не выполняют пользовательские скрипты, сборки, чертежи или рендер.",
};

const enUpdates = {
  "cad.engineHint": "Blender 4.5.12 and FreeCADCmd 26.3 are installed from Hardware & engines. CadQuery 2.8.0 and trimesh 5.2.6 are a local environment for parametric parts: press Install in the CadQuery card here or in Hardware & engines.",
  "localModels.engineMissing.music": "The ACE-Step 1.5 engine was not found. Press Install on the music screen or in Hardware & engines.",
  "help.limits.tools": "Creative tools and PC control: PC sessions are not restored after restart, and screenshots, traces, clipboard access and downloads are not captured. Music does not support vocal-to-BGM. Video uses one silent profile. 3D and CAD do not open textual .gltf or run user scripts, assemblies, drawings or rendering.",
};

const locales = ["ru", "en", "zh", "hi", "es", "fr", "ar", "pt", "bn", "ur"];
for (const locale of locales) {
  const file = path.join(root, locale + ".json");
  const source = fs.readFileSync(file, "utf8");
  const current = JSON.parse(source);
  const additions = locale === "ru" ? ruAdditions : enAdditions;
  const updates = locale === "ru" ? ruUpdates : enUpdates;
  let added = 0;
  let changed = 0;
  for (const [key, value] of Object.entries(additions)) {
    if (!(key in current)) { current[key] = value; added += 1; }
  }
  for (const [key, value] of Object.entries(updates)) {
    if (current[key] !== value) { current[key] = value; changed += 1; }
  }
  const next = JSON.stringify(current, null, 2) + "\n";
  JSON.parse(next);
  fs.writeFileSync(file, next, "utf8");
  console.log(locale + ": " + Object.keys(current).length + " keys (+" + added + ", ~" + changed + ")");
}

