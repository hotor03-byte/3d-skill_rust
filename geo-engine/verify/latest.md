# Отчёт проверки geo-engine

- Сгенерирован: 2026-12-10T09:53:34+00:00
- Итог: ПРОШЛО (ok 10, failed 0, skipped 2)
- Git: да, коммит fc5daf8, изменённых файлов 17

| Проверка | Статус | Код | Время, с | Примечание |
| --- | --- | --- | --- | --- |
| cargo fmt | ok | 0 | 0.2 |  |
| cargo clippy | ok | 0 | 0.2 |  |
| cargo test | ok | 0 | 3.9 | nextest не установлен — используется cargo test |
| cargo build --release | ok | 0 | 0.1 |  |
| geo-engine self-test | ok | 0 | 0.0 |  |
| python -m py_compile | ok | 0 | 0.1 |  |
| python unittest | ok | 0 | 0.1 |  |
| MCP self-test | ok | 0 | 0.2 |  |
| реальные 3MF | ok | 0 | 9.4 |  |
| Blender headless | ok | 0 | 2.5 |  |
| cargo deny | skipped |  | 0.0 | cargo-deny не установлен |
| cargo audit | skipped |  | 0.0 | cargo-audit не установлен |

## Версии инструментов

- cargo: cargo 1.100.1 (3acc79c0c 2026-11-05)
- rustc: rustc 1.100.1 (20ddd0171 2026-11-25)
- python: Python 3.13.15
- git: git version 2.56.0.windows.2
- nextest: error: no such command: `nextest`
- deny: error: no such command: `deny`
- audit: error: no such command: `audit`
- llvm-cov: error: no such command: `llvm-cov`
- blender: Blender 5.2.3 LTS
