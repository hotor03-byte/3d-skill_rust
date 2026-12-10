---
tags: [codemap, geo-engine, rust, blender, python]
updated: 2026-12-10
versions: { geo-engine: "0.11.0", blender_addon: "0.14.0", mcp_protocol: "2024-11-05" }
---
# Карта кода: geo-engine и Blender-аддон

Проект: `C:\Users\user\Documents\3D_integrazia_s_rust`.
Ядро: `geo-engine/` (Cargo-крейт, edition 2024, Rust 1.100.1).
Смысл: тяжёлая геометрия (миллионы треугольников) вынесена из Python в Rust-бинарник с JSON-контрактом; Blender, CLI, MCP и Python-клиент - клиенты этого бинарника.

## 1. Границы и поток данных

```
Blender-аддон (bpy) ─┐
MCP-сервер (stdio)  ─┼─► geo-engine.exe (CLI + JSON) ─► report.json / batch.json / sdf-отчёт / plate.3mf
Python-клиент       ─┘        stl_io · tobj · roxmltree · zip
CI / руками                   parry3d (BVH) · rayon
```

Rust не загружается внутрь Blender (`cdylib`/PyO3 нет): аддон пишет временный STL и запускает процесс. Это снимает вопрос ABI и GPL-совместимости. Blender - редактор и UI, Bambu Studio/Orca - слайсер, физическая печать не автоматизируется.

## 2. Быстрые команды

```powershell
cd C:\Users\user\Documents\3D_integrazia_s_rust\geo-engine
python tools\verify_all.py           # весь список ниже одной командой + отчёт в verify\
python tools\verify_all.py --quick   # без release-сборки, реальных 3MF и Blender
```

`verify_all.py` пишет `verify/latest.json`, `verify/latest.md` и строку в
`verify/history.jsonl`; необязательные проверки (Blender, реальные модели,
`cargo deny`/`audit`/`llvm-cov`) помечаются как `skipped`, а не как успех.

Отдельные шаги, если нужны по отдельности:

```powershell
cargo fmt --all -- --check
cargo test --locked                  # 57 unit + 33 CLI + 8 regression
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked       # target\release\geo-engine.exe
.\target\release\geo-engine.exe self-test
python mcp\self_test_client.py       # после release-сборки
python tools\verify_real_3mf.py      # 5 реальных 3MF, независимая сверка
```

Временные каталоги тестов - внутри проекта: `geo-engine/target/test-tmp` (не системный temp).

## 3. Файлы: строки и роль

### Rust

| Файл | Строк | Роль |
|---|---:|---|
| `src/main.rs` | 1603 | clap-CLI, профиль проверки (`--profile`), атомарная запись отчётов, сборка отчёта, правила issue-кодов, сводка в stderr, convert, export-3mf (включая `--jobs`), self-test |
| `src/mesh.rs` | 505 | `Mesh`, `LoadedMesh`, `BBox`; загрузка STL/OBJ, запись STL, bbox, объём и центр масс в f64 от центра габарита, площадь, сварка, чистка, валидация, тестовый куб |
| `src/three_mf.rs` | 1005 | 3MF: ZIP/XML, единицы, build items, компоненты, внешние model parts, трансформации, лимиты (включая число разворачиваемых объектов); `ExportObject`, `ExportPlate`, атомарный `write_package`, `write_model_settings`, `xml_escape` |
| `src/glb.rs` | 900 | glTF 2.0/GLB: JSON/GLB-чанки (неизвестные пропускаются), буферы читаются один раз, запрет выхода за каталог модели, accessors в u128, TRS и матрицы узлов, метры → мм, флип winding |
| `src/topology.rs` | 203 | рёбра, non-manifold, дубли, согласованность обхода, DSU-оболочки, эйлер, инверсия объёма, `analyse_bodies_flags` |
| `src/thickness.rs` | 399 | BVH parry3d, лучи из центров граней внутрь (с поправкой на удалённость от нуля и вывернутость), перцентили, гистограмма, агрегация по телам, `per_triangle` (карта толщин) |
| `src/orient.rs` | 280 | 24 осевые ориентации, площадь нависаний с учётом стола, габарит, вписывание в стол, score, контракт матрицы |
| `src/sdf.rs` | 1266 | SDF-примитивы, smin/smax, рамка поля, surface nets, связность, экспорт STL, лимиты трубки и решётки |
| `src/report.rs` | 186 | serde-структуры всех JSON-контрактов (report/batch/sdf/thin-map); единственный источник схем |
| `tests/cli.rs` | 1097 | 33 сквозных теста CLI (STL/OBJ/3MF/glTF, convert, export-3mf и `--jobs`, batch, SDF, thin-map, коды возврата) |
| `tests/regression.rs` | 304 | 8 тестов регрессионного корпуса: битые входы, SDF-спецификации, профили, задания `--jobs`, дальние и вывернутые модели, дубли имён экспорта |

`main.rs` в корне рабочей папки - историческая копия `geo-engine/src/main.rs`, отдельной точкой сборки не является. Код не дублировать.

### Python, MCP, инструменты

