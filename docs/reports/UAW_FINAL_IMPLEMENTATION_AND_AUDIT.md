# UAW: итоговый отчёт о реализации и проверке (P2/P3 и адаптеры)

**Дата:** 2026-12-23  
**Ветка:** `main`  
**Ревизия:** 4 — локализация на десять языков, RTL и новый логотип UAW
**Статус:** частично реализованный продукт; P4–P10 полностью не завершены.

## 1. Итог

Сохранены и перепроверены P0 и P1. Поверх них реализованы:

- P2: MCP Client/Server по stdio, discovery/call, planner на выбранном provider,
  task state, checkpoints, подтверждение и отмена, история задач;
- P3: creation/read/конвертация DOCX, ODT, XLSX, ODS, PPTX, ODP, TXT, Markdown,
  CSV и ASCII-PDF;
- P4-диагностика: независимые CPU/GPU/RAM/disk probes, классификация GPU по PCI
  ID, консервативная рекомендация Lite/Balanced/Performance, ручной Advanced и
  сохранение выбранного профиля; проверка наличия внешних движков;
- P5: реальный ComfyUI HTTP adapter только для loopback;
- P8-часть: FFmpeg transcode/extract frames;
- P9-часть: Blender model conversion и FreeCADCmd FCStd→STEP;
- единый UI получил разделы «Документы», «Setup Center», MCP и задачи агента.

Не реализованы полноценные Windows UI Automation/Playwright, медиа-очереди и
история генерации, моды/модели изображений и музыки, подписанный Catalog System,
Online Installer, Full/Custom Offline Pack, updater и rollback.

## 2. Реализовано и проверено

### P2

- Встроенный MCP Server публикует только разрешённые Tool Gateway tools и не
  публикует `command.execute`/`network.request`.
- MCP Client запускает явно сохранённый процесс, выполняет initialize,
  notifications/initialized, tools/list и tools/call. Аргументы MCP-серверов
  хранятся в SQLite только как Windows DPAPI ciphertext (миграция 5).
- Planner требует JSON-план, ограничивает шаги разрешёнными файловыми tools,
  сохраняет план и checkpoints в SQLite.
- Изменяющий шаг переводит задачу в `awaiting_confirmation`; подтверждение
  одноразовое, привязано к сохранённому входу и защищено случайным 256-битным ID.
- Перед выполнением действия запись намерения в `tool_audit` обязательна; при
  ошибке записи операция не начинается.
- `log_level` применяется при записи структурированных логов.

### P3

- ZIP/XML generation/readers для OOXML и ODF; UTF-8 для текстовых форматов;
- round-trip тест подтверждает содержимое каждого из десяти расширений;
- конвертация использует извлечённый текст и запрещает path traversal;
- запись идёт через временный файл с резервной копией и откатом при сбое
  переименования.

Ограничение: форматирование, таблицы как rich objects, диаграммы, графики,
шаблоны, формулы и lossless conversion отсутствуют. PDF поддерживает только
ASCII и одну страницу; для Unicode возвращается явная ошибка.

### P4, P5, P8, P9

- Hardware probe собирает независимые результаты: RAM через
  `GlobalMemoryStatusEx`, GPU через DXGI, CPU/драйверы/накопители через CIM.
  Недоступные измерения выражаются `null` и предупреждением, а не нулём; ошибка
  одного источника сохраняет остальные. Источники и ограничения VRAM закреплены в
  [ADR-017](../adr/ADR-017-hardware-detection-sources.md).
- ComfyUI adapter: system_stats/queue/submit/history/interrupt; URL разрешён только
  для localhost/127.0.0.1/::1, proxy отключён.
- FFmpeg adapter: фиксированные операции transcode и frame extraction без shell.
- Blender/FreeCADCmd используют фиксированные скрипты и относительные пути внутри
  `artifacts`; отсутствие исполняемого файла является ошибкой доступности.

## 3. Реализовано, но не проверено на реальном движке

- ComfyUI workflow/history/interrupt на запущенном ComfyUI.
- FFmpeg transcode и frame extraction на медиафайлах.
- Blender import/export и FreeCADCmd FCStd→STEP на реальных моделях.
- Hardware probe на других конфигурациях Windows и без WMI/PowerShell.
- Planner/task completion через реальный Cloud API или установленную LLM.

Причина: в среде не было API-ключа и не обнаружены ffmpeg, blender, FreeCADCmd;
ComfyUI endpoint не настроен. Поведение отсутствия движка проверено тестами.

## 4. Не реализовано

- P6: Windows UI Automation, mouse/keyboard, screenshots/window control, Playwright,
  browser tabs/forms/files.
- P7: STT/TTS, speech recognition/generation, source separation, music generation.
- P5 queue/models/LoRA/ControlNet/inpaint/outpaint.
- P8 video generation and editing; доступен только FFmpeg transducer.
- P9 text generation of models/parametric workflows и viewer.
- P10 Online/Full/Custom installer, signatures, updates, rollback.
- Models/Engines/Plugins/Compatibility Catalog System.
- P2 CLI и HTTP API, полный retry и восстановление активной задачи после падения
  процесса; MCP-сессия создаётся заново для каждой операции.
