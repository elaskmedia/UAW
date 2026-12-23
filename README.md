# Universal AI Workstation (UAW)

**Персональная универсальная AI Workstation для Windows с явными режимами Cloud и Local.**

UAW проектируется как настольное приложение с единым чатом, которое координирует языковые модели, генерацию изображений/видео/музыки, офисные документы, 3D/CAD, браузер и управление программами Windows через модульные адаптеры.

## Зафиксированная база

- Первая платформа: Windows 11 x64.
- Desktop UI: Tauri 2 + React + TypeScript.
- Rust Core: процессы, разрешения, хранилище, оборудование и установщик.
- Python Orchestrator: планирование, маршрутизация моделей, инструменты и проверка результатов.
- Два явных режима Cloud и Local; Local не переключается на облако автоматически.
- Отдельный пользовательский корень хранения моделей и проектов.
- Онлайн-установщик плюс Full и Custom Offline Pack.
- Модульные движки через версионируемый Tool Gateway.

## Документация

- [`docs/SRS.md`](docs/SRS.md) — детализированное техническое задание.
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — архитектура процессов и модулей.
- [`docs/REPOSITORY_PLAN.md`](docs/REPOSITORY_PLAN.md) — структура монорепозитория, зоны ответственности и CI.
- [`docs/ROADMAP.md`](docs/ROADMAP.md) — MVP и этапы разработки.
- [`docs/INSTALLER.md`](docs/INSTALLER.md) — онлайн-установка и автономные пакеты.
- [`docs/SECURITY.md`](docs/SECURITY.md) — границы доверия, разрешения и проверки безопасности.
- [`docs/adr/`](docs/adr/) — записи архитектурных решений.
- [`ADR-008`](docs/adr/ADR-008-infrastructure-only-p0.md) — границы и критерии завершения инфраструктурного P0.
- [`ADR-009`](docs/adr/ADR-009-trust-and-process-boundaries.md)—[`ADR-013`](docs/adr/ADR-013-p0-build-toolchain.md) — граница доверия, минимальный IPC, безопасность, SQLite и воспроизводимая Windows-сборка P0.
- [`ADR-019`](docs/adr/ADR-019-untrusted-helper-sandbox.md) — sandbox MCP-серверов и внешних движков: restricted LUA token, Low integrity level, Job Object с UI-ограничениями.
- [`docs/P0_READINESS.md`](docs/P0_READINESS.md) — история предложений и вопросов, часть которых закрыта ADR-009—ADR-013.
- [`docs/reports/P0_IMPLEMENTATION_REPORT.md`](docs/reports/P0_IMPLEMENTATION_REPORT.md) — результаты реализации, проверок и smoke-теста P0.

## Текущее состояние

Инфраструктурный P0 реализован и проверен. Поверх него реализован рабочий вертикальный срез P1: чат с сохраняемой историей, потоковая генерация, явные Local/Cloud режимы, Model Router без автоматического fallback, OpenAI-compatible API, Ollama, настройки генерации, системные инструкции, текстовые вложения и DPAPI-шифрование API-ключей.

Реализованы P2-сервисы: Tool Gateway с криптографически случайными одноразовыми подтверждениями и fail-closed журналом намерения, MCP Client/Server по stdio, discovery/call внешних MCP tools, сохраняемый planner, task state, checkpoints, подтверждение шагов и отмена. CLI/HTTP API и восстановление долговременной очереди после сбоя процесса ещё отсутствуют.

В P3 реализованы создание, чтение и текстовая конвертация DOCX, ODT, XLSX, ODS, PPTX, ODP, TXT, Markdown, CSV и ASCII-PDF. Array unicode PDF, rich-форматирование, диаграммы и шаблоны пока не поддерживаются. Setup Center получает RAM через `GlobalMemoryStatusEx`, GPU через DXGI с CIM-дополнением драйверов, а CPU и накопители через независимые CIM-запросы по [ADR-017](docs/adr/ADR-017-hardware-detection-sources.md). Он формирует консервативную рекомендацию Lite/Balanced/Performance и сохраняет ручной выбор Advanced по [ADR-018](docs/adr/ADR-018-hardware-profile-guidance.md). Добавлены адаптеры ComfyUI (loopback), FFmpeg, Blender и FreeCADCmd; они работают только с реально установленным движком. P1/P2/P3 не означают завершения продукта: Windows UI Automation, Playwright, очереди/история медиагенерации, подписанный каталог, installer, Full/Custom Offline Packs, обновление и rollback ещё не реализованы.