| Файл | Строк | Роль |
|---|---:|---|
| `python/geo_client.py` | 483 | `GeoEngine` (обёртка CLI), `GeoError`, `summary`, `codes`, `assert_printable`, `convert`, `export_3mf` (`paths` или `plates`), `profile`, `compare_with_trimesh` (объём, площадь, габарит) |
| `python/test_geo_client.py` | 59 | 4 unittest-теста golden-сравнения с mock-trimesh, без внешней зависимости |
| `mcp/geo_engine_mcp.py` | 829 | stdio MCP-сервер, JSON-RPC 2.0, строгие схемы report/SDF, инструменты `geo_check`, `geo_check_batch`, `geo_convert`, `geo_export_3mf` (`paths` или `plates`), `geo_sdf`, `geo_self_test` |
| `mcp/self_test_client.py` | 341 | end-to-end проверка протокола MCP, включая SDF и отклонение чужого ответа, одно- и многопластинный экспорт |
| `blender/geo_engine_addon.py` | 2094 | аддон Blender: настройки, экспорт STL с корректным winding, пакетная проверка, ориентация, постановка на стол, раскладка рядами и на несколько пластин, импорт через ядро, экспорт 3MF, подсветка тонких стенок, ремонт bmesh, N-панель «Geo» |
| `blender/test_addon_headless.py` | 738 | headless-тест аддона в Blender: экспорт, отчёт, ориентация, стол, раскладка, batch, мультипластинный 3MF, подсветка, импорт, экспорт 3MF, ремонт, зеркальный меш и STL fallback (157 проверок) |
| `tools/verify_all.py` | 403 | единая проверка проекта одной командой, включая Python unittest; пишет `verify/latest.json`, `verify/latest.md`, `verify/history.jsonl` |
| `tools/make_regression_fixtures.py` | 245 | генератор регрессионного корпуса `tests/fixtures/regression` |
| `tools/verify_real_3mf.py` | 255 | независимый разбор 3MF через `zipfile` + `ElementTree`, сверка с отчётом Rust; отсутствующие модели — SKIP |
| `tools/bench_vs_python.py` | 494 | сравнение этапов Rust и NumPy/trimesh-базлайна |
| `tools/bench_sdf.py` | 294 | сравнение SDF-поля и мешинга с NumPy/scikit-image |
| `examples/make_test_models.py` | 202 | генераторы фикстур STL/3MF |

Фикстуры: `examples/unit_cube.3mf`, `external_cube.3mf`, `touching_cubes.3mf`, `thin_shell.stl`, `sparse_thin_wall.stl`, `torus.stl`, `cube.gltf`, `sdf_sphere_cut.json`, `batch_models.json`; регрессионный корпус — `tests/fixtures/regression` (29 файлов, пересоздаётся `tools/make_regression_fixtures.py`).

## 4. Граф зависимостей модулей

```
main -> glb, mesh, orient, report, sdf, thickness, three_mf, topology
report -> mesh::BBox, orient, thickness, topology
three_mf -> mesh::{LoadedMesh, Mesh}
glb      -> mesh::{LoadedMesh, Mesh}
topology -> mesh::Mesh
thickness-> mesh::Mesh            (+ parry3d, rayon)
orient   -> mesh::{BBox, Mesh}    (+ parry3d)
sdf      -> mesh::Mesh
mesh     -> parry3d, stl_io, tobj, rustc_hash
```

Циклов нет. `mesh.rs` - базовый слой без знаний о форматах; загрузчики форматов зависят от него, но не друг от друга. Диспетчеризация форматов - `mesh::load` (расширение файла).

## 5. CLI

Подкоманды (`src/main.rs:45`):

| Команда | Аргументы | Что делает |
|---|---|---|
| `check` | `--in`, `--out`, `--thin-map`, `CheckOptions` | полный отчёт в stdout или файл; `--thin-map` дополнительно пишет карту толщин |
| `convert` | `--in`, `--out` или `--out-dir`, `--scale`, `--weld`, `--quiet` | STL/OBJ/3MF/GLB/glTF → бинарный STL в мм |
| `check-batch` | `--in` манифест, `--out-dir`, `CheckOptions` | `report-N.json` + `batch.json` |
| `sdf` | `--in`, `--out`, `--report`, `--field-only`, `--min-volume`, `--compact`, `--quiet` | SDF → STL |
| `export-3mf` | `--in` (повторяемый) или `--jobs`, `--out`, `--plate-name`, `--profile`, `--scale`, `--weld`, `--quiet` | модели → 3MF-пакет для Bambu Studio, одна или несколько пластин |
| `bench` | `--in`, `--iters`, `--min-wall` | тайминги load и обработки |
| `self-test` | нет | куб 10 мм, проверка объёма/площади/топологии/толщины/ориентации |

`convert` требует ровно один приёмник: `--out <FILE>` (все тела в один STL) или `--out-dir <DIR>` (`body-N.stl`, по файлу на тело, тела не смешиваются). Пути записанных файлов печатаются в stdout, сводка — в stderr. Коды возврата: `0`/`1`/`2`, кода `3` нет.

`export-3mf` (`ExportArgs` — `src/main.rs:175`, `run_export_3mf` — `src/main.rs:872`) читает каждый вход и пишет один пакет: `[Content_Types].xml`, `_rels/.rels`, `3D/3dmodel.model` (мм, объект на тело, build items без трансформаций) и `Metadata/model_settings.config` (имя, extruder, face_count, одна или несколько пластин с `plater_name` и `model_instance`). `--profile` — готовый JSON `project_settings.config` из Bambu Studio: проверяется, что это JSON-объект, и встраивается без изменений (`Metadata/project_settings.config`). Имена объектов: `<stem>` для файла с одним телом, `<stem>_N` для многотелых. Координаты объектов — из исходного файла/STL. Путь пакета — в stdout, сводка — в stderr. Ошибки профиля/входа — код `1`.