- Graceful timeout/cancellation для зависшего MCP child process и planner call.

## 5. Тесты

Выполнено на Windows 11 x64:

- `cargo fmt --all -- --check` — успешно;
- `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 74 теста прошли: 63 unit `uaw-core` (включая
  5 Process tests), 1 application integration, 2 process integration и
  8 runtime integration;
- Python `unittest` — 11/11;
- `npm run typecheck` — успешно;
- `npm run build` — production Vite build успешен;
- `npm run tauri build` — Release EXE создан;
- Release smoke после security-итерации: процесс стартовал, был активен через
  8 секунд, штатно закрыт, exit code 0; временный StorageRoot создан и удалён.
- Release Desktop EXE (security-итерация) имеет размер 15 440 896 байт.
- Реальный Hardware-тест на ROG Zephyrus G15 обнаружил Ryzen 7 5800HS (8 ядер,
  16 потоков), 23.41 GiB RAM, AMD Radeon и NVIDIA RTX 3080 с отдельными
  DXGI-показателями памяти, два NVMe и три тома без предупреждений источников.
  Классификация: AMD `1002:1638` — Integrated, NVIDIA `10DE:249C` — Discrete,
  Microsoft Basic Render Driver — Software. Software adapters сохранены в отчёте
  и скрываются в основном списке только переключателем UI.

Тесты не подменяют реальные Cloud/Local LLM, ComfyUI, FFmpeg, Blender и FreeCAD
проверки.

## 6. Безопасность

Подтверждено и исправлено:

- approval ID теперь берётся из Windows BCrypt system RNG;
- аудит намерения выполняется до side effect (fail-closed);
- MCP args шифруются DPAPI;
- пути документов/медиа/моделей проверяются StorageRoot и reject traversal;
- MCP запрещённые tools не публикуются;
- Local Mode и loopback ComfyUI не делают неявный Cloud запрос;
- подтверждение изменяющего шага задачи агента проходит через нативный Windows
  MessageBox в Rust Core, renderer не может передать окончательное `approve=true`.

Остаточные проблемы:

- **High — закрыто в security-итерации (ADR-019):** MCP-серверы и внешние движки
  больше не наследуют токен пользователя. Используются restricted LUA token
  (`DISABLE_MAX_PRIVILEGE | LUA_TOKEN`), Low integrity level, минимальное
  окружение, явный stdio handle list и Job Object с UI-ограничениями; запись
  разрешена только в Low-помеченные каталоги `artifacts`, `media`,
  `sandbox-tmp`.
- **Medium — граница sandbox по ADR-019:** токен целостности не изолирует сеть и
  не запрещает чтение пользовательских файлов; запрещена только запись за
  пределы Low-каталогов. AppContainer и сетевая изоляция не реализованы.
- **Medium:** `project.read_text`, `project.write_text`, документы и исходные
  файлы движков используют handle-проверку там, где возвращается открытый файл.
  Операции `project.mkdir`, `project.delete` и часть выходных файлов адаптеров
  остаются path-based, поэтому TOCTOU и замена промежуточного reparse point до
  завершения такого действия не закрыты единым File Broker.
- **Medium:** журнал пишет ошибки write/flush best-effort; fail-closed применён к
  tool_audit, но не ко всем application logs.
- **Medium:** StorageRoot move не реализован.
- **Medium:** рекомендация профиля использует измеренную RAM и dedicated VRAM, но
  не подтверждает совместимость конкретной модели. Каталог моделей, установка и
  health checks для выбранного профиля ещё отсутствуют.
- **Low:** перезапись документа использует `.uaw-old` backup и удаляет его после
  успешного rename без fsync; после сбоя питания возможны потерянные временные
  файлы.

Критических дефектов, подтверждённых тестами, нет. Это не означает отсутствия
критических рисков в непроверенных внешних движках и генеративных моделях.

## 7. Запуск

Из корня `D:\AI Projects\UAW`:

```powershell
npm --prefix apps/desktop run tauri build
.\target\release\uaw-desktop.exe
```

Для изоляции данных: задать абсолютный `UAW_DATA_ROOT`. Без него используется
`%LOCALAPPDATA%\UAW`. Внешние нативные движки должны быть установлены отдельно и
найдены в PATH; ComfyUI задаётся loopback-переменной `COMFYUI_URL`.

## 8. Артефакты

- Release EXE: `D:\AI Projects\UAW\target\release\uaw-desktop.exe`.
- MCP stdio server: `D:\AI Projects\UAW\target\release\uaw-mcp-server.exe`
  (2 375 168 байт).
- Installer: отсутствует.
- Full Offline Pack: отсутствует.
- Custom Offline Pack: отсутствует.
- Этот отчёт: `docs/reports/UAW_FINAL_IMPLEMENTATION_AND_AUDIT.md`.
- Git: базовая реализация P0–P3 — коммит `5dee4c2`; security-итерация
  (ADR-019) — отдельный коммит поверх него.

## 9. Точка продолжения

1. AppContainer и сетевая изоляция helper-процессов как развитие ADR-019;
   закрытие оставшихся path-based TOCTOU через File Broker.
2. Добавить отмену активного MCP call и persistent session lifecycle.
3. Завершить P3 rich-объекты и Unicode PDF через выбранный офисный/PDF engine.
4. Реализовать P6, P7 и полные очереди P5/P8; затем подписанный catalog,
   installer, Offline Packs, update/rollback.

## 10. Hardening-итерация

Дополнительно реализованы:

- MCP timeout 15 секунд для control и 120 секунд для tools/call, лимит ответа
  1 MiB, отдельный reader thread и kill-on-close Job Object для дочернего MCP;
- нативное подтверждение опасных внутренних операций через Windows MessageBox,
  окончательное решение больше не передаётся renderer как доверенный boolean;
- проверка фактического пути открытого файлового handle через
  `GetFinalPathNameByHandleW`; truncation выполняется после проверки handle;
- SHA-256 checksums SQL-миграций с отказом открытия при расхождении;
- автоматическое восстановление `planned/running` задач с последнего completed
  checkpoint, ограниченный retry читающих project tools и команда resume в UI.

Архитектурное основание: ADR-016.

### Статус функций

| Функция | Статус |
|---|---|
| P0 IPC/SQLite/runtime/process manager | Implemented and verified |
| P1 чат, Local/Cloud, streaming, DPAPI | Implemented and verified; внешний provider не проверен |
| Tool Gateway и approval/audit | Implemented and verified |
| MCP stdio client/server | Implemented; timeout/limit/process lifetime verified тестами, реальный внешний MCP не проверен |
| Planner/checkpoints/recovery | Implemented and partially verified; реальная LLM и crash recovery UI не проверены |
| Документы P3 round-trip | Implemented and verified собственным reader |
| Rich-документы, диаграммы, Unicode PDF | Not implemented |
| Hardware diagnostics и профиль | Implemented and verified на Windows 11 ROG Zephyrus G15; другие конфигурации и фактическая установка по профилю не проверены |
| ComfyUI/FFmpeg/Blender/FreeCAD adapters | Partially implemented; нет движков для end-to-end проверки |
| Sandbox MCP и внешних движков (restricted LUA token, Low integrity) | Implemented and verified unit-тестами (ADR-019); AppContainer и сетевая изоляция не реализованы |
| File Broker для удаления и внешних парсеров | Partially implemented |
| P6 UI Automation/Playwright | Not implemented |
| P7 audio/music | Not implemented |
| Catalog, Installer, Offline Packs, update/rollback | Not implemented |

## 11. Security-итерация: sandbox helper-процессов

Архитектурное основание: [ADR-019](../adr/ADR-019-untrusted-helper-sandbox.md).

- `ProcessSpec.sandbox` разделяет доверенный Python Orchestrator (`Inherit`)
  и недоверенные helper-процессы (`Restricted`): MCP-серверы, FFmpeg, Blender,
  FreeCADCmd.
- `Restricted`-процесс стартует с токеном `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE
  | LUA_TOKEN)` и Low integrity level через `CreateProcessAsUserW` в состоянии
  `CREATE_SUSPENDED`; наследуются только три stdio handle
  (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), окружение — из
  `sandboxed_environment`: минимальный набор плюс `TEMP`/`TMP` в
  `sandbox-tmp`.
- Процесс назначается в Job Object с `KILL_ON_JOB_CLOSE` и UI-ограничениями до
  `ResumeThread`; ошибка любого шага прерывает запуск (fail-closed).
- `mark_low_integrity_dir` навешивает наследуемую метку Low
  (`S:(ML;OICI;NW;;;LW)`) на `artifacts`, `media` и `sandbox-tmp` при
  открытии сервисов. Запись за пределы этих каталогов для sandbox-процессов
  блокируется ядром Windows (no-write-up).
- MCP-серверы получили минимальное окружение, `cwd` = StorageRoot и вычитывание
  stderr отдельным потоком (раньше stderr был `Stdio::null`).
- Python Orchestrator остаётся `Inherit` по ADR-009; его stdio-контракт не
  изменился.

Проверено на Windows 11 x64:

- `cargo fmt --all -- --check` — успешно;
- `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 74 теста прошли (63 unit `uaw-core` + 1 + 2 + 8
  интеграционных), включая новые `process::tests`: запуск с перенаправленным
  stdio, запрет записи в Medium-каталог и разрешение записи в Low-каталог;
