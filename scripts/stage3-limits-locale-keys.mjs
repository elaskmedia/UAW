// Stage 3: show accepted Windows 1.0 limitations in Help.
// Russian and English are authored; other locales inherit English.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");
const ru = {
  "help.limits.title": "Принятые границы версии для Windows",
  "help.limits.intro": "Эти ограничения окончательно приняты для выпуска 1.0 и записаны в ADR-042.",
  "help.limits.documents": "Документы и файлы: сложное оформление офисных файлов упрощается до текста, полноценное форматирование и Unicode-PDF не входят в выпуск. Файловый менеджер работает с UTF-8 текстом до 2 МБ, не переименовывает файлы и не удаляет папки.",
  "help.limits.backups": "Резервные копии: переносимый файл можно защитить паролем, а внутренние копии не шифруются и не подписываются. Нет расписания, облачной синхронизации и возобновляемой передачи; один архив ограничен 4 ГиБ и 100 000 файлов.",
  "help.limits.tools": "Творческие инструменты и ПК: управление ПК не восстанавливает сессии после перезапуска и не захватывает экран, трассы, буфер обмена или загрузки. Музыка не устанавливает ACE-Step автоматически и не поддерживает vocal-to-BGM. Видео использует один беззвучный профиль. 3D и CAD не открывают текстовый .gltf и не выполняют пользовательские скрипты, сборки, чертежи или рендер.",
  "help.limits.automation": "Автоматизация: публичного CLI или HTTP API для инструментов нет. Восстановление после сбоя может снова запросить подтверждение опасного действия и не гарантирует ровно один внешний вызов.",
  "help.limits.security": "Безопасность и обновления: AppContainer и сетевая изоляция не входят в выпуск. Обновления устанавливаются вручную, автоматического отката приложения нет. Официальный подписанный каталог компонентов публикуется на этапе 5.",
  "help.limits.localization": "Локализация: новые строки P6–P10 для языков, кроме русского и английского, показаны по-английски; диагностические строки Rust и Python не переводятся; украинского языка нет.",
};
const en = {
  "help.limits.title": "Accepted limits of the Windows release",
  "help.limits.intro": "These limits are final for release 1.0 and are recorded in ADR-042.",
  "help.limits.documents": "Documents and files: complex office formatting is simplified to text, and full rich formatting and Unicode PDF are outside this release. The file manager handles UTF-8 text up to 2 MB and does not rename files or delete folders.",
  "help.limits.backups": "Backups: a portable file can be password-protected, while internal copies are neither encrypted nor signed. There is no schedule, cloud sync or resumable transfer; one archive is limited to 4 GiB and 100,000 files.",
  "help.limits.tools": "Creative tools and PC control: PC sessions are not restored after restart, and screenshots, traces, clipboard access and downloads are not captured. Music does not install ACE-Step automatically or support vocal-to-BGM. Video uses one silent profile. 3D and CAD do not open textual .gltf or run user scripts, assemblies, drawings or rendering.",
  "help.limits.automation": "Automation: there is no public CLI or HTTP API for tools. Recovery after a failure may ask again before a dangerous action and does not guarantee exactly one external call.",
  "help.limits.security": "Security and updates: AppContainer and network isolation are outside this release. Updates are installed manually, and the app has no automatic rollback. The official signed component catalog is published in stage 5.",
  "help.limits.localization": "Localization: new P6–P10 text in languages other than Russian and English falls back to English; Rust and Python diagnostic messages are not translated; Ukrainian is not included.",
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
