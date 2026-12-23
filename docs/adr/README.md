# Архитектурные решения (ADR)

- [ADR-001](ADR-001-platform-windows-first.md) — Windows 11 x64 как первая платформа.
- [ADR-002](ADR-002-desktop-stack.md) — Tauri 2, React, TypeScript и Rust Core.
- [ADR-003](ADR-003-python-orchestrator.md) — отдельная Python-служба Orchestrator.
- [ADR-004](ADR-004-explicit-cloud-local-modes.md) — явные режимы Cloud и Local без скрытого fallback.
- [ADR-005](ADR-005-separate-user-data-root.md) — отдельное хранилище моделей и пользовательских данных.
- [ADR-006](ADR-006-online-offline-packages.md) — онлайн-установщик и автономные пакеты.
- [ADR-007](ADR-007-rust-python-ipc.md) — JSON-RPC 2.0 поверх stdin/stdout как основной транспорт Rust Core ↔ Python Orchestrator.
- [ADR-008](ADR-008-infrastructure-only-p0.md) — P0 является исключительно инфраструктурным этапом без пользовательских AI-функций.
- [ADR-009](ADR-009-trust-and-process-boundaries.md) — граница доверия и управление деревом дочерних процессов.
- [ADR-010](ADR-010-minimal-p0-ipc-contract.md) — минимальный JSON-RPC-контракт P0 поверх stdio.
- [ADR-011](ADR-011-p0-security-boundaries.md) — минимальные границы файловой, сетевой и информационной безопасности P0.
- [ADR-012](ADR-012-sqlite-and-storage.md) — SQLite, миграции и логические ссылки на файловые ресурсы.
- [ADR-013](ADR-013-p0-build-toolchain.md) — закреплённый Windows toolchain и воспроизводимая сборка P0.
- [ADR-014](ADR-014-p1-p2-application-boundaries.md) — P1-чат, DPAPI, явный router и границы базового Tool Gateway.
- [ADR-015](ADR-015-p2-p3-adapter-expansion.md) — P2 MCP/задачи и P3 документы, внешние адаптеры без обхода разрешений.
- [ADR-016](ADR-016-p2-hardening-and-recovery.md) — MCP limits/lifecycle, нативное подтверждение, handle-проверка и восстановимые задачи.
- [ADR-017](ADR-017-hardware-detection-sources.md) — независимые источники Hardware Detection, DXGI и `GlobalMemoryStatusEx`, частичные результаты и ограничения VRAM.
- [ADR-018](ADR-018-hardware-profile-guidance.md) — консервативная рекомендация Lite/Balanced/Performance, ручной Advanced и сохранение выбора профиля.