- `npm --prefix apps/desktop run tauri build` — Release EXE пересобран
  (15 440 896 байт); `cargo build --release -p uaw-core --bin uaw-mcp-server` —
  MCP server пересобран (2 375 168 байт);
- Release smoke с временным `UAW_DATA_ROOT`: процесс был активен через 8 секунд,
  штатно закрыт с кодом 0, временный каталог удалён.

Ограничения: см. ADR-019. Sandbox не заменяет AppContainer и сетевую изоляцию,
не защищает конфиденциальность пользовательских файлов при чтении и не снимает
оставшиеся path-based TOCTOU-риски File Broker.


## 12. UX-итерация: стартовый мастер, расширенный режим, поддержка и «О программе»

Цель итерации: современный интерфейс и понятный первый запуск для пользователя
без опыта работы с нейросетями. Изменены файлы `apps/desktop/src/styles.css`,
`apps/desktop/src/App.tsx`, добавлен `apps/desktop/src/branding.ts`; в
`tauri.conf.json` окно по умолчанию 1120×680 и заголовок «UAW — Universal AI
Workstation».

- **Новый визуальный стиль** (`styles.css`): тёмная тема по умолчанию и
  светлая тема, скруглённые панели и градиентные акценты, адаптивная боковая
  панель (сужается при ширине окна до 880 px), аккуратные модальные окна.
