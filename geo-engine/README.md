# geo-engine

Быстрое геометрическое ядро для 3D-пайплайна: проверки печати, топология, толщина стенок,
подбор ориентации, неявные поверхности (SDF) и экспорт STL. Rust + BVH + rayon,
ноль зависимостей от Python.

Смысл проекта — вынести из Python самый медленный и самый хрупкий слой 3D-пайплайна
(обход миллионов треугольников) в отдельный бинарник, оставив Blender/скрипты как UI.

```
Blender (bpy) ─┐
MCP / Kimi    ─┼──► geo-engine (Rust, CLI + JSON) ──► report.json
CI / CLI      ─┘        stl_io · tobj · parry3d · rayon
```

## Что уже работает

| Проверка | Код в отчёте | Как считается |
|---|---|---|
| Замкнутость | `NOT_CLOSED` | рёбра с 1 гранью, отдельно в каждом теле |
| Non-manifold | `NON_MANIFOLD` | рёбра с 3+ гранями внутри одного тела |
| Ориентация | `INVERTED_NORMALS`, `INCONSISTENT_WINDING` | знаковый объём, направленные рёбра |
| Дубли граней | `DUPLICATE_FACES` | хеш-множество троек |
| Оболочки | `MULTIPLE_SHELLS` (info) | DSU по общим рёбрам |
| Толщина стенок | `THIN_WALL` | лучи из центров граней по BVH, отдельно для каждого тела |
| Единицы | `UNITS_SUSPECT` | габарит < 1 мм |
| Стол печати | `BED_TOO_SMALL` | bbox после поворота |
| Нависания | `OVERHANG` | площадь граней круче порога |
| Ориентация | `orientation.best` | 24 осевые ориентации + score |

Форматы: **STL, OBJ, 3MF, GLB, glTF**. Для 3MF читаются единицы, build items, вложенные
компоненты, внешние production model parts и трансформации; результат всегда
приводится к миллиметрам. Для glTF 2.0 метры переводятся в миллиметры, читаются
TRS/матрицы узлов, отдельные примитивы остаются отдельными телами, отрицательный
детерминант трансформации переворачивает winding. Каждый leaf-меш остаётся отдельным
телом: сварка, топология и толщина не смешивают касающиеся объекты сборки.
`mesh.bodies` содержит число таких тел. Материалы, цвет и настройки слайсера из 3MF
не переносятся в геометрический отчёт.

Обратно собирается **3MF для Bambu Studio** (`export-3mf`): геометрия в мм, имена
объектов, метаданные одной или нескольких пластин и необязательный профиль печати
из Bambu Studio. Материалы и цвета при экспорте не пишутся. Имена объектов должны
быть уникальны без учёта регистра; пакет и JSON-отчёты заменяются атомарно, поэтому
ошибка записи не оставляет обрезанный файл и сохраняет предыдущий результат.

## Сборка

```bash
cd geo-engine
cargo build --release            # бинарник target/release/geo-engine.exe
cargo test --locked              # 57 unit + 33 CLI + 8 regression
cargo clippy --all-targets --locked -- -D warnings
./target/release/geo-engine self-test
```

Одна команда вместо всего списка (fmt, clippy, тесты, release, self-test,
`py_compile`, Python unittest, MCP self-test, реальные 3MF, headless-тест Blender):

```bash
python tools/verify_all.py           # полный прогон, отчёт в verify/
python tools/verify_all.py --quick   # без release, реальных 3MF и Blender
```

Отчёт: `verify/latest.json` + `verify/latest.md`, история прогонов —
`verify/history.jsonl`. Необязательные проверки (Blender, реальные модели,
`cargo deny`/`audit`/`llvm-cov`) помечаются как `skipped`.

Проверено на Rust 1.100.1 (edition 2024). Зависимости: `clap`, `serde`, `serde_json`, `anyhow`,
`rayon`, `stl_io`, `tobj`, `parry3d`, `rustc-hash`, `zip`, `roxmltree`, `tempfile`.

## Использование