Вместо повторяемого `--in` принимается `--jobs <FILE>` ровно один источник входов. JSON: `{"plates":[{"name":"Пластина 1","objects":[{"path":"part.stl","name":"Деталь","extruder":1}]}]}`. Каждый вход — отдельный объект, `extruder` в диапазоне 1..=16, не более 64 пластин; относительные пути разрешаются от текущего каталога процесса. Так Python/MCP и Blender передают ручную или автоматически рассчитанную мультипластинную раскладку.

`CheckOptions` (`src/main.rs:73`), значения по умолчанию и валидаторы:

| Флаг | По умолчанию | Домен |
|---|---|---|
| `--min-wall` | 0.8 | > 0 |
| `--thin-sample-ratio` | 0.0 | 0..=1 |
| `--bed` | `256x256x250` | 3 положительных числа, разделители `x X , *` |
| `--overhang` | 45 | 0..=90 |
| `--samples` | 1 | 1..=16 |
| `--scale` | 1.0 | > 0 |
| `--weld` | авто | >= 0; авто = `clamp(diag*1e-6, 1e-6, 1e-3)` |
| `--top` | 3 | 1..=24 |
| `--no-orientation` | выкл | флаг |
| `--compact`, `--quiet`, `--fail-on-error` | выкл | флаги |
| `--profile` | нет | JSON-профиль проверки |

`--profile <FILE>` (есть и у `check`, и у `check-batch`) — JSON с теми же полями:
`min_wall`, `thin_sample_ratio`, `bed`, `overhang`, `samples`, `scale`, `weld`,
`top`, `orientation`. Значение профиля применяется только там, где флаг не
задан в командной строке (проверяется `ArgMatches::value_source`); неизвестное
поле (`deny_unknown_fields`) или значение вне домена — ошибка, даже если поле
перекрыто флагом. Не путать с `--profile` у `export-3mf`: там это профиль
печати Bambu.

Коды возврата: `0` - анализ завершён; `3` - анализ завершён, есть ошибки печатаемости и указан `--fail-on-error`; `1` - ошибка чтения/обработки; `2` - ошибка разбора CLI (clap). Для `sdf` коды `0`/`1`/`2`, кода `3` нет.

## 6. JSON-контракты

Единственный источник - `src/report.rs`. Клиент обязан проверить `schema` до разбора. Версия тулзы лежит в `tool_version`.

### `geo-engine/report/v1`

- `input`: `path`, `bytes`, `format`, `units` (всегда `mm`), `source_units`, `unit_scale_to_mm`, `scale_applied`.
- `mesh`: `bodies`, `vertices`, `triangles`, `vertices_after_weld`, `bbox {min,max,size,center}`, `size_mm`, `volume_mm3`, `surface_area_mm2`, `center_of_mass`.
- `topology`: `closed`, `boundary_edges`, `non_manifold_edges`, `duplicate_faces`, `inconsistent_faces`, `shells`, `euler`, `inverted`.
- `thickness`: `method` (`raycast-inward-bvh`), `samples`, `hits`, `misses`, `min_mm`, `p01_mm`, `p05_mm`, `median_mm`, `mean_mm`, `thin_samples`, `thin_ratio`, `threshold_mm`, `histogram` (10 бакетов 0..2·threshold).
- `orientation`: `overhang_angle_deg`, `bed_mm`, `total_area_mm2`, `current_overhang_area_mm2`, `current_overhang_ratio`, `best`, `alternatives[]`.
  - элемент ориентации: `up_axis` (`up +Z`), `matrix` (3x3: строка i - i-я новая ось в исходных координатах, det = +1), `size_mm`, `height_mm`, `footprint_mm2`, `overhang_area_mm2`, `overhang_ratio`, `fits_bed`, `score`.
  - поворот геометрии по отчёту: `p' = matrix^T · p`. Blender собирает матрицу со строками `rows[i][j] = matrix[j][i]`; применять `matrix` как строки нельзя - получится поворот на 90° мимо (проверено headless-тестом).
  - грани, все вершины которых лежат на уровне стола (допуск `diag·1e-4`), нависаниями не считаются: их держит стол. Поэтому у куба на столе `current_overhang_ratio = 0`.
  - `score = 0.65·overhang_ratio + 0.25·height/max_extent + 0.10·footprint/(bed_x·bed_y) + 10, если не влезает`.
- `printability`: `ok` (нет ни одного `error`), `errors`, `warnings`, `issues[] {code, severity, message, hint}`.
- `timings_ms`: `load`, `prepare`, `topology`, `thickness`, `orientation`, `total`.

Коды issue (`src/main.rs:377-518`):