- **Стартовый мастер** показывается на вкладке «Чат», пока нет ни одного
  включённого провайдера:
  - «Подключить Ollama» — сохраняет локального провайдера
    `http://127.0.0.1:11434` выключенным, проверяет соединение, при успехе берёт
    первую доступную модель и включает провайдера;
  - «Облачные модели» — 4 готовых пресета (OpenAI, OpenRouter, DeepSeek, Groq)
    с полями API-ключа и модели, ссылкой «где взять ключ» и проверкой соединения;
    провайдер включается только после успешной проверки, ключ хранится под
    Windows DPAPI;
  - при ошибке мастер остаётся на экране и показывает подсказку (для Ollama —
    ссылку на ollama.com/download и команду «ollama pull llama3.2»).
- **Расширенный режим** — переключатель в подвале боковой панели (состояние
  хранится в `localStorage`). В обычном режиме видны «Чат», «Подключение и
  модели», «Настройки»; в расширенном добавляются «Инструменты и MCP»,
  «Документы», «Оборудование и движки». На стартовом экране скрыты кнопка
  «Новый диалог», переключатель Local/Cloud и пустой список диалогов.
- **«Поддержать проект»** — модальное окно с карточками способов поддержки и
  кнопкой «Скопировать» (Clipboard API с запасным `execCommand("copy")`).
- **«О программе»** — описание, версия, условия стоимости (программа бесплатна,
  платными могут быть только облачные модели провайдеров) и контакты.
- **Единый файл брендинга** `apps/desktop/src/branding.ts`: `APP_INFO` (название,
  описание, версия, стоимость, контакты) и `SUPPORT.methods` (email, карта, СБП,
  USDT TRC-20). Сейчас заполнен только email; для карты, СБП и кошелька
  достаточно вписать реквизиты в `details` — карточка сама покажет реквизиты и
  кнопку копирования.

Проверено:

- `npm --prefix apps/desktop run build` (tsc + vite) — успешно;
- `npm --prefix apps/desktop run tauri build` — Release EXE пересобран
  (15 444 992 байт);
- Release smoke с временным `UAW_DATA_ROOT`: запуск, отрисовка стартового
  экрана, штатное закрытие с кодом 0;
- собранный интерфейс снят в headless Edge с заглушкой Tauri IPC: стартовый
  экран, «Поддержать проект», «О программе», «Подключение и модели»,
  «Настройки», «Инструменты и MCP», «Документы» — ошибок в консоли нет.

Ограничения итерации:

- автоматическая загрузка и установка Ollama или внешних движков (FFmpeg,
  Blender, FreeCAD, ComfyUI) не реализована: мастер и Setup Center только
  проверяют наличие и дают ссылку или подсказку;
- реквизиты карты, СБП и кошелька не заполнены; контакты взяты из локальной
  git-конфигурации (`elask`, `e1askphoto@yandex.ru`) и меняются владельцем в
  `branding.ts`;
- каталог моделей, онлайн-установщик, офлайн-паки, обновление/rollback и
  P6/P7 остаются нереализованными.


## 13. Автозапуск установленной Ollama

Мастер первого запуска теперь не только проверяет подключение, но и сам находит
и запускает уже установленную Ollama.

- Новый модуль `crates/uaw-core/src/ollama_setup.rs`: ищет `ollama app.exe`
  (tray-приложение) и `ollama.exe` в `%LOCALAPPDATA%\Programs\Ollama`, у
  профиля пользователя и в `PATH`; проверяет TCP-порт 127.0.0.1:11434; если
  сервер не отвечает — запускает найденный файл скрыто
  (`CREATE_NO_WINDOW`, для CLI с аргументом `serve`) и ждёт до 15 секунд.
- Команда Tauri `p1_ollama_ensure` выполняется через `spawn_blocking`, чтобы
  не блокировать интерфейс.