```bash
# полный отчёт в stdout (JSON) + сводка в stderr
geo-engine check --in model.stl

# в файл, с параметрами печати
geo-engine check --in model.stl --out report.json \
    --min-wall 0.8 --bed 256x256x250 --overhang 45

# точнее (4 луча на грань), модель в метрах
geo-engine check --in model.stl --samples 4 --scale 1000

# дополнительно карта толщин по треугольникам исходного файла
geo-engine check --in model.stl --out report.json --thin-map thin.json

# редкие тонкие лучи (меньше 0.1% замеров) считать предупреждением, а не ошибкой
geo-engine check --in model.stl --thin-sample-ratio 0.001

# 3MF из Bambu Studio: единицы и трансформации применяются автоматически
geo-engine check --in model.3mf --out report.json --min-wall 0.8

# CI/skill gate: отчёт всё равно записывается, код 3 означает ошибки печатаемости
geo-engine check --in model.3mf --out report.json --fail-on-error

# параметры проверки из JSON-профиля; явные флаги важнее профиля
geo-engine check --in model.stl --profile printer.json
geo-engine check --in model.stl --profile printer.json --min-wall 1.2

# пакетная проверка: пути в манифесте относительны к его каталогу
geo-engine check-batch --in examples/batch_models.json --out-dir target/batch \
    --no-orientation --fail-on-error

# замер скорости по этапам (для сравнения с Python)
geo-engine bench --in big.stl --iters 5

# конвертация 3MF/GLB/glTF/OBJ в бинарный STL: один файл со всеми телами
geo-engine convert --in model.3mf --out model.stl

# по одному STL на тело: тела не смешиваются, касания не дают non-manifold
geo-engine convert --in assembly.3mf --out-dir bodies/

# собрать 3MF для Bambu Studio: имена объектов, пластина, геометрия в мм
geo-engine export-3mf --in part_a.stl --in part_b.stl --out plate.3mf \
    --plate-name "Пластина 1"

# то же пакет, но со встроенным профилем печати из Bambu Studio
geo-engine export-3mf --in assembly.3mf --out plate.3mf \
    --profile project_settings.config

# несколько пластин: состав и экструдеры задаются в jobs.json
geo-engine export-3mf --jobs jobs.json --out plates.3mf

# SDF → бинарный STL + отчёт geo-engine/sdf/v1
geo-engine sdf --in examples/sdf_sphere_cut.json --out model.stl --compact

# только вычислить поле, без извлечения сетки
geo-engine sdf --in examples/sdf_sphere_cut.json --field-only --compact
```

Коды возврата `check`: `0` — анализ завершён, `3` — анализ завершён, но есть ошибки
печатаемости и указан `--fail-on-error`, `1` — ошибка чтения/обработки, `2` — ошибка CLI.
Без `--fail-on-error` непечатаемая модель остаётся кодом `0`: решение принимает клиент.

## Профиль проверки

`--profile <FILE>` (у `check` и `check-batch`) задаёт параметры проверки по умолчанию,
чтобы не таскать длинную команду между запусками:

```json
{
  "min_wall": 1.2,
  "thin_sample_ratio": 0.01,
  "bed": "256x256x250",
  "overhang": 40,
  "samples": 2,
  "scale": 1.0,
  "weld": 0.001,
  "top": 5,
  "orientation": true
}
```

Правила: значение из профиля применяется только там, где флаг не задан в командной
строке; неизвестное поле или значение вне домена — ошибка (даже если поле перекрыто
флагом). У `export-3mf` свой `--profile` — это профиль печати Bambu, не путать.

## Конвертация в STL

`convert` переводит любой поддерживаемый формат в бинарный STL в миллиметрах: единицы
и трансформации 3MF/glTF применяются автоматически, сварка и чистка идут внутри каждого
тела. Нужен ровно один приёмник вывода:

| Приёмник | Что пишется | Когда брать |
|---|---|---|
| `--out <FILE>` | один STL со всеми телами | одиночная модель |
| `--out-dir <DIR>` | `body-0.stl`, `body-1.stl`, … — по файлу на тело | сборки и всё, что пойдёт в Blender |

