// Adds download speed and disk-space strings to the ten UAW locales.
// Russian and English are authored explicitly; other languages inherit English.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "apps", "desktop", "src", "locales");

const ru = {
  "download.speedValue": "{value} {unit}/с",
  "download.speed": "Скорость: {speed}",
  "download.remaining": "осталось {time}",
  "storage.space.dataDisk": "Свободно на диске данных",
  "storage.space.programDisk": "Свободно на диске программы",
  "storage.space.sharedDisk": "Свободно на диске данных и программы",
  "storage.space.freeOfTotal": "{free} из {total}",
  "storage.space.unavailable": "сведения о свободном месте недоступны",
};

const en = {
  "download.speedValue": "{value} {unit}/s",
  "download.speed": "Speed: {speed}",
  "download.remaining": "{time} left",
  "storage.space.dataDisk": "Free on the data disk",
  "storage.space.programDisk": "Free on the program disk",
  "storage.space.sharedDisk": "Free on the data and program disk",
  "storage.space.freeOfTotal": "{free} of {total}",
  "storage.space.unavailable": "Free space information is unavailable",
};

for (const file of fs.readdirSync(root).filter((name) => name.endsWith(".json"))) {
  const full = path.join(root, file);
  const data = JSON.parse(fs.readFileSync(full, "utf8"));
  Object.assign(data, file === "ru.json" ? ru : en);
  fs.writeFileSync(full, JSON.stringify(data, null, 2) + "\n", "utf8");
  console.log(file, Object.keys(data).length);
}