- `connectOllama()` в `App.tsx` вызывает `p1_ollama_ensure` до сохранения
  провайдера; при отсутствии Ollama мастер показывает подсказку со ссылкой
  ollama.com/download, при неудачном запуске — сообщение с путём и деталями.
- Модуль ничего не скачивает и не устанавливает.

Проверено: `cargo fmt --all -- --check`, `cargo clippy --workspace
--all-targets -- -D warnings` — успешно; `cargo test --workspace` — 75 тестов
(64 unit `uaw-core`, включая новый тест поиска `ollama app.exe`/`ollama.exe`,
плюс 11 интеграционных); `npm run build`, `npm run tauri build` — успешно
(15 470 080 байт); Release smoke — штатный запуск и закрытие с кодом 0;
в headless Edge с заглушкой проверен сценарий «Ollama не найдена» — подсказка
мастера отображается, ошибок в консоли нет.


## 14. Автоматическая установка Ollama; P6/P7 — «в разработке»

- Новый модуль `crates/uaw-core/src/installer.rs`: скачивание
  `OllamaSetup.exe` с `https://ollama.com/download/OllamaSetup.exe` с
  потоковым прогрессом (событие `uaw://install-progress`), проверка
  PE-заголовка и подписи Authenticode через `WinVerifyTrust` (fail-closed),
  тихая установка (`/VERYSILENT /NORESTART /SUPPRESSMSGBOXES /SP-`),
  удаление установщика после успеха.
- Команда Tauri `p1_ollama_install` выполняет загрузку и установку в
  `spawn_blocking`, затем запускает `ensure_ollama`.
- Мастер: если `p1_ollama_ensure` не нашёл Ollama, появляется кнопка
  «Установить Ollama автоматически» с прогресс-баром; после установки
  автоматически выполняется подключение и выбор модели.
- В расширенном режиме боковой панели добавлены неактивные пункты «Управление
  ПК» (P6) и «Музыка и аудио» (P7) с плашкой «в разработке».
- В `windows-sys` добавлена feature `Win32_Security_WinTrust`.

Проверено: `cargo fmt --all -- --check`, `cargo clippy --workspace
--all-targets -- -D warnings` — успешно; `cargo test --workspace` — 76 тестов
(65 unit `uaw-core`, включая тест проверки PE-заголовка, плюс 11
интеграционных); `npm run build`, `npm run tauri build` — успешно
(15 655 936 байт); headless Edge с заглушкой IPC: экран «Ollama не найдена»
с кнопкой автоустановки, нажатие кнопки и плашки «в разработке» в боковой
панели отрисованы без ошибок консоли.

Не проверено на реальной сети: фактическая загрузка установщика с ollama.com,
подпись конкретного релиза Ollama и тихая установка на чистой машине.
Остаются нереализованными: автоустановка FFmpeg, Blender, FreeCAD, ComfyUI;
каталог моделей; установщик; офлайн-паки; обновления.


## 15. Каталог компонентов и автоматическая установка движков

- Новый модуль `crates/uaw-core/src/components.rs`: зафиксированный каталог
  FFmpeg 9.0.2 (gyan.dev essentials), Blender 4.5.12 LTS
  (download.blender.org), FreeCAD 26.3 (GitHub Releases, Windows x64 .7z) и
  ComfyUI 0.49.0 (GitHub Releases; варианты NVIDIA, AMD, Intel). Для каждого
  варианта заданы официальный HTTPS URL, размер и SHA-256.
- Установка: скачивание с прогрессом (`uaw://install-progress`), проверка
  SHA-256 (при несовпадении файл удаляется, установка отменяется), распаковка
  (zip через крейт `zip` с `enclosed_name`, 7z через штатный Windows
  `tar.exe`), замена каталога `engines/<id>`; повторный вызов при уже
  установленном компоненте ничего не скачивает. Архивы после распаковки
  удаляются.
- Поиск движков: `hardware::find_managed_engine` ищет исполняемые файлы в
  `engines/<id>`; `detect_engines_with_root`, `FfmpegService::open`,
  `blender_convert` и `freecad_export_step` используют его до поиска в `PATH`.
- Команды Tauri: `p5_components_catalog`, `p5_component_install`.
- UI: в разделе «Оборудование и движки» добавлен блок «Компоненты» с карточками,
  размером загрузки, выбором варианта ComfyUI (по умолчанию — по vendor_id
  видеокарты), прогресс-баром и статусом «установлено».

Проверено:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 77 тестов (66 unit `uaw-core`, включая проверку
  каталога, SHA-256 и формата ссылок, плюс 11 интеграционных);
- сетевой тест `real_ffmpeg_install_smoke` (запускается с `--ignored`):
  реально скачал `ffmpeg-9.0.2-essentials_build.zip` (114 768 076 байт),
  сверил SHA-256, распаковал, нашёл `ffmpeg.exe` и подтвердил, что повторный
  вызов не запускает загрузку заново;