Путь каждого записанного файла печатается в stdout (по одному на строку), сводка — в stderr;
`--quiet` убирает только сводку. `--scale` и `--weld` работают как в `check`.
Коды возврата: `0` — успех, `1` — ошибка чтения/обработки, `2` — ошибка CLI
(в том числе если не указан приёмник или указаны оба).

Тела не смешиваются намеренно: в одном STL касающиеся детали после сварки дают
`NON_MANIFOLD` и `DUPLICATE_FACES`. Для импорта сборки в Blender нужен `--out-dir`.

## Экспорт 3MF

`export-3mf` собирает пакет, который открывает Bambu Studio: `[Content_Types].xml`,
`_rels/.rels`, `3D/3dmodel.model` (единицы — миллиметры) и
`Metadata/model_settings.config` с именами объектов, числом граней и описанием
пластины. Имя пакета печатается в stdout, сводка — в stderr (`--quiet` её убирает).

| Аргумент | Что делает |
|---|---|
| `--in <FILE>` | вход: STL/OBJ/3MF/GLB/glTF; можно повторять, каждый файл добавляет объекты |
| `--jobs <FILE>` | альтернатива `--in`: JSON с пластинами, объектами и экструдерами; ровно один источник |
| `--out <FILE>` | путь пакета `.3mf` (каталог должен существовать) |
| `--plate-name <NAME>` | имя пластины в `model_settings.config` |
| `--profile <FILE>` | готовый JSON `project_settings.config` из Bambu Studio; встраивается без изменений |
| `--scale <K>` | масштаб после перевода исходных единиц в мм |
| `--weld <MM>` | допуск сварки вершин; по умолчанию авто, `0` — отключить |

Имена объектов берутся из имён входных файлов; у файла с несколькими телами к ним
добавляется `_1`, `_2`, … . При `--jobs` имена задаются явно, каждый вход становится
отдельным объектом, а `extruder` — от 1 до 16. Профиль печати клиент не придумывает:
без `--profile` пакет откроется с текущими настройками слайсера, с `--profile` — с
настройками из указанного файла. Материалы и цвета не пишутся; объекты сохраняют
координаты входных STL, без трансформаций build item.

Пример `jobs.json` для двух пластин:

```json
{
  "plates": [
    {"name": "Пластина 1", "objects": [
      {"path": "part_a.stl", "name": "Корпус", "extruder": 1},
      {"path": "part_b.stl", "name": "Крышка", "extruder": 1}
    ]},
    {"name": "Пластина 2", "objects": [
      {"path": "part_c.stl", "name": "Деталь", "extruder": 2}
    ]}
  ]
}
```

Лимит — 64 пластины. Одновременно `--jobs` и `--in` указывать нельзя.

Проверка: пакет принимается Bambu Studio 02.09 (`bambu-studio --export-3mf`), а
`export_3mf_round_trips_through_check` читает результат обратно через `check`.

## Карта толщин

`--thin-map <FILE>` пишет рядом с отчётом карту толщин для подсветки в UI. Схема
`geo-engine/thin-map/v1`: `method`, `threshold_mm`, `samples_per_tri`, `input` и
`bodies[]`, где у каждого тела `triangles`, `values_mm` (толщина на треугольник, мм)
и `thin_triangles`.

- Индексы `values_mm` совпадают с порядком треугольников в исходном файле: карта
  считается до удаления вырожденных треугольников, поэтому её длина равна
  `mesh.triangles`, а не числу треугольников после чистки.
- `null` — вырожденный треугольник или луч не нашёл вторую стенку.
- Толщина на треугольник — минимум по всем лучам этого треугольника.
- Тела не смешиваются: `bodies[i]` соответствует `i`-му телу файла.
- Флаг не меняет отчёт и код возврата.

`check-batch` принимает JSON `{"models": ["a.3mf", "b.stl"]}`. Относительные пути
считаются от каталога манифеста. Для каждой модели записывается `report-N.json`, а
итог — `batch.json` со схемой `geo-engine/batch/v1`, сводкой и вложенными отчётами.
Ошибка чтения одной модели не останавливает остальные: такие элементы получают
`status: "error"` и текст ошибки. Коды возврата: `1` — хотя бы одна ошибка обработки,
`3` — обработка завершена, но есть непечатаемые модели и указан `--fail-on-error`,
`0` — иначе.

