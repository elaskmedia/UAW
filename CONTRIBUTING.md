# Участие в разработке UAW

Спасибо за интерес к проекту. Перед отправкой изменений убедитесь, что они сохраняют локальную модель безопасности и не добавляют секреты в репозиторий.

## Локальная проверка

На Windows 11 x64 нужны Rust из `rust-toolchain.toml`, Node.js из `.nvmrc` и Python 3.13.

```powershell
npm ci --prefix apps/desktop
npm --prefix apps/desktop run build
python -m unittest discover -s apps/orchestrator/tests -v
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Установщик со встроенным Python собирается командой:

```powershell
./scripts/build-release.ps1
```

Скрипт скачивает официальный переносимый Python 3.13.7, сверяет закреплённый SHA-256 и создаёт `UAW_<version>_x64-setup.exe` в `target/release/bundle/nsis`, где версия берётся из `apps/desktop/src-tauri/tauri.conf.json`.

## Правила изменений

- API-ключи и пользовательские данные никогда не коммитятся.
- Новые внешние ссылки должны использовать HTTPS и закреплённые контрольные суммы.
- Интерфейсные строки добавляются во все десять словарей `apps/desktop/src/locales`.
- Изменения поведения Rust Core должны сопровождаться тестами. Сетевые тесты остаются явно помеченными `ignored`.
- В pull request кратко опишите изменение и перечислите выполненные проверки.