- headless Edge: блок «Компоненты», кнопки установки, выбор варианта ComfyUI и
  обработчик установки (с заглушкой) отрисованы без ошибок консоли;
- release smoke: запуск и штатное закрытие с кодом 0.

Не проверены реально: загрузка Blender, FreeCAD и ComfyUI (360 МБ – 2 ГБ).
ComfyUI пока только устанавливается: автоматический запуск его сервера и
настройка `COMFYUI_URL` ещё не реализованы.

Остаются нереализованными: каталог моделей (LLM и моделей для ComfyUI),
установщик (NSIS/MSI), офлайн-паки, обновления/rollback, автоматический запуск
ComfyUI.


## 16. Спокойный интерфейс, локальный шрифт и вкладка нагрузки системы

- Шрифт: выбран вариативный **Onest** (Google Fonts, лицензия SIL Open Font
  License 1.1, полная кириллица). Файл `Onest-Variable.ttf` (193 056 байт) и
  лицензия лежат в `apps/desktop/src/assets/fonts`; шрифт собирается внутрь
  приложения и не зависит от внешней сети или CDN.
- Оформление: тёмная палитра приближена к спокойным charcoal-референсам
  (`#15161b` фон, `#202128` панели, `#8b7cf6` единый акцент), убраны яркие
  сине-фиолетовые градиенты и свечения, уменьшены тени, добавлены линейные SVG
  иконки навигации. Светлая тема сохраняет ту же структуру и контраст.
- Навигация: пункты без декоративных эмодзи, активный раздел выделяется
  спокойной подложкой и тонкой полосой акцента. Пункты P6/P7 остаются
  неактивными с плашкой «в разработке».
- Мониторинг: новый `crates/uaw-core/src/system_monitor.rs` и команда
  `p5_system_load`. CPU считается по дельте `GetSystemTimes`, RAM — через
  `GlobalMemoryStatusEx`, свободное место — через `GetDiskFreeSpaceExW` для
  корня UAW, uptime — через `GetTickCount64`; дополнительно показываются
  состояние Ollama на `127.0.0.1:11434` и число активных генераций.
- UI мониторинга: `SystemMonitor.tsx` опрашивает команду каждые 2 секунды,
  показывает карточки CPU/RAM/диска, график за минуту и блок локального
  режима. «Настроить виджеты» скрывает и возвращает разделы; реестр
  `MONITOR_WIDGETS` является точкой расширения. Выбор хранится в
  `localStorage`. Вкладка находится в расширенном режиме.
- Плашки поддержки: служебные подсказки про `branding.ts` заменены нейтральным
  «Реквизиты пока не указаны». Заполнять карту, СБП и кошелёк по-прежнему
  нужно в `SUPPORT.methods`; инструкция осталась комментарием в исходнике.

Проверено:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 78 тестов прошли (67 unit `uaw-core`, включая
  `sample_reports_basic_runtime_information`, плюс 1 application, 2 process и
  8 runtime integration; 1 сетевой тест игнорируется по умолчанию);
- `npm --prefix apps/desktop run build` и `npm --prefix apps/desktop run tauri build` — успешно;
  Release EXE: `target/release/uaw-desktop.exe` (15 851 008 байт);
- headless Edge: `document.fonts.check('14px Onest') === true`, обход всех
  экранов без ошибок консоли, тёмная и светлая темы, конфигуратор виджетов;
- живой запуск Release EXE с временным `UAW_DATA_ROOT` и отладочным портом
  WebView2: вкладка получила реальные значения (CPU 9 %, RAM 48 %, накопитель
  84 %, 16 потоков, uptime 6 д 12 ч, Ollama не запущена, активных генераций 0)
  и отрисовала график без ошибок; окно закрылось штатно.

Ограничения: график GPU не добавлен (нет единого надёжного локального
источника для всех вендоров); первый замер CPU после открытия вкладки пустой,
значение появляется через 2 секунды. Не реализованы каталог моделей, установщик,
офлайн-паки, обновления и автоматический запуск ComfyUI.


## 17. Десять языков интерфейса и новый логотип UAW

- Добавлен `I18nProvider` (`apps/desktop/src/i18n.tsx`) с функцией
  `t(key, vars)` и типизированным списком `LANGUAGES`. Десять словарей по
  340 ключей лежат в `apps/desktop/src/locales/`: `ru`, `en`, `zh`, `hi`,
  `es`, `fr`, `ar`, `pt`, `bn`, `ur`. Украинский намеренно не включён.
  Все словари вычитаны вручную; ключи и подстановки `{name}` совпадают с
  русским источником.
- Выбор языка встроен в тот же контекст на двух экранах: на стартовом
  приветствии (`#install-language`, подпись «Язык при первом запуске») и в
  верхней панели «Настроек». Изменение применяется сразу, сохраняется в
  `localStorage` под ключом `uaw-locale` и переживает перезапуск. Если
  сохранённого выбора нет, используется русский язык.