Сводка в человекочитаемом виде:

```
  examples/thin_shell.stl [stl]
  треугольников 4608, вершин 2312 (после сварки 2212)
  габарит 40.00 x 40.00 x 40.00 мм, объём 2905.5 мм³, площадь 9721.2 мм²
  топология: замкнут | граничных 0 | non-manifold 0 | оболочек 2
  толщина: min 0.60 мм, медиана 0.60 мм, тоньше 100.0% (порог 0.80)
  ориентация: up +Z | нависаний 15% | высота 40.0 мм | score 0.348
  вердикт: НЕ ГОТОВО (ошибок 1, предупреждений 1)
    [warning] MULTIPLE_SHELLS — 2 несвязных оболочек (для полых моделей это норма)
    [error  ] THIN_WALL — минимальная толщина 0.60 мм < 0.80 мм (тоньше в 100.0% замеров)
  время: 10.6 мс всего
```

## SDF: неявные поверхности → STL

Спецификация — JSON с рамкой `bounds`, шагом `step` и операциями `ops`. Примитивы:
`sphere`, `capsule`, `ellipsoid`, `fluted`, `halfspace`, `band`; операции `add` и `sub`
с необязательным радиусом сглаживания `k` (полиномиальный smin/smax, как в
`sdf_kit.py` 3D-навыка).

```json
{
  "bounds": { "lo": [-14, -14, -14], "hi": [14, 14, 14] },
  "step": 0.5,
  "ops": [
    { "op": "add", "k": 0.0, "shape": { "type": "sphere", "c": [0,0,0], "r": 8 } },
    { "op": "sub", "k": 0.0, "shape": { "type": "sphere", "c": [8,0,0], "r": 4 } }
  ]
}
```

```bash
geo-engine sdf --in spec.json --out model.stl --min-volume 1.0 --compact
geo-engine sdf --in spec.json --out model.stl --report sdf-report.json
geo-engine sdf --in spec.json --field-only --compact
```

Поле строится в f32, извлекается **surface nets** (дуальный метод без таблиц).
Тело не должно касаться границы поля, и результат должен быть одной связной
деталью (полости допустимы). Нарушение — ошибка с кодом `1`, а не открытая сетка.
Лимит решётки — 64 млн точек. `--field-only` пропускает мешинг и запись.
Коды возврата: `0` — успех, `1` — ошибка спецификации/поля/мешинга/записи, `2` — ошибка CLI.

Отчёт `geo-engine/sdf/v1`: `field.grid`, `field.points`, `field.applied_operations`,
`field.touches_border`, `mesh` (число вершин/треугольников, габарит, объём, площадь),
`output`, `timings_ms` (`field`, `mesh`, `write`, `total`). При `--field-only` поля
`mesh` и `output` равны `null`, а `timings_ms.mesh` — `0`.

## JSON-контракт

Схема `geo-engine/report/v1`. Клиент обязан проверить `schema` перед разбором.