| Код | Уровень | Условие |
|---|---|---|
| `NOT_CLOSED` | error | есть граничные рёбра |
| `NON_MANIFOLD` | error | рёбра с 3+ гранями |
| `INVERTED_NORMALS` | warning | знаковый объём отрицателен |
| `INCONSISTENT_WINDING` | warning | соседние грани обходят ребро в одну сторону |
| `DUPLICATE_FACES` | warning | совпадающие треугольники |
| `MULTIPLE_SHELLS` | info | больше одной оболочки |
| `THICKNESS_UNKNOWN` | warning | все лучи промахнулись |
| `THIN_WALL` | error | `min < min_wall` и `thin_ratio >= thin_sample_ratio` |
| `THIN_WALL_SUSPECT` | warning | `min < min_wall`, но `thin_ratio < thin_sample_ratio` |
| `UNITS_SUSPECT` | warning | максимальный габарит < 1 мм |
| `BED_TOO_SMALL` | error | лучшая ориентация не вписывается в стол |
| `OVERHANG` | info | `current_overhang_ratio > 0.25` |

Порядок `issues` не гарантирован - клиенты смотрят на `code`.

### `geo-engine/batch/v1`

В поле `schema` - `geo-engine/batch/v1`; `summary {total, analyzed, failed, printability_errors}`; `models[] {index, path, status: ok|error, report_path, error, report}`. Ошибка одной модели не останавливает пакет.

### `geo-engine/thin-map/v1`

`--thin-map <FILE>` в `check`. `method`, `threshold_mm`, `samples_per_tri`, `input` и
`bodies[] {body, triangles, values_mm, thin_triangles}`.

- `values_mm[i]` - толщина `i`-го треугольника исходного файла, мм; `null` - вырожденный треугольник или луч без попадания.
- Карта считается на телах после `--scale` и сварки, но **до** `drop_degenerate`/`compact`, поэтому её длина равна `mesh.triangles`, а не числу треугольников после чистки.
- Значение на треугольник - минимум по всем его лучам (`thickness::per_triangle`).
- Тела не смешиваются: `bodies[i]` - `i`-е тело файла.
- На отчёт и код возврата флаг не влияет.

### `geo-engine/sdf/v1`

`spec {path, bytes, step_mm, bounds_mm, operations, min_part_volume_mm3}`; `field {grid, points, applied_operations, touches_border}`; `mesh {vertices, triangles, bbox, size_mm, volume_mm3, surface_area_mm2}` (null при `--field-only`); `output` (null при `--field-only`); `timings_ms {field, mesh, write, total}`.

## 7. Поток `check` (`src/main.rs:297`)

1. `mesh::load` по расширению: STL → одно тело, OBJ → объекты, 3MF → leaf-объекты, GLB/glTF → примитивы.
2. Подготовка каждого тела отдельно: `--scale`, `weld`; при `--thin-map` здесь же считается карта толщин; затем `drop_degenerate(1e-12)`, `compact`. Сварка и чистка никогда не смешивают разные тела.
3. `topology::analyse_bodies` и `thickness::analyse_bodies` - агрегация по телам.
4. `Mesh::combine` - только для габарита, объёма, площади, центра масс и ориентации (без общей сварки).
5. `orient::analyse` по объединённому мешу (если не `--no-orientation`).
6. Правила issue-кодов → `Printability::new` → отчёт.

Толщина: из центра каждого треугольника луч идёт против нормали до первой поверхности; для замкнутого меша это локальная толщина. `--samples > 1` добавляет стратифицированные точки на грани. Открытый меш даёт `misses`, это ожидаемо.

## 7a. Поток `export-3mf` (`src/main.rs:872`)

1. Если задан `--profile`: прочитать файл и проверить, что это JSON-объект (иначе ошибка до записи).
2. Выбрать ровно один источник: повторяемые `--in` (одна пластина) или `--jobs` (готовый список пластин).
3. Каждый вход `mesh::load` → тела; для каждого тела `--scale`, `--weld` (авто `clamp(diag*1e-6, 1e-6, 1e-3)`), `drop_degenerate`, `compact`; пустые тела пропускаются.
4. Имя объекта: `<stem>` при одном теле, `<stem>_N` при нескольких; в `--jobs` задаётся явно.
5. `three_mf::write_package` (`src/three_mf.rs:689`) пишет ZIP: content types, root rels, `3D/3dmodel.model` и `Metadata/model_settings.config`; профиль (если есть) — `Metadata/project_settings.config` байт-в-байт.
6. `xml_escape` (`src/three_mf.rs:668`) экранирует `& < > " '` и выбрасывает управляющие символы; пустой список объектов — ошибка.

## 8. Константы и лимиты

| Где | Константа | Значение |
|---|---|---|
| `three_mf.rs:10-17` | XML одного model part / суммарный XML / rels / треугольники / глубина компонентов / model parts / разворачиваемые объекты | 256 МиБ / 512 МиБ / 1 МиБ / 5 000 000 / 64 / 256 / 1 000 000 |
| `glb.rs:13-19` | JSON / треугольники (на файл) / буфер / суммарно буферы / глубина узлов / magic-чанки | 16 МиБ / 5 000 000 / 256 МиБ / 512 МиБ / 64 / `JSON`, `BIN` (неизвестные пропускаются) |
| `sdf.rs:14-20` | `FAR` / `MAX_POINTS` / `MAX_SEGMENTS` / `MAX_TUBE_POINTS` | 50.0 / 64 000 000 / 1024 / 10 000 |
| `orient.rs` | число ориентаций | 24 (det = +1) |
| `thickness.rs` | гистограмма | 10 бакетов от 0 до `2·threshold` |

