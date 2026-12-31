// Adds stage 1 "Свои уже скачанные модели" strings to the ten UAW locales.
// Russian and English are authored explicitly; other languages inherit English.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");

const ru = {
  "models.custom": "своя",
  "localModels.title": "Свои уже скачанные модели",
  "localModels.loading": "Загружаем расположение моделей…",
  "localModels.openLocation": "Расположение моделей",
  "localModels.opening": "Открываем папку…",
  "localModels.refresh": "Обновить",
  "localModels.scanning": "Проверяем…",
  "localModels.engineMissing.image": "ComfyUI не установлен. Модель можно проверить сейчас, а запуск изображений станет доступен после установки ComfyUI.",
  "localModels.engineMissing.video": "ComfyUI не установлен. Файлы Wan2.2 можно проверить сейчас, запуск видео — после установки ComfyUI.",
  "localModels.engineMissing.music": "Движок ACE-Step 1.5 не найден. Установите портативный пакет ACE-Step с весами turbo в папку движков UAW.",
  "localModels.engineMissing.cad": "Движки 3D/CAD ещё не установлены. Файлы моделей можно проверить сейчас, конвертация станет доступна после установки Blender или FreeCAD.",
  "localModels.engineMissing.text": "Ollama не найдена. Файл GGUF можно проверить сейчас, подключение — после установки Ollama.",
  "localModels.accepted": "Поддерживаемые форматы",
  "localModels.own": "своя",
  "localModels.statusReady": "готова",
  "localModels.statusMissing": "файл не найден",
  "localModels.statusIncompatible": "несовместима",
  "localModels.connected": "подключена в Ollama",
  "localModels.sha": "SHA-256",
  "localModels.checkedAt": "Проверено {date}",
  "localModels.fileCount": "Файлов: {count}",
  "localModels.files": "Файлы и контрольные суммы",
  "localModels.importOllama": "Подключить в Ollama",
  "localModels.importing": "Подключаем…",
  "localModels.hide": "Скрыть",
  "localModels.forget": "Убрать из списка",
  "localModels.confirmForget": "Убрать «{name}» из списка UAW? Сам файл модели останется на диске.",
  "localModels.engineMissingHint": "Установите движок, чтобы запустить свою модель. После установки нажмите «Обновить».",
  "localModels.empty": "Пока пусто. Откройте расположение моделей, положите туда уже скачанный файл и нажмите «Обновить».",
  "localModels.hiddenCount": "Скрытые модели: {count}",
  "localModels.restore": "Вернуть",
  "localModels.titleKind.image": "Свои модели изображений",
  "localModels.titleKind.video": "Свои модели видео",
  "localModels.titleKind.music": "Свои веса ACE-Step",
  "localModels.titleKind.cad": "Свои исходные модели 3D/CAD",
  "localModels.titleKind.text": "Свои текстовые модели GGUF",
  "localModels.imageModelDescription": "Уже скачанный checkpoint .safetensors из папки UAW. UAW проверил формат и сохранил путь, размер, SHA-256 и дату проверки.",
  "localModels.ownLicense": "своя модель, лицензия не указана",
  "localModels.videoModelDescription": "Свои уже скачанные файлы Wan2.2 TI2V-5B в папках UAW. Проверены формат и наличие всех трёх файлов .safetensors.",
};

const en = {
  "models.custom": "my own",
  "localModels.title": "My already downloaded models",
  "localModels.loading": "Loading model locations…",
  "localModels.openLocation": "Model location",
  "localModels.opening": "Opening folder…",
  "localModels.refresh": "Refresh",
  "localModels.scanning": "Checking…",
  "localModels.engineMissing.image": "ComfyUI is not installed. You can check the model now, and image generation will become available after ComfyUI is installed.",
  "localModels.engineMissing.video": "ComfyUI is not installed. You can check the Wan2.2 files now, and video generation will become available after ComfyUI is installed.",
  "localModels.engineMissing.music": "The ACE-Step 1.5 engine was not found. Install the portable ACE-Step package with turbo weights into the UAW engines folder.",
  "localModels.engineMissing.cad": "3D/CAD engines are not installed yet. You can check model files now, and conversion will become available after Blender or FreeCAD is installed.",
  "localModels.engineMissing.text": "Ollama was not found. You can check the GGUF file now, and connecting it will become available after Ollama is installed.",
  "localModels.accepted": "Supported formats",
  "localModels.own": "my own",
  "localModels.statusReady": "ready",
  "localModels.statusMissing": "file not found",
  "localModels.statusIncompatible": "incompatible",
  "localModels.connected": "connected in Ollama",
  "localModels.sha": "SHA-256",
  "localModels.checkedAt": "Checked {date}",
  "localModels.fileCount": "Files: {count}",
  "localModels.files": "Files and checksums",
  "localModels.importOllama": "Connect to Ollama",
  "localModels.importing": "Connecting…",
  "localModels.hide": "Hide",
  "localModels.forget": "Remove from list",
  "localModels.confirmForget": "Remove “{name}” from the UAW list? The model file itself will stay on disk.",
  "localModels.engineMissingHint": "Install the engine to run your own model. After installation, press Refresh.",
  "localModels.empty": "Nothing here yet. Open the model location, put an already downloaded file there, and press Refresh.",
  "localModels.hiddenCount": "Hidden models: {count}",
  "localModels.restore": "Restore",
  "localModels.titleKind.image": "My image models",
  "localModels.titleKind.video": "My video models",
  "localModels.titleKind.music": "My ACE-Step weights",
  "localModels.titleKind.cad": "My 3D/CAD source models",
  "localModels.titleKind.text": "My text models in GGUF",
  "localModels.imageModelDescription": "An already downloaded .safetensors checkpoint from the UAW folder. UAW checked its format and saved the path, size, SHA-256 and check date.",
  "localModels.ownLicense": "my own model, license not specified",
  "localModels.videoModelDescription": "My already downloaded Wan2.2 TI2V-5B files in the UAW folders. The format and presence of all three .safetensors files were checked.",
};

for (const file of fs.readdirSync(root).filter((name) => name.endsWith(".json"))) {
  const full = path.join(root, file);
  const data = JSON.parse(fs.readFileSync(full, "utf8"));
  const additions = file === "ru.json" ? ru : en;
  Object.assign(data, additions);
  fs.writeFileSync(full, JSON.stringify(data, null, 2) + "\n", "utf8");
  console.log(file, Object.keys(data).length);
}