Фактические результаты и ограничения приведены в [отчёте P1/P2](docs/reports/UAW_FINAL_IMPLEMENTATION_AND_AUDIT.md). Исходный [отчёт P0](docs/reports/P0_IMPLEMENTATION_REPORT.md) сохранён как исторический документ.

Архитектурная база в [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) утверждена как целевая архитектура UAW. Каноническим источником требований является [`docs/SRS.md`](docs/SRS.md); `docs/UAW_SRS_Architecture_0.1.docx` является экспортной версией и может отставать от Markdown-источника.

Разработка началась с P0 по [ADR-008](docs/adr/ADR-008-infrastructure-only-p0.md). Реализация P2/P3 и внешних адаптеров зафиксирована в [ADR-015](docs/adr/ADR-015-p2-p3-adapter-expansion.md), hardening MCP, подтверждений, файловых handle, checksum миграций и recovery — в [ADR-016](docs/adr/ADR-016-p2-hardening-and-recovery.md). MCP-серверы и внешние движки изолированы restricted LUA-токеном и Low integrity level в [ADR-019](docs/adr/ADR-019-untrusted-helper-sandbox.md). Следующая незавершённая граница — AppContainer/сетевая изоляция, полноценные форматы документов, автоматизированное управление ПК/браузером и дистрибуция.

## Интерфейс и первый запуск

Экран приветствия при первом запуске предлагает подключить ИИ в один клик: кнопка «Подключить Ollama» находит локальную Ollama, проверяет соединение и выбирает установленную модель, а блок «Облачные модели» содержит пресеты OpenAI, OpenRouter, DeepSeek и Groq с проверкой ключа. Пока ни один провайдер не включён, мастер остаётся на экране и показывает подсказки при ошибке. API-ключи хранятся под Windows DPAPI.

Обычный режим интерфейса содержит «Чат», «Подключение и модели» и «Настройки». Переключатель «Расширенный режим» внизу боковой панели открывает «Инструменты и MCP», «Документы» и «Оборудование и движки». Тема переключается между тёмной и светлой.

Контакты автора, описание и условия стоимости для окна «О программе», а также реквизиты для окна «Поддержать проект» (карта, СБП, USDT TRC-20) задаются в одном файле `apps/desktop/src/branding.ts`. Сейчас в нём заполнен только email; остальные способы поддержки включаются заполнением поля `details`.

Автоматическая загрузка и установка Ollama и внешних движков пока не реализована: мастер и Setup Center проверяют их наличие и показывают ссылку.

## Первая контрольная точка — завершение P0

P0 считается завершённым после успешной сборки Windows 11 x64, запуска Rust Core из Desktop, запуска и контроля Python Runtime из Rust Core, минимального JSON-RPC 2.0 обмена через stdin/stdout по ADR-007 и ADR-010, работы SQLite и миграций, валидации конфигурации, структурированного логирования, работы Process Manager, прохождения security-тестов и unit/integration tests. Автоматический перезапуск Python в P0 не требуется и не реализуется.

Чат, AI-провайдеры, Model Router, генерация документов, изображений, видео и аудио, Setup Center и Offline Packs в P0 не входят. Их разработка и приёмка относятся к P1 и последующим этапам согласно [Roadmap](docs/ROADMAP.md).

## Лицензирование

Лицензия собственного кода UAW должна быть выбрана владельцем проекта до публикации исходников. Каждый сторонний движок, вес модели, плагин и workflow проверяется отдельно. Не включайте веса в автономные пакеты, пока не подтверждено право на распространение.