```json
{
  "schema": "geo-engine/report/v1",
  "tool_version": "0.11.0",
  "input":   { "path": "...", "bytes": 230484, "format": "stl", "units": "mm", "source_units": "unspecified", "unit_scale_to_mm": 1.0, "scale_applied": 1.0 },
  "mesh":    { "bodies": 1, "vertices": 2312, "triangles": 4608, "vertices_after_weld": 2212,
               "bbox": {...}, "size_mm": [40,40,40],
               "volume_mm3": 2905.5, "surface_area_mm2": 9721.2, "center_of_mass": [0,0,0] },
  "topology":{ "closed": true, "boundary_edges": 0, "non_manifold_edges": 0,
               "duplicate_faces": 0, "inconsistent_faces": 0,
               "shells": 2, "euler": 4, "inverted": false },
  "thickness":{ "method": "raycast-inward-bvh", "samples": 4416, "hits": 4416, "misses": 0,
               "min_mm": 0.5967, "p01_mm": 0.5967, "p05_mm": 0.5972,
               "median_mm": 0.5973, "mean_mm": 0.5973,
               "thin_samples": 4416, "thin_ratio": 1.0, "threshold_mm": 0.8,
               "histogram": [4416,0,0,0,0,0,0,0,0,0] },
  "orientation": { "overhang_angle_deg": 45.0, "bed_mm": [256,256,250],
                   "current_overhang_ratio": 0.146,
                   "best": { "up_axis": "up +Z", "matrix": [[..],[..],[..]],
                             "size_mm": [...], "height_mm": 40.0,
                             "footprint_mm2": 1600.0, "overhang_area_mm2": 1422.4,
                             "overhang_ratio": 0.146, "fits_bed": true, "score": 0.348 },
                   "alternatives": [ ... ] },
  "printability": { "ok": false, "errors": 1, "warnings": 0,
                    "issues": [ { "code": "THIN_WALL", "severity": "error",
                                  "message": "...", "hint": "..." } ] },
  "timings_ms": { "load": 1.2, "prepare": 0.2, "topology": 2.8,
                  "thickness": 6.3, "orientation": 1.0, "total": 10.6 }
}
```

Правила для клиентов:
- `severity`: `error` — печатать нельзя, `warning` — можно, но проверьте, `info` — подсказка.
- `ok == true` ⇔ нет ни одного `error`.
- По умолчанию любой замер тоньше `--min-wall` даёт `THIN_WALL`. С `--thin-sample-ratio R` ошибка возникает только при доле тонких замеров `>= R`; более редкие значения дают `THIN_WALL_SUSPECT` с уровнем `warning`.
- `thickness.min_mm == null` — замерить не удалось (обычно открытый меш).
- `input.units` — единицы отчёта (`mm`); `source_units` — единицы источника, `unit_scale_to_mm` — автоматический перевод формата, `scale_applied` — пользовательский `--scale`.
- `mesh.bodies` — число отдельных тел; топология и толщина агрегируются по телам, а не по их общей сварке.
- Порядок `issues` не гарантирован, ориентируйтесь на `code`.
- Дополнительные схемы: `geo-engine/batch/v1` (пакет), `geo-engine/sdf/v1` (SDF),
  `geo-engine/thin-map/v1` (карта толщин). Схемы меняются только аддитивно.

## Замеры (эта песочница, release, rayon)

| Модель | Треугольников | load | topology | thickness | orientation | **итого** |
|---|---|---|---|---|---|---|
| torus.stl | 6 144 | 1.5 мс | 2.1 мс | 6.4 мс | 1.4 мс | **11.7 мс** |
| thin_shell.stl | 4 608 | 1.2 мс | 2.8 мс | 6.3 мс | 1.0 мс | **11.6 мс** |
| big_torus.stl | 980 000 | 260 мс | 820 мс | 1 210 мс | 220 мс | **≈2.6 с** |

Отдельный вывод из замеров: `lto = "thin"` + `codegen-units = 1` на этом коде дали
**регресс** топологии (890 → 1 250 мс на 980k треугольников), поэтому в `Cargo.toml`
оставлен только `strip = true`. Включайте агрессивные профили только после замера.

Полная сверка с Python на пяти реальных 3MF и SDF-спецификациях:
[`BENCH-2026-12-08.md`](BENCH-2026-12-08.md). Там же — методика, совпадение метрик
и ограничения. Кратко: на больших моделях Rust быстрее в 5–7× на загрузке,
8–11× на подготовке и 13–14× на топологии; на SDF-поле — до 20×.
Скрипты: `tools/bench_vs_python.py`, `tools/bench_sdf.py`.

## Python