- Для арабского и урду задаётся `dir="rtl"` и соответствующий `lang`
  (`ar-SA`, `ur-PK`). В CSS боковая полоса активного пункта, границы,
  отступы и позиционирование подсказок переведены на логические свойства,
  чтобы зеркальная раскладка не ломала экраны. Переведены все разделы,
  подтверждения, ошибки, подписи мониторинга, «Поддержать проект» и
  «О программе».
- Новый логотип: `apps/desktop/src/assets/uaw-logo.png` — прозрачный знак
  UAW, полученный из прикреплённого градиентного изображения. Он заменил
  старый буквенный знак в боковой панели, приветствии, пустом чате и шапке
  окна «О программе». На светлой теме знак помещён на тёмную плашку, чтобы
  сохранить контраст. Исходный квадратный градиент
  `uaw-app-icon.png` использован для оконной и системных иконок:
  `icons/32x32.png`, `64x64.png`, `128x128.png`, `128x128@2x.png`,
  `icon.png` и `icon.ico`; они перечислены в `tauri.conf.json`. Линейные
  SVG-иконки навигации оставлены как элементы управления интерфейсом.

Проверено:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 78 тестов (67 unit `uaw-core`, 1 application,
  2 process и 8 runtime integration; один сетевой тест игнорируется);
- `npm --prefix apps/desktop run build` и
  `npm --prefix apps/desktop run tauri build` — успешно; release EXE
  пересобран, Vite предупреждает о размере JS-чанка 523 КБ из-за десяти
  встроенных словарей (не ошибка сборки);
- автоматическая проверка словарей: 10 × 340 ключей, нет пустых строк,
  потерянных или лишних `{placeholder}`, нет служебных маркеров;
- headless Edge с заглушкой IPC: выбор языка на первом экране, RTL для
  арабского и урду, немедленное обновление текста, сохранение после
  перезагрузки, переключение в настройках, английский и китайский — без
  ошибок консоли; в списке ровно 10 языков, украинского нет;
- живой запуск Release EXE: новый значок виден в заголовке окна, логотип и
  селектор языка отрисованы на первом экране, окно закрыто штатно.

Ограничения: динамические строки из Rust/Python (детали движков, диагностика
оборудования, описания компонентов каталога) пока остаются на исходном языке.
На момент раздела 17 отдельного установщика Windows ещё не было, поэтому
выбор языка «при установке» был реализован на экране первого запуска. NSIS-
установщик и встроенный Python добавлены в разделе 18; выбор языка остаётся
на первом экране приложения. Решение зафиксировано в
[ADR-021](../adr/ADR-021-localization-and-branding.md).


## 18. Анимированный бренд, установщик 0.1.0 и подготовка GitHub

- Из присланной анимации `b2e7d66ff1c11f1b639b6717f4335a2.mp4` (640×640, 25 fps,
  6,64 с) оставлены первые 128 кадров (5,12 с). Следующий кадр уже относится к
  чужой финальной заставке и удалён. Посторонняя надпись в нижней части
  кадра закрыта чёрной маской до масштабирования.
- Кадры увеличены Lanczos-фильтром с умеренным `unsharp`, а чёрный фон
  преобразован в прямой альфа-канал. Подготовлены `uaw-splash.webm`
  (720×864, VP9, 5,12 с, 2 847 461 байт) для стартовой загрузки и
  `uaw-mark-loop.webm` (468×468, VP9, 5,12 с, 1 532 765 байт) для эмблемы.
  Оба файла имеют `alpha_mode: 1`; проверено извлечение прозрачного кадра.
- Статичный знак `uaw-logo.png` (820×902), отдельная эмблема `uaw-mark.png`
  и квадратная иконка `uaw-app-icon.png` (1024×1024) собраны из новых
  исходников. Иконки Tauri обновлены в размерах 32, 64, 128, 256, 512 px и в
  многоразмерном `icon.ico`.
- `BrandAnimation.tsx` держит заставку до завершения `bootstrap`, но не менее
  1,5 с, и плавно скрывает её. Эмблема в боковой панели проигрывается после
  запуска и повторяется каждые 60 секунд. При `prefers-reduced-motion` и
  ошибке декодирования используются статичные PNG.
- В словари добавлен ключ `splash.loading`: теперь по 341 ключу на язык.
- Добавлены отдельная release-конфигурация Tauri, `prepare-runtime.ps1`,
  `build-release.ps1`, `tauri.release.conf.json`, `CHANGELOG.md`,
  `CONTRIBUTING.md`, лицензия MIT, CI и release-workflow GitHub.
- `prepare-runtime.ps1` скачивает официальный
  `python-3.13.7-embed-amd64.zip`, сверяет SHA-256
  `F6CCA216A359BE84797CABB54149CE5E062AFB16CC7567EB7FC51CACB2D86B65`
  и добавляет к `._pth` относительный путь к `uaw_orchestrator`.