Дополнительно: NaN/Infinity и неверные индексы отклоняются до BVH (`mesh::validate`). 3MF: внешние model parts обязаны иметь те же единицы, что основной файл. SDF: тело не должно касаться границы поля и должно быть одной связной деталью (полости допустимы).

## 9. Тесты: 57 unit + 33 CLI + 8 regression

| Файл | Кол-во | Что покрыто |
|---|---:|---|
| `src/glb.rs` | 8 | GLB-куб в мм, base64, обязательные расширения, версия, ортонормальность матрицы, неизвестный чанк, огромный `count`, буфер вне каталога |
| `src/main.rs` | 5 | парсеры `--bed`, числовых флагов и доменов, атомарная замена и очистка временного файла при ошибке |
| `src/mesh.rs` | 6 | объём/площадь куба, сварка дублей, отказ NaN, отказ неверных индексов, объём/центр и сварка вдали от нуля |
| `src/orient.rs` | 4 | устойчивая ориентация куба, брусок ложится на большую грань, нависание над столом, контракт матрицы JSON |
| `src/sdf.rs` | 14 | поле сферы, объём сферы, smin, вычитание, граница поля, отдельные части, разбор спецификации, `tube`, Catmull, лимит сетки и переполнение решётки, радиус и сегменты трубки |
| `src/thickness.rs` | 8 | толщина куба, тонкая пластина, касающиеся тела без нулевой толщины, `per_triangle` по числу треугольников и `None` на вырожденном, дальние координаты, вывернутое тело, пустое тело |
| `src/three_mf.rs` | 10 | вложенные компоненты/единицы/трансформации, внешний model part, отказ неверных данных, запись пакета и чтение его загрузчиком, Bambu-метаданные и профиль, две пластины с экструдерами, экранирование XML, диапазон `id`, пустой список объектов, атомарная замена пакета |
| `src/topology.rs` | 3 | закрытый куб, открытый меш, касающиеся тела без non-manifold |
| `tests/cli.rs` | 33 | см. ниже |
| `tests/regression.rs` | 8 | регрессионный корпус: битые STL/OBJ/3MF/glTF, SDF-спецификации, профили, задания `--jobs`, дальние и вывернутые модели, дубли имён экспорта |

CLI-тесты (`tests/cli.rs`): `check_3mf_emits_millimetre_report`, `check_external_3mf_part_emits_report`, `touching_3mf_bodies_remain_topologically_separate`, `sparse_thin_wall_is_error_by_default`, `sparse_thin_wall_below_ratio_becomes_warning`, `thin_sample_ratio_is_validated`, `strict_mode_returns_three_but_still_emits_report`, `default_mode_separates_analysis_from_printability_exit`, `invalid_bed_is_a_cli_error`, `non_finite_obj_is_rejected_without_panic`, `batch_continues_after_processing_error`, `batch_strict_mode_returns_three_for_printability_errors`, `batch_default_mode_separates_analysis_from_printability_exit`, `check_gltf_reports_millimetres`, `convert_3mf_writes_millimetre_stl`, `convert_gltf_writes_millimetre_stl`, `convert_out_dir_keeps_bodies_separate`, `convert_applies_scale`, `convert_requires_exactly_one_target`, `convert_rejects_unsupported_format`, `export_3mf_round_trips_through_check`, `export_3mf_merges_inputs_and_embeds_profile`, `export_3mf_rejects_broken_profile_and_missing_input`, `thin_map_keeps_source_triangle_order`, `thin_map_marks_thin_triangles`, `sdf_writes_stl_from_spec`, `sdf_output_stl_passes_check`, `sdf_field_only_skips_meshing`, `sdf_without_out_or_field_only_is_an_error`, `sdf_rejects_body_touching_border`, `sdf_rejects_separate_parts`, `export_3mf_jobs_writes_two_plates_and_extruders`, `export_3mf_rejects_bad_jobs_and_two_sources`.

Аддон: `blender/test_addon_headless.py` — 157 проверок под Blender 5.2 (`--background`), в `cargo test` не входит. MCP self-test отдельно проверяет SDF-контракт и отклонение чужого ответа, `paths` и `plates`, включая четыре объекта и два экструдера. Python unittest запускает 4 теста без установки trimesh.

## 10. Python-слой

`GeoEngine` (`python/geo_client.py:34`) - dataclass с путём к бинарнику и таймаутом:

- `check(path, **params)` - возвращает dict отчёта; `thin_map=` пишет карту толщин;
- `check_batch(manifest, out_dir, orientation=False)` - возвращает `batch.json`, не теряет манифест при ошибках отдельных моделей;
- `convert(path, out=..., out_dir=..., scale=..., weld=...)` - возвращает список записанных STL; ровно одно из `out`/`out_dir`;
- `export_3mf(paths=None, out=..., plates=None, plate_name=..., profile=..., scale=..., weld=...)` - пишет 3MF для Bambu Studio, возвращает `Path`; ровно один из `paths`/`plates`, проверяет входы и профиль до запуска;
- `self_test()`;
- статические: `is_printable`, `errors`, `codes`, `assert_printable(rep, allow=...)`, `summary(rep)`;
- `compare_with_trimesh(path, rep, tol)` - golden-проверка миграции.