```python
from geo_client import GeoEngine, GeoError

eng = GeoEngine("./target/release/geo-engine")
rep = eng.check("model.stl", min_wall=0.8, bed=(256, 256, 250))
# редкие выбросы оставить предупреждением:
rep = eng.check("model.stl", thin_sample_ratio=0.001)
# карта толщин по треугольникам (для подсветки):
eng.check("model.stl", thin_map="target/thin.json")
print(GeoEngine.summary(rep))

if "THIN_WALL" in GeoEngine.codes(rep):
    print("min thickness:", rep["thickness"]["min_mm"])

GeoEngine.assert_printable(rep, allow={"MULTIPLE_SHELLS"})

# пакет: manifest.json + отдельные report-N.json в указанном каталоге
batch = eng.check_batch("models.json", "target/batch", orientation=False)
print(batch["summary"])

# конвертация в STL: по файлу на тело
files = eng.convert("assembly.3mf", out_dir="target/bodies")
rep = eng.check(files[0], orientation=False)

# 3MF для Bambu Studio: геометрия в мм + метаданные пластины
eng.export_3mf(
    ["target/bodies/body-0.stl", "target/bodies/body-1.stl"],
    out="target/plate.3mf",
    plate_name="Пластина 1",
    profile="project_settings.config",   # необязательно
)
```

Golden-тест против эталона (для миграции/регрессий):

```python
from geo_client import compare_with_trimesh
compare_with_trimesh("model.stl", rep, tol=1e-3)   # бросит GeoError при расхождении
```

## MCP

`mcp/geo_engine_mcp.py` — MCP-сервер поверх stdio (JSON-RPC 2.0, newline-delimited,
протокол `2024-11-05`). Зависимости только из стандартной библиотеки Python.

Инструменты:

| Инструмент | Назначение |
|---|---|
| `geo_check` | проверить один STL/OBJ/3MF/GLB/glTF; `thin_map` — записать карту толщин |
| `geo_check_batch` | пакетная проверка по JSON-манифесту |
| `geo_convert` | перевести модель в бинарный STL в мм (`out` или `out_dir`) |
| `geo_export_3mf` | собрать 3MF для Bambu Studio: `paths` или `plates`, `out`, `plate_name`, `profile`, `scale`, `weld` |
| `geo_sdf` | построить SDF-поле и при необходимости записать STL |
| `geo_self_test` | внутренний self-test бинарника |

Бинарник ищется так: `GEO_ENGINE_BIN` → `<repo>/target/release/geo-engine[.exe]` → `PATH`.
Таймаут процесса задаётся `GEO_ENGINE_TIMEOUT` (по умолчанию 300 с). Коды `0` и `3`
считаются успешным анализом; ошибки возвращаются как `isError`.

Самопроверка транспорта и всех инструментов:

```bash
python mcp/self_test_client.py
```

Пример регистрации в MCP-клиенте (сам сервер в настройки приложения **не подключён** —
это отдельное действие пользователя):

```json
{
  "mcpServers": {
    "geo-engine": {
      "command": "python",
      "args": ["C:/Users/user/Documents/3D_integrazia_s_rust/geo-engine/mcp/geo_engine_mcp.py"],
      "env": {
        "GEO_ENGINE_BIN": "C:/Users/user/Documents/3D_integrazia_s_rust/geo-engine/target/release/geo-engine.exe"
      }
    }
  }
}
```

## Blender

`blender/geo_engine_addon.py` — аддон 0.14 с N-панелью:

1. Preferences → Add-ons → Install from Disk → выбрать файл.
2. N-панель → вкладка **Geo** → указать путь к бинарнику → **Self-test**.
3. Выделить меши → **Проверить печать**.
4. **Применить ориентацию** — поворот в лучшую ориентацию из отчёта, низ на стол, центр XY по настройке.
   **На стол** — только сдвиг без поворота.
   **Разложить на столе** — несколько моделей рядами: зазор (`Зазор`) и отступ от края (`Отступ от края`),
   каждая низом на Z = 0. Перебираются несколько порядков укладки (по большей стороне, площади, высоте,
   ширине) и поворот на 90° вокруг Z (`Поворот на 90°`); берётся вариант с минимальной площадью.
   `Сначала лучшая ориентация` перед раскладкой поворачивает каждую модель в лучшую ориентацию из
   свежего отчёта. Если модель одна — просто ставится на стол.
   **Разложить на пластины** — автоматически укладывает выделенные модели на минимальное число
   пластин: строки внутри пластины, затем новая пластина, когда не хватает высоты. В сцене пластины
   показываются рядом; при экспорте смещение каждой пластины вычитается, поэтому в 3MF остаются
   локальные координаты стола.