- Rust-ядро при запуске ищет `python/python.exe` и `orchestrator` в
  `resource_dir()` и передаёт их пути штатным переменным окружения.

Проверено:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 78 тестов прошли; 1 сетевой тест игнорируется;
- Python-оркестратор — 11 тестов; встроенный Python 3.13.7 импортирует
  `uaw_orchestrator` вне репозитория;
- `npm --prefix apps/desktop run build` — успешно; headless Edge прошёл
  стартовую заставку, основные экраны, темы, мониторинг и десять языков без
  ошибок консоли;
- Release EXE и NSIS-установщик пересобраны. Установщик
  `UAW_0.1.0_x64-setup.exe` занимает около 17,7 МиБ;
- живое окно Release EXE: анимация загрузки и основной экран сняты и
  проверены визуально;
- установщик установлен в временную папку вне репозитория. Установленное
  приложение запущено из `%TEMP%` без `UAW_PYTHON_EXECUTABLE` и
  `UAW_ORCHESTRATOR_SOURCE`; окно появилось, журнал содержит `python.ready`
  и `application.ready`, после чего приложение и установщик штатно удалены.

Ограничения: выбор языка в мастере NSIS не передаётся в `uaw-locale` — он
по-прежнему выбирается на первом экране приложения. Нет каталога моделей,
офлайн-паков, обновлений и автоматического запуска ComfyUI. Установщик не
подписан коммерческим сертификатом, поэтому SmartScreen может показать
предупреждение.


## 19. Каталог рекомендованных локальных моделей

- Добавлен `crates/uaw-core/src/ollama_models.rs`: каталог Qwen2.5 1.5B,
  3B, 7B и 14B, консервативная рекомендация по измеренным RAM и дискретной
  VRAM, список установленных тегов через loopback `GET /api/tags` и
  потоковая загрузка через `POST /api/pull`.
- Загрузка принимает только теги каталога, разбирает NDJSON с ограничением
  строки 1 МиБ, сообщает этап, объём и процент и возвращает ошибки HTTP в
  ограниченном виде. Прокси и перенаправления отключены.
- `ModelPullRegistry` запрещает две загрузки одного тега и передаёт каждой
  операции отдельный атомарный флаг отмены. После завершения токен
  освобождается.
- В Tauri добавлены команды `p1_ollama_model_catalog`,
  `p1_ollama_model_pull` и `p1_ollama_model_pull_cancel`; прогресс приходит
  событием `uaw://model-pull-progress`.
- Новый компонент `apps/desktop/src/OllamaModels.tsx` используется в стартовом
  мастере и разделе «Подключение и модели». Рекомендованная модель показана
  основной кнопкой, остальные — в раскрывающемся списке. Для установленной
  модели доступна кнопка «Использовать». Во время загрузки видны этап,
  объём, процент и отмена.
- Провайдер Ollama включается только после появления модели и успешной
  проверки `p1_test_provider`; выбранный тег сохраняется как модель по
  умолчанию. Если моделей нет, провайдер остаётся выключенным.
- Во все десять словарей добавлены 23 ключа: теперь по 364 ключа на язык.
  Подсказка про ручную команду `ollama pull llama3.2` заменена сценарием
  автоматического подбора и загрузки.
- Решение и ограничения зафиксированы в
  [ADR-022](../adr/ADR-022-recommended-local-models.md).

Проверено:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` — успешно;
- `cargo test --workspace` — 87 тестов прошли (76 unit `uaw-core`, 1
  application, 2 process, 8 runtime integration); один сетевой тест
  игнорируется. Mock HTTP-тесты покрывают рекомендацию, завершение потока,
  отмену между строками и HTTP-ошибку;
- Python-оркестратор — 11 тестов;
- `npm --prefix apps/desktop run build` — успешно; словари синхронизированы
  (10 × 364 ключа, одинаковые `{placeholder}`);
- headless Edge: рекомендация, выбор Qwen2.5 7B, прогресс 42 %, отмена,
  повторная загрузка, открытие чата с `qwen2.5:7b`, включение уже
  установленной Qwen2.5 3B — без ошибок консоли; общий обход экранов, тем,
  мониторинга, десяти языков и RTL также прошёл;
- NSIS-установщик `UAW_0.1.0_x64-setup.exe` — 18 601 246 байт (17,74 МиБ),
  SHA-256 `9087e7c6267c1b49de116a10b189691bc37d3b543daa13c7bd71a99674eae4ea`;
  установка во временную папку, встроенные Python/оркестратор, запуск окна,
  записи `application.ready`/`python.ready` и удаление подтверждены.

Ограничения: на машине сборки Ollama отсутствует, поэтому реальная загрузка
весов и реальный локальный ответ не проверялись. Потоковый протокол проверен
mock HTTP-сервером, интерфейс — заглушкой IPC. Каталог закрепляет теги, а
проверку SHA-256 слоёв выполняет Ollama; фиксация digest манифеста, офлайн-
пакеты, обновление каталога и откат пока не реализованы.