`check` принимает код `3` при `fail_on_error=True`; это не ошибка клиента.

Правила MCP: бинарник ищется как `GEO_ENGINE_BIN` → `<repo>/target/release/geo-engine[.exe]` → `PATH`; таймаут `GEO_ENGINE_TIMEOUT` (300 с). Коды `0` и `3` - успешный анализ, остальное - `isError`. stdio - newline-delimited JSON-RPC, stdout только UTF-8.

## 11. Blender-аддон 0.14

Файл `blender/geo_engine_addon.py` (2094 строк), `bl_info` 0.14.0, Blender 3.6+, N-панель «Geo». Headless-тест: `blender/test_addon_headless.py` (738 строк, 157 проверок).

Реализовано:

1. `world_geometry` - общий помощник: `evaluated_get(depsgraph)` (модификаторы применены), мировые координаты, `loop_triangles`, numpy `foreach_get`; без `bpy.ops`. При отрицательном детерминанте матрицы переворачивает winding, чтобы зеркальный объект не становился вывернутым. Используется и экспортом STL, и постановкой на стол.
2. `export_object_stl` - бинарный STL пишется напрямую из numpy-массивов (`_write_binary_stl`), нормаль считается на грань.
3. `GEO_PG_settings` - `exe`, `min_wall`, `thin_ratio`, `overhang`, `samples`, `top_n`, `orientation`, `max_triangles`, `bed_x/y/z`, `layout_gap`, `layout_margin`, `layout_rotate`, `layout_orient`, `place_mode`, `weld_mm`, `fill_mode`, `recalc_normals`, `drop_loose`, `drop_duplicates`, `auto_check`, `export_plate`, `export_multi_plate`, `export_profile`.
4. `run_checks` (`geo.check_print`) - **один** вызов `check-batch` на все выделенные объекты: манифест `models.json` с именами `obj_N.stl` во временном каталоге, `--out-dir reports`, чтение `batch.json`, проверка числа элементов, `report["_object"] = obj.name`; принимаются коды `0`/`1`/`3`, ошибки отдельных моделей попадают в `failures`. Флаги те же: `--min-wall`, `--thin-sample-ratio`, `--overhang`, `--samples`, `--top`, `--bed`, `--no-orientation`.
5. `GEO_OT_apply_orientation` (`geo.apply_orientation`) - берёт `orientation.best.matrix` из отчёта, поворачивает объект (строки отчёта транспонируются), кладёт низ на Z = 0 и центрирует XY. Устаревший отчёт (`_stale`) не применяется: объект пропускается с предупреждением.
6. `GEO_OT_drop_to_bed` (`geo.drop_to_bed`) - только постановка: min Z = 0, центр XY в (0,0) или в центре стола (`place_mode`).
7. `arrange_on_plate` + `GEO_OT_arrange_plate` (`geo.arrange_plate`) - раскладка нескольких моделей полками: укладка `_pack_rows` по ширине стола, зазор `layout_gap`, отступ `layout_margin`, каждая низом на Z = 0. `_candidate_orders` даёт порядки-кандидаты (основной `_layout_order` - по большей, затем меньшей стороне, затем имя; плюс по площади, высоте, ширине), `_choose_rotations` жадно добавляет поворот на 90° вокруг Z, `_best_layout` перебирает варианты и берёт минимальную площадь (первый кандидат - основной порядок, поэтому без выигрыша раскладка не меняется). При `layout_orient` оператор сначала вызывает `orient_before_layout`: свежий `run_checks`, поворот каждой модели в `orientation.best`, отчёт помечается устаревшим. Итог (`placed`, `rows`, `rotated`, `oriented`, `width_mm`, `height_mm`, `fits_bed`) в `scene["geo_last_layout"]`. Индексы в `row["items"]` - позиции в переданном списке размеров, а не индексы моделей. Одна модель - просто постановка на стол.
8. `plan_multi_plate_layout`, `arrange_on_plates` + `GEO_OT_arrange_plates` (`geo.arrange_plates`) - упаковка моделей строками на минимальное число пластин: сначала по ширине, затем новая пластина при нехватке высоты; высота ряда — максимум по его объектам; перебор порядка и поворота на 90°, oversized-модель получает отдельную пластину. Пластины показываются рядом в сцене со сдвигом `plate_index * (bed_x + gap)`. В `scene["geo_last_layout"]` сохраняются `plates`, `objects`, `scene_offsets`, `matrices`, `rotated`, `fits_bed`; `_matrix_signature` позволяет обнаружить устаревшую раскладку.
9. `GEO_OT_repair` (`geo.repair_mesh`) - bmesh: `remove_doubles` по `weld_mm` (пересчёт в локальные единицы объекта), `dissolve_degenerate`, удаление дублей граней после сварки, дыры (`triangle_fill` или `holes_fill`), `recalc_face_normals`, loose-вершины и рёбра; затем (по настройке) повторный `run_checks`.
9. Отчёты хранятся в `scene["geo_last_reports"]`, статистика ремонта - в `scene["geo_last_repair"]`. После поворота или ремонта отчёт помечается `_stale`; панель это показывает. Сдвиг и раскладка отчёт не устаревают: меняется только положение в мире.
9. `GEO_OT_import_model` (`geo.import_model`) - импорт 3MF/GLB/glTF/OBJ/STL через ядро: `convert --out-dir` во временный каталог, затем `bpy.ops.wm.stl_import` (или `import_mesh.stl` на старых версиях). Если импортёра нет, возвращается понятная ошибка с именем аддона Import-Export: STL. Каждое тело - отдельный объект с именем `<stem>` или `<stem>_N`; пути и таймауты те же, что у проверки. Ошибка формата или файла - `CANCELLED` с `report(ERROR)`.
10. `export_plate_3mf`, `export_plates_3mf` + `GEO_OT_export_3mf` (`geo.export_3mf`) - экспорт выделенных мешей в 3MF для Bambu Studio. Одна пластина: временные STL по именам объектов (опасные символы заменяются, совпадения получают `_2`, `_3`), вызов `export-3mf --in ... --out ...`. Несколько пластин: `_fresh_multi_plate_layout` сверяет выделение и `matrix_world` с сохранённой раскладкой, `export_object_stl(..., offset=...)` вычитает сценовый сдвиг пластины, затем вызывается `export-3mf --jobs jobs.json`; `_unique_stem` предотвращает коллизии и после санитизации имён. `--plate-name`/`export_plate` и `--profile`/`export_profile` работают в обоих режимах. Ошибка ядра или отсутствие профиля - `CANCELLED`; каталог вывода должен существовать.
10. `GEO_OT_thin_heatmap` (`geo.thin_heatmap`) и `GEO_OT_thin_clear` (`geo.thin_clear`) - подсветка тонких стенок: `run_thin_map` (экспорт STL + `check --thin-map`), `thin_colors` (красный - тоньше порога, зелёный - норма, серый - замера нет), `apply_thin_colors` пишет цветовой атрибут `geo_thin` в домене CORNER (значение треугольника раскладывается по его трём петлям), `show_thin_in_viewport` переключает `shading.color_type` на атрибут, если есть экран. Сводка - в `scene["geo_last_thin"]`. Объекты с модификаторами пропускаются: их треугольники не совпадают с базовым мешем.
11. `GEO_OT_selftest` (`geo.selftest`), `GEO_PT_panel` - вердикт, габарит, минимальная стенка, лучшая ориентация, issue с иконками, статистика ремонта, раскладки и подсветки.