5. **Импорт через ядро** — 3MF/GLB/glTF/OBJ/STL читаются бинарником (единицы и трансформации
   приводятся к мм) и добавляются в сцену отдельными объектами: каждое тело — свой объект.
6. **Экспорт 3MF (Bambu)** — выделенные меши собираются в 3MF-пакет: геометрия в мм, имена
   объектов и метаданные пластины (`Имя пластины`). `Несколько пластин` использует свежую
   раскладку `geo.arrange_plates` и пишет все пластины в один пакет; после перемещения объектов
   или изменения выделения экспорт требует повторить раскладку. `Профиль печати` — необязательный
   JSON `project_settings.config` из Bambu Studio, встраивается без изменений.
7. **Подсветить тонкие стенки** — цветовой атрибут `geo_thin` (CORNER) по карте толщин ядра:
   красный — тоньше порога, зелёный — норма, серый — замера нет. **Убрать подсветку** удаляет атрибут.
   Объекты с модификаторами пропускаются: их треугольники не совпадают с базовым мешем.
8. **Починить меш** — сварка, дубли граней, дыры, нормали, loose; после ремонта можно сразу проверить снова.

Проверка выделенных объектов идёт одним вызовом `check-batch`: аддон пишет манифест
во временный каталог и читает `batch.json`, поэтому отчёты приходят одним процессом.

Важные детали реализации:
- меш выгружается в STL **напрямую из numpy** (`foreach_get` + `evaluated_get`), без `bpy.ops`;
- модификаторы применяются через `evaluated_get(depsgraph)` — не нужно ничего «апплаить»;
- мировые трансформации учитываются (`matrix_world`);
- Rust не грузится в интерпретатор Blender → нет проблем с ABI и с GPL.

Матрица ориентации в отчёте: строки — новые оси в исходных координатах. Поворот геометрии — транспонирование, `p' = matrix^T · p`; аддон собирает матрицу со строками `rows[i][j] = matrix[j][i]`. Применять `matrix` как строки нельзя — получится поворот на 90° мимо.

Отчёт помечается устаревшим после поворота и ремонта; такой отчёт «Применить ориентацию» не берёт и просит проверить печать снова. Сдвиг и раскладка отчёт не устаревают: форма и оси модели не меняются.

Headless-тест аддона (без UI):

```powershell
& "C:\Program Files\Blender Foundation\Blender 5.2\blender.exe" -b --factory-startup --python-exit-code 2 --python blender\test_addon_headless.py
```

Ожидание: `@@JSON@@{"checks": 157, "failed": []}`. Тест проверяет экспорт STL, полный отчёт, поворот бруска на большую грань, постановку на стол, раскладку трёх моделей с зазором, ряды разной высоты, перебор порядка и поворота, ориентацию перед раскладкой, пакетную проверку, раскладку на три пластины и экспорт одного 3MF с локальными координатами, отказ при устаревшей раскладке, коллизии имён, зеркальный меш, fallback STL-импортёра, подсветку тонких стенок, импорт 3MF/glTF через ядро, экспорт 3MF (состав пакета, имена объектов, пластина, профиль) и ремонт битого меша.

Замер на своей модели: в Blender скрипт проверки 100k-треугольной сетки через `bpy.ops`
обычно занимает секунды; здесь — десятки миллисекунд.

## Проверка на реальных 3MF

`tools/verify_real_3mf.py` запускает release-бинарник и сравнивает отчёт с независимым
разбором тех же файлов через Python `xml.etree.ElementTree`: число тел, треугольников,
габарит, объём, площадь и единицы. Внешние зависимости не нужны.

```bash
python tools/verify_real_3mf.py
# или свой список файлов
python tools/verify_real_3mf.py model1.3mf model2.3mf
```

