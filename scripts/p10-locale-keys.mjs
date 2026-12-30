// Adds P10 application update strings to the ten UAW locales.
// Russian and English are authored explicitly; the other languages inherit
// English for these new keys until a native translation is available.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");

const ru = {
  "updates.componentsTitle": "Движки и компоненты",
  "appUpdate.overview": "UAW отдельно проверяет новые выпуски приложения и подписанный каталог движков. Загрузка и установка запускаются только по вашей команде.",
  "appUpdate.title": "Приложение UAW",
  "appUpdate.loading": "Читаем установленную версию…",
  "appUpdate.current": "Установленная версия: {version}",
  "appUpdate.check": "Проверить приложение",
  "appUpdate.checking": "Проверяем…",
  "appUpdate.idle": "Проверка ещё не выполнялась.",
  "appUpdate.upToDate": "Установлена последняя версия UAW.",
  "appUpdate.available": "Доступна версия {version}.",
  "appUpdate.notes": "Что изменилось",
  "appUpdate.install": "Скачать и установить",
  "appUpdate.installing": "Устанавливаем…",
  "appUpdate.downloading": "Загрузка обновления",
  "appUpdate.progressBytes": "Скачано {downloaded} из {total}.",
  "appUpdate.downloadingUnknown": "Скачано {downloaded}.",
  "appUpdate.verifying": "Проверяем подпись и запускаем установщик…",
  "appUpdate.installingHint": "Подпись и версия пакета подтверждены. Установщик обновит UAW и запустит приложение снова.",
  "appUpdate.keepData": "Перед установкой UAW проверит подпись и версию пакета. Модели, компоненты, настройки и история остаются на месте.",
  "appUpdate.confirm": "Установить UAW {version}? Приложение закроется, установщик обновит программу и снова её запустит.",
  "appUpdate.availableTitle": "Доступно обновление UAW",
  "appUpdate.availableText": "Версия {version} готова к установке.",
  "appUpdate.checkFailedTitle": "Не удалось проверить обновление UAW",
  "appUpdate.upToDateTitle": "UAW обновлён",
  "appUpdate.upToDateText": "Установлена последняя версия приложения.",
  "appUpdate.installFailedTitle": "Не удалось установить обновление UAW",
  "appUpdate.errorNone": "Установлена последняя версия UAW.",
  "appUpdate.errorBusy": "Обновление уже выполняется. Дождитесь завершения.",
  "appUpdate.errorSource": "Адрес источника обновлений указан неверно или использует небезопасный протокол.",
  "appUpdate.errorSignature": "Пакет обновления не прошёл проверку подписи или не соответствует заявленной версии. Установка остановлена.",
  "appUpdate.errorNetwork": "Не удалось связаться с сервером обновлений или скачать пакет. Проверьте интернет и повторите позже.",
  "appUpdate.errorInvalid": "Пакет обновления повреждён или имеет неподдерживаемый формат. Установка остановлена.",
  "appUpdate.lastChecked": "Последняя проверка",
};

const en = {
  "updates.componentsTitle": "Engines and components",
  "appUpdate.overview": "UAW checks application releases and the signed engine catalog separately. Downloads and installation start only when you ask.",
  "appUpdate.title": "UAW application",
  "appUpdate.loading": "Reading the installed version…",
  "appUpdate.current": "Installed version: {version}",
  "appUpdate.check": "Check for updates",
  "appUpdate.checking": "Checking…",
  "appUpdate.idle": "No update check has run yet.",
  "appUpdate.upToDate": "The latest UAW version is installed.",
  "appUpdate.available": "Version {version} is available.",
  "appUpdate.notes": "What changed",
  "appUpdate.install": "Download and install",
  "appUpdate.installing": "Installing…",
  "appUpdate.downloading": "Downloading update",
  "appUpdate.progressBytes": "Downloaded {downloaded} of {total}.",
  "appUpdate.downloadingUnknown": "Downloaded {downloaded}.",
  "appUpdate.verifying": "Verifying the signature and starting the installer…",
  "appUpdate.installingHint": "The package signature and version are verified. The installer will update UAW and start it again.",
  "appUpdate.keepData": "UAW verifies the package signature and version before installation. Models, components, settings and history are kept.",
  "appUpdate.confirm": "Install UAW {version}? The application will close, the installer will update it, and UAW will start again.",
  "appUpdate.availableTitle": "UAW update available",
  "appUpdate.availableText": "Version {version} is ready to install.",
  "appUpdate.checkFailedTitle": "Could not check for a UAW update",
  "appUpdate.upToDateTitle": "UAW is up to date",
  "appUpdate.upToDateText": "The latest application version is installed.",
  "appUpdate.installFailedTitle": "Could not install the UAW update",
  "appUpdate.errorNone": "The latest UAW version is already installed.",
  "appUpdate.errorBusy": "An update is already in progress. Wait for it to finish.",
  "appUpdate.errorSource": "The update source address is invalid or uses an insecure protocol.",
  "appUpdate.errorSignature": "The update package failed signature verification or does not match the announced version. Installation stopped.",
  "appUpdate.errorNetwork": "Could not reach the update server or download the package. Check your internet connection and try again later.",
  "appUpdate.errorInvalid": "The update package is damaged or uses an unsupported format. Installation stopped.",
  "appUpdate.lastChecked": "Last checked",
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
