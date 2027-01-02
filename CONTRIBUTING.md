# Участие в разработке UAW

Спасибо за интерес к проекту. Перед отправкой изменений убедитесь, что они сохраняют локальную модель безопасности и не добавляют секреты в репозиторий.

## Устройство проекта

- `apps/desktop` — интерфейс Tauri 2 на React и TypeScript.
- `apps/desktop/src-tauri` — слой Tauri: команды, события, супервизор и мост к ядру.
- `crates/uaw-core` — Rust Core: процессы, разрешения, хранилище, оборудование, установка компонентов, обновление и проверка моделей.
- `apps/orchestrator` — Python-оркестратор: планирование, маршрутизация моделей, инструменты и проверка результатов.
- `docs` — требования, архитектура, ADR, отчёты и руководство пользователя.

Подробности: [архитектура](docs/ARCHITECTURE.md), [требования](docs/SRS.md), [план репозитория](docs/REPOSITORY_PLAN.md), [ADR](docs/adr/).

## Локальная проверка

На Windows 11 x64 нужны Rust `1.100.1` из `rust-toolchain.toml`, Node.js из `.nvmrc` и Python 3.13.

```powershell
npm ci --prefix apps/desktop
npm --prefix apps/desktop run build
python -m unittest discover -s apps/orchestrator/tests -v
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Браузерная проверка интерфейса использует установленный Microsoft Edge или Chromium и не требует загрузки npm-пакетов:

```powershell
node scripts/ui-g-browser-check.mjs --screenshots target/ui-g-screens
```

При необходимости путь к браузеру задаётся переменной `UAW_BROWSER_PATH`. Сценарий проверяет размеры окна от 1366×768 до 640×480, светлую и тёмную темы, высокий контраст, спокойное движение, десять языков, арабский и урду RTL, фокус, очередь, композитор, панели своих моделей и отсутствие ошибок консоли.

Живой smoke-тест управления ПК запускает Playwright на loopback-странице и Windows UI Automation на локальном WinForms-окне:

```powershell
python -m pip install -r apps/orchestrator/requirements-p6.txt
python scripts/p6-live-smoke.py
```

Путь к интерпретатору можно задать переменной `UAW_PYTHON_EXECUTABLE`. Четыре сетевых smoke-теста Rust помечены `ignored` и запускаются отдельно.

## Сборка установщика

Полный установщик со встроенным Python собирается одной командой:

```powershell
./scripts/build-release.ps1
```

Скрипт скачивает официальный переносимый Python 3.13.7, сверяет закреплённый SHA-256, копирует оркестратор, устанавливает закреплённые адаптеры P6 из `apps/orchestrator/requirements-p6.txt` и запускает Tauri NSIS-сборку. Результат появится в `target/release/bundle/nsis/UAW_<version>_x64-setup.exe`; там же создаются `.exe.sig`, `latest.json` и `SHA256SUMS.txt`. Версия берётся из `apps/desktop/src-tauri/tauri.conf.json` и должна совпадать с версиями Cargo- и npm-пакетов, `branding.ts`, Python-оркестратора и заметками `docs/RELEASE_NOTES_<version>.md`.

Локально скрипт берёт ключ обновления из `secrets/uaw-updater.key`, а пароль из `secrets/uaw-updater.key.password`, либо из переменных `TAURI_SIGNING_PRIVATE_KEY` и `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Параметры `-SigningKey`, `-SigningKeyPasswordFile`, `-UpdateBaseUrl` и `-ReleaseNotes` переопределяют их. Папка `secrets` не коммитится.

Workflow `.github/workflows/release.yml` запускается по тегу `v*` или вручную, собирает установщик и прикрепляет четыре артефакта к GitHub Release. Заметки к выпуску берутся из `docs/RELEASE_NOTES_<version>.md`. Для выпуска через GitHub Actions задайте секреты `TAURI_SIGNING_PRIVATE_KEY` и `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.

## Как разобрать отчёт об ошибке

Пользователь прикладывает к GitHub Issue отчёт UAW: Markdown для чтения и JSON той же структуры (`schema_version: 1`). Отчёт создаётся локально и публикуется только вручную. Не просите пользователя присылать журналы целиком, содержимое чатов или ключи: для воспроизведения достаточно кода события, версии, шагов и приложенного отчёта.

Порядок работы: откройте комментарий (`gh issue view <номер>` или API `repos/elaskmedia/UAW/issues/<номер>/comments`), возьмите из отчёта код события и время, найдите событие в `events`, затем соответствующий вызов в коде по строке `logger.log(..., "<event>", ...)`. Сопоставьте состояние компонента и ближайшие события, сформулируйте причину и исправьте её в источнике. Добавьте регрессионный тест, который падает до исправления и проходит после, а затем запишите изменение в `CHANGELOG.md` и заметки следующей версии. Если в отчёте не хватает данных, добавьте безопасное служебное поле в сборщик и тест на отсутствие секретов; не ослабляйте очистку ради диагностики. Формат и приватность зафиксированы в [ADR-046](docs/adr/ADR-046-local-error-diagnostics.md).

## Правила изменений

- API-ключи и пользовательские данные никогда не коммитятся. Папка `secrets/` и пользовательские неотслеживаемые файлы остаются вне Git.
- Новые внешние ссылки должны использовать HTTPS и закреплённые контрольные суммы.
- Интерфейсные строки добавляются во все десять словарей `apps/desktop/src/locales`.
- Изменения поведения Rust Core должны сопровождаться тестами. Сетевые тесты остаются явно помеченными `ignored`.
- Пользовательские тексты и руководство должны оставаться простыми: все функции для нового пользователя доступны из интерфейса, без терминала и ручной правки конфигов.
- В pull request кратко опишите изменение и перечислите выполненные проверки.