Ограничения:

- ремонт работает по базовому мешу: модификаторы применяются при экспорте и постановке, но не запёкаются; shape keys блокируют ремонт;
- связанные копии данных при ремонте разрываются (`obj.data = obj.data.copy()`), это осознанно;
- импорт через ядро переносит только геометрию: материалы, цвета и настройки слайсера 3MF теряются;
- экспорт 3MF пишет геометрию, имена объектов и метаданные одной или нескольких пластин: материалы и цвета не переносятся; профиль печати встраивается как есть;
- подсветка работает по базовому мешу: объекты с модификаторами пропускаются, а переключение вида на атрибут в headless-режиме недоступно;
- раскладка перебирает только два положения (0° и 90° вокруг Z) и не раскладывает в несколько слоёв по Z: слои по Z оставили бы детали висеть в воздухе, что для подготовки печати вредно; oversized-модель получает отдельную пластину с `fits_bed = false`;
- UI Blender вручную не проверялся; headless-тест запускает операторы через `bpy.ops` в фоновом режиме (Blender 5.2, `--factory-startup`).

## 12. Правила правки (что не ломать)

1. Схемы JSON меняются только аддитивно; новая схема - только если старый клиент не может жить.
2. Сварка, топология и толщина считаются по телам; не «оптимизировать» это общей сваркой - вернутся ложные `NON_MANIFOLD`/`DUPLICATE_FACES`.
3. Порог `THIN_WALL` по умолчанию строгий (`thin_sample_ratio = 0`); ослабление - только явным флагом.
4. `--fail-on-error` не влияет на запись отчёта: отчёт пишется всегда.
5. SDF не должен отдавать открытую сетку: касание границы и развал на части - ошибка, а не молчаливый результат.
6. Release-профиль: `lto`/`codegen-units` не включать без замера (на этом коде был регресс топологии).
7. Python-файлы и аддон держать совместимыми со стандартной библиотекой Blender/Python; новых внешних зависимостей у клиентов нет.
8. Аддон не импортирует Rust в интерпретатор Blender.
9. Матрица ориентации в JSON: строки - новые оси в исходных координатах; потребитель поворачивает геометрию транспонированием (`p' = matrix^T · p`). Контракт закреплён тестом `orient::tests::json_matrix_rows_are_axes`; менять только вместе с клиентами и версией схемы.

## 13. Где менять что

