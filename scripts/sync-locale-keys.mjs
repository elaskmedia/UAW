// Adds new UI strings while preserving the hand-formatted JSON layout.
// Russian and English are authored explicitly; the remaining locales inherit
// the English source until a native translation is available.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");
const ru = {
  "setup.autoTitle": "Базовый профиль в один запуск",
  "setup.autoText": "UAW подбирает совместимые компоненты по оборудованию, скачивает только отсутствующее, проверяет SHA-256 и затем проверяет готовность. Дополнительные движки можно установить ниже.",
  "setup.ready": "Всё готово",
  "setup.needsInstall": "Нужна установка",
  "setup.installBase": "Установить базовый профиль · {size}",
  "setup.running": "Устанавливаем и проверяем…",
  "setup.loading": "Составляем план по текущему оборудованию…",
  "setup.noProfile": "Не удалось определить профиль оборудования. Выберите профиль вручную.",
  "setup.completedTitle": "Базовый профиль готов",
  "setup.completedText": "Установка завершена, итоговая проверка пройдена.",
  "setup.failedTitle": "Установка профиля остановлена",
  "setup.healthTitle": "Итоговая проверка",
  "imageModels.title": "Локальные изображения",
  "imageModels.subtitle": "Скачайте проверенную модель, опишите сцену и получите изображение через локальный ComfyUI. Файлы сохраняются в папке media/comfy.",
  "imageModels.localBadge": "Только локально",
  "imageModels.notCompatible": "Нужно больше памяти",
  "imageModels.requirements": "Нужно от {ram} ГБ RAM · рекомендуется {vram} ГБ видеопамяти",
  "imageModels.license": "Лицензия модели: {license}",
  "imageModels.download": "Скачать модель",
  "imageModels.cancel": "Остановить загрузку",
  "imageModels.cancelling": "Останавливаем…",
  "imageModels.remove": "Удалить модель",
  "imageModels.alreadyReady": "Модель уже была готова",
  "imageModels.ready": "Модель готова к генерации",
  "imageModels.downloadedTitle": "Модель изображений готова",
  "imageModels.downloadFailedTitle": "Не удалось загрузить модель",
  "imageModels.cancelled": "Загрузка остановлена. Следующий запуск продолжит её с места остановки.",
  "imageModels.confirmRemove": "Удалить модель «{name}»? Файл можно будет скачать снова.",
  "imageModels.downloadFirst": "Сначала скачайте модель изображений.",
  "imageModels.queuedTitle": "Генерация добавлена в очередь",
  "imageModels.queuedText": "Задание #{id} начнётся, когда ComfyUI будет готов.",
  "imageModels.composeTitle": "Создать изображение",
  "imageModels.composeText": "Напишите запрос обычными словами. Размер, число шагов, CFG и зерно можно изменить в любой момент.",
  "imageModels.prompt": "Что нарисовать",
  "imageModels.promptPlaceholder": "Например: уютная мастерская у окна, мягкий утренний свет, дерево и растения",
  "imageModels.negative": "Что исключить",
  "imageModels.negativePlaceholder": "Необязательно: размытие, лишний текст, искажённые руки",
  "imageModels.size": "Размер",
  "imageModels.steps": "Шаги",
  "imageModels.seed": "Зерно",
  "imageModels.generate": "Создать изображение",
  "imageModels.generating": "Добавляем в очередь…",
  "imageModels.savedFiles": "Сохранено файлов: {count}",
  "imageModels.downloadHint": "Скачайте совместимую модель выше, чтобы открыть простую форму генерации.",
  "offlinePack.modelsTitle": "Модели изображений",
  "offlinePack.hintWithModels": "Пакет переносит выбранные исправные движки и все проверенные модели изображений. Импорт сверит SHA-256 каждого файла до активации.",
  "offlinePack.verifyTitle": "Выберите папку подписанного офлайн-комплекта",
  "offlinePack.verify": "Проверить комплект",
  "offlinePack.verifying": "Проверяем подпись…",
  "offlinePack.verified": "Подпись и файлы подтверждены: UAW {version}, файлов — {count}.",
  "offlinePack.verifiedTitle": "Офлайн-комплект подтверждён",
  "offlinePack.verifyFailed": "Комплект не прошёл проверку:",
  "offlinePack.verifyFailedTitle": "Проверка комплекта не пройдена",
};
const en = {
  "setup.autoTitle": "Base profile in one run",
  "setup.autoText": "UAW selects components that match this computer, downloads only what is missing, verifies SHA-256 and checks readiness. Extra engines remain available below.",
  "setup.ready": "Ready",
  "setup.needsInstall": "Setup required",
  "setup.installBase": "Install base profile · {size}",
  "setup.running": "Installing and checking…",
  "setup.loading": "Building a plan for this computer…",
  "setup.noProfile": "Could not determine a hardware profile. Choose one manually.",
  "setup.completedTitle": "Base profile is ready",
  "setup.completedText": "Installation and final checks completed.",
  "setup.failedTitle": "Profile setup stopped",
  "setup.healthTitle": "Final checks",
  "imageModels.title": "Local images",
  "imageModels.subtitle": "Download a verified model, describe a scene and generate an image with local ComfyUI. Files are saved in media/comfy.",
  "imageModels.localBadge": "Local only",
  "imageModels.notCompatible": "More memory required",
  "imageModels.requirements": "At least {ram} GB RAM · {vram} GB VRAM recommended",
  "imageModels.license": "Model license: {license}",
  "imageModels.download": "Download model",
  "imageModels.cancel": "Stop download",
  "imageModels.cancelling": "Stopping…",
  "imageModels.remove": "Remove model",
  "imageModels.alreadyReady": "The model was already ready",
  "imageModels.ready": "Model is ready for generation",
  "imageModels.downloadedTitle": "Image model is ready",
  "imageModels.downloadFailedTitle": "Could not download the model",
  "imageModels.cancelled": "Download stopped. The next attempt will resume from the same position.",
  "imageModels.confirmRemove": "Remove “{name}”? You can download it again later.",
  "imageModels.downloadFirst": "Download an image model first.",
  "imageModels.queuedTitle": "Generation added to the queue",
  "imageModels.queuedText": "Job #{id} will start when ComfyUI is ready.",
  "imageModels.composeTitle": "Create an image",
  "imageModels.composeText": "Describe the scene in everyday words. Size, steps, CFG and seed can be changed at any time.",
  "imageModels.prompt": "What to draw",
  "imageModels.promptPlaceholder": "For example: a cosy workshop by a window, soft morning light, wood and plants",
  "imageModels.negative": "What to avoid",
  "imageModels.negativePlaceholder": "Optional: blur, extra text, distorted hands",
  "imageModels.size": "Size",
  "imageModels.steps": "Steps",
  "imageModels.seed": "Seed",
  "imageModels.generate": "Create image",
  "imageModels.generating": "Adding to queue…",
  "imageModels.savedFiles": "Files saved: {count}",
  "imageModels.downloadHint": "Download a compatible model above to open the simple generation form.",
  "offlinePack.modelsTitle": "Image models",
  "offlinePack.hintWithModels": "The package carries selected healthy engines and every verified image model. Import checks each file's SHA-256 before activation.",
  "offlinePack.verifyTitle": "Select the signed offline bundle folder",
  "offlinePack.verify": "Verify bundle",
  "offlinePack.verifying": "Verifying signature…",
  "offlinePack.verified": "Signature and files confirmed: UAW {version}, {count} files.",
  "offlinePack.verifiedTitle": "Offline bundle verified",
  "offlinePack.verifyFailed": "Bundle verification failed:",
  "offlinePack.verifyFailedTitle": "Bundle verification failed",
};

const locales = ["ru", "en", "zh", "hi", "es", "fr", "ar", "pt", "bn", "ur"];
for (const locale of locales) {
  const file = path.join(root, `${locale}.json`);
  const source = fs.readFileSync(file, "utf8");
  const current = JSON.parse(source);
  const additions = locale === "ru" ? ru : en;
  const merged = { ...current, ...additions };
  const closing = source.lastIndexOf("}");
  let body = source.slice(0, closing).replace(/\s*$/, "");
  if (!body.endsWith("{")) body += ",";
  const lines = Object.keys(additions)
    .filter((key) => !(key in current))
    .map((key) => `  ${JSON.stringify(key)}: ${JSON.stringify(additions[key])}`);
  const next = lines.length ? `${body}\n${lines.join(",\n")}\n}\n` : `${JSON.stringify(merged, null, 2)}\n`;
  JSON.parse(next);
  fs.writeFileSync(file, next, "utf8");
  console.log(`${locale}: ${Object.keys(merged).length} keys (+${lines.length})`);
}