Проверены пять локальных проектов: корпус зерносушилки, StackChan-arm, сборка сушилки
на 1,53 млн треугольников, geometry и передняя часть StackChan. Все пять сравнений
прошли; отчёты сохраняются в `target/real-3mf/`.

## Архитектура

```
src/main.rs        CLI (clap), check/convert/check-batch/sdf/export-3mf, сборка отчётов, печать сводки, issue-правила
src/mesh.rs        Mesh и отдельные тела, загрузка STL/OBJ, запись STL, bbox, объём, площадь, сварка, чистка
src/three_mf.rs    3MF: ZIP/XML, единицы, build items, компоненты, внешние model parts, трансформации; запись пакета
src/glb.rs         glTF 2.0/GLB: JSON/GLChunk, buffers, accessors, узлы/TRS, флип winding
src/topology.rs    рёбра/направленные рёбра, DSU-оболочки, эйлерова характеристика
src/thickness.rs   BVH (parry3d TriMesh) + трассировка внутрь, перцентили, гистограмма, карта по треугольникам
src/orient.rs      24 ориентации, площадь нависаний, score, вписывание в стол
src/sdf.rs         SDF-примитивы, smin/smax, ограниченные рамки, surface nets, проверка одной детали
src/report.rs      serde-структуры JSON-контрактов report/batch/sdf/thin-map (единственный источник схем)
mcp/               stdio MCP-сервер и его end-to-end самопроверка
python/            GeoClient — обёртка над CLI
```

Точки расширения (осознанно не реализованы в текущей версии):
- сохранение материалов/цвета 3MF при экспорте;
- более сложные алгоритмы упаковки и ручное редактирование пластин в GUI;
- булевы операции — `manifold_csg` вместо самописных;
- децимация — `meshopt`;
- ремонт топологии с гарантией manifoldness;
- B-rep / STEP / CAD-ядро;
- PyO3-расширение для миллионов мелких вызовов из Python (сейчас граница — CLI/MCP).

## Ограничения

- Толщина меряется «насквозь» по нормали: локально тонкие рёбра/пластины под углом могут
  не пойматься с `--samples 1`; поднимайте до 4–16.
- Для открытых мешей часть лучей уходит наружу (`misses`) — это ожидаемо; сначала чините
  топологию.
- `euler` для многосвязных оболочек информативен только как индикатор, не как критерий.
- Единицы предполагаются миллиметрами; для метров используйте `--scale 1000`.
- Слайсинг не реализуется принципиально: вызывайте Orca/Bambu Studio CLI.
- STL и OBJ не содержат надёжных единиц; по умолчанию считаются миллиметрами.
  Для таких файлов в метрах используйте `--scale 1000`; 3MF и glTF переводятся автоматически.
- 3MF читается как геометрия: материалы, цвета, tint и print-профиль не сохраняются.
- `export-3mf` пишет геометрию, имена объектов и метаданные одной или нескольких пластин;
  материалы, цвета и трансформации build item не пишутся.
- glTF читается как геометрия: поддерживаются TRIANGLES и статические узлы; обязательные
  расширения, вложенные сцены, скиннинг и анимация отклоняются, а не игнорируются.
- SDF требует, чтобы тело не касалось края поля и было одной связной деталью;
  полости допустимы. Это защита от открытой сетки, а не ограничение слайсера.
- Для 3MF установлены лимиты: один XML 256 МиБ, суммарный XML 512 МиБ, 256 model parts, 5 млн треугольников, глубина компонентов 64.
- Внешние model parts должны использовать те же единицы, что основной файл.
- NaN/Infinity и неверные индексы отклоняются до построения BVH.

## Лицензия

Код скелета — MIT OR Apache-2.0. Зависимости: `parry3d` (Apache-2.0), `stl_io` (MIT),
`tobj` (MIT), `clap` (MIT/Apache-2.0), `rayon` (MIT/Apache-2.0). Аддон для Blender
распространяется как часть GPL-экосистемы Blender; сам бинарник от этого не зависит —
поэтому граница проведена по процессу.