| Задача | Файлы |
|---|---|
| Новый флаг/подкоманда CLI | `src/main.rs`, тесты в `tests/cli.rs`, README |
| Новый загрузчик формата | новый `src/*.rs`, диспетчер в `src/mesh.rs:234`, `LoadedMesh`, тесты |
| Новый issue-код | `src/main.rs` (блок правил), README (таблица), тесты |
| Изменение полей отчёта | `src/report.rs`, клиенты (`python/`, `mcp/`, аддон), README |
| Конвертация и импорт | `src/main.rs` (`run_convert`, `ConvertArgs`), `mcp/geo_engine_mcp.py`, `python/geo_client.py`, аддон (`convert_to_stl_files`, `geo.import_model`), тесты |
| Экспорт 3MF | `src/main.rs` (`ExportArgs`, `run_export_3mf`), `src/three_mf.rs` (`ExportPlate`, `write_package`, `write_model_settings`, `xml_escape`), `mcp/geo_engine_mcp.py` (`geo_export_3mf`), `python/geo_client.py` (`export_3mf`), аддон (`export_plate_3mf`, `plan_multi_plate_layout`, `export_plates_3mf`, `geo.export_3mf`), `tests/cli.rs`, headless-тест, README |
| Карта толщин | `src/thickness.rs` (`per_triangle`), `src/report.rs` (`ThinMap`), `src/main.rs` (`--thin-map`, подготовка тел), `mcp/geo_engine_mcp.py`, `python/geo_client.py`, аддон (`run_thin_map`, `apply_thin_colors`, `geo.thin_heatmap`) |
| Толщина/ориентация | `src/thickness.rs`, `src/orient.rs`; обязательно прогнать реальные 3MF |
| SDF-примитивы | `src/sdf.rs` (`Shape`, `SpecShape`, `eval`, `expand`) |
| Blender-поведение | `blender/geo_engine_addon.py` (экспорт, операторы, панель) |
| Blender-тест | `blender/test_addon_headless.py` (чистые функции и операторы через `bpy.ops`) |
| Сверка с Python | `tools/verify_real_3mf.py`, `tools/bench_vs_python.py`, `tools/bench_sdf.py` |
| Параметры проверки по умолчанию | `src/main.rs` (`CheckOptions`, `CheckProfile`, `apply_profile`), `python/geo_client.py`, `mcp/geo_engine_mcp.py` |
| Новая проверка в прогоне | `tools/verify_all.py` (`build_checks`), отчёт в `verify/` |
| Найденная ошибка | тест в `tests/regression.rs` или unit-тест, запись в `docs/AUDIT-LOG.md` и `CHANGELOG.md` |

## 14. Текущее состояние и следующий слой

Сделано и подтверждено тестами: STL/OBJ/3MF/GLB/glTF, топология, толщина, порог тонких замеров, ориентация, стол, раскладка рядами с поворотом на 90° и перебором порядка, SDF + surface nets, batch, MCP, Python-клиент, конвертация в STL и импорт через ядро, экспорт одного или нескольких пластин в 3MF (ядро `--jobs`, Python, MCP, аддон), автоматическая мультипластинная раскладка Blender с локальными координатами и защитой от устаревшего layout, карта толщин и подсветка тонких стенок, атомарная запись отчётов и 3MF, аддон 0.14 (пакетная проверка, ориентация, постановка на стол, раскладка, импорт, экспорт 3MF, подсветка, ремонт bmesh, headless-тест).

Не сделано (кандидаты на продолжение, порядок не окончательный):

1. Ручная проверка операторов в UI Blender (headless уже покрыт).
2. Более совершенная упаковка нескольких пластин и ручное редактирование готовой раскладки.
3. Материалы и цвета при экспорте 3MF.
4. MCP: регистрация в клиенте - только с явного разрешения пользователя.
5. Открытых пунктов `docs/AUDIT-LOG.md` на 2026-12-10 нет.

Закрыто: экспорт 3MF для Bambu Studio (`export-3mf`, `GeoEngine.export_3mf`, `geo_export_3mf`, `geo.export_3mf`); несколько пластин в одном пакете (`export-3mf --jobs`, `plates=` в Python/MCP, `geo.arrange_plates` + `export_multi_plate` в Blender); импорт 3MF/GLB через ядро (подкоманда `convert`, инструмент `geo_convert`, `GeoEngine.convert`, оператор `geo.import_model`); умная раскладка с поворотом на 90° и выбором минимума площади; перебор порядка укладки и ориентация по отчёту перед раскладкой (`_candidate_orders`, `_best_layout`, `layout_orient`); пакетная проверка выбранных объектов одним вызовом `check-batch`; подсветка тонких участков (`--thin-map`, `geo-engine/thin-map/v1`, `geo.thin_heatmap`).

## 15. Проверка перед сдачей

Одна команда: `python tools\verify_all.py` (полный прогон) или `--quick`.
Она же пишет отчёт в `verify/` и историю прогонов в `verify/history.jsonl`.

Вручную, по шагам:

1. `cargo fmt --all -- --check`.
2. `cargo test --locked` (ожидание: 57 unit + 33 CLI + 8 regression).
3. `cargo clippy --all-targets --locked -- -D warnings`.
4. `cargo build --release --locked` и `geo-engine self-test`.
5. `python -m py_compile` для всех Python-файлов и `python -m unittest discover -s python -p "test_*.py" -v` (ожидание: 4 теста).
6. При изменениях отчёта: `python mcp\self_test_client.py`, `python tools\verify_real_3mf.py`.
7. При изменениях аддона: `py_compile` и headless-тест
   `"C:\Program Files\Blender Foundation\Blender 5.2\blender.exe" -b --factory-startup --python-exit-code 2 --python blender\test_addon_headless.py`
   (ожидание: 157 проверок, `failed: []`); отсутствие ручной проверки в UI отмечать отдельно.
8. Обновить эту карту: строки, функции, константы, число тестов, дата.
9. Пополнить `docs/AUDIT-LOG.md` и `CHANGELOG.md`, если правка закрывает найденную ошибку.
