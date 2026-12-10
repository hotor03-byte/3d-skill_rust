# Журнал аудита geo-engine

Журнал найденных ошибок: что было, где исправлено и каким тестом закрыто.
Нужен, чтобы не полагаться на память: любая правка ядра либо закрыта тестом,
либо явно записана здесь как «осталось».

Пополняется вручную после каждого аудита; проверяется `python tools/verify_all.py`.

## Исправлено

| # | Проблема | Где | Чем закрыто |
| --- | --- | --- | --- |
| 1 | Объём и центр масс считались в f32 от начала координат: на моделях в 1e6 мм от нуля объём врал, центр масс — на сотни миллиметров | `src/mesh.rs` (`volume_moments`) | `mesh::tests::volume_and_centroid_survive_far_from_origin` |
| 2 | Сварка вершин квантовала координаты в f32: на далёких от нуля моделях весь меш слипался в одну вершину | `src/mesh.rs` (`weld`) | `mesh::tests::weld_is_stable_far_from_origin` |
| 3 | Луч замера толщины стартовал ровно на грани на больших координатах → ложная нулевая толщина | `src/thickness.rs` (`ray_eps`) | `thickness::tests::far_from_origin_cube_has_no_false_zero_thickness`, `regression::far_from_origin_cube_reports_real_thickness` |
| 4 | Вывернутое тело измерялось не в ту сторону: все лучи уходили наружу | `src/thickness.rs` + `src/topology.rs` (`analyse_bodies_flags`) | `thickness::tests::inverted_body_is_measured_along_its_own_normals`, `regression::inverted_cube_is_measured_and_flagged` |
| 5 | Полностью вырожденное тело роняло `check`; пустые тела попадали в замер | `src/main.rs`, `src/thickness.rs` | `thickness::tests::empty_body_is_skipped`, `regression::broken_inputs_are_rejected_with_clear_messages` |
| 6 | После чистки не оставалось геометрии — отчёт писал «не замкнут, 0 рёбер» и габарит 0x0x0 | `src/main.rs` (`analyse_check`) | `regression::broken_inputs_are_rejected_with_clear_messages` (`degenerate.stl`) |
| 7 | 3MF с графом компонентов разворачивался экспоненциально (DoS, 25+ с на маленьком файле) | `src/three_mf.rs` (`MAX_EXPANDED_OBJECTS`) | `regression::broken_inputs_are_rejected_with_clear_messages` (`component_dag.3mf`) |
| 8 | glTF: каждый accessor клонировал весь буфер; `count`/`byteOffset` из JSON переполняли usize; внешний буфер мог читаться вне каталога модели | `src/glb.rs` | `glb::tests::huge_accessor_count_is_rejected_without_allocation`, `glb::tests::buffer_uri_outside_model_directory_is_rejected`, `regression::…` (`buffer_traversal.gltf`) |
| 9 | glTF: неизвестные чанки GLB отклонялись, хотя спецификация требует их пропускать | `src/glb.rs` (`read_glb`) | `glb::tests::unknown_chunk_is_ignored` |
| 10 | glTF: лимит треугольников действовал на примитив, а не на файл | `src/glb.rs` (`walk`) | покрыто общим счётчиком; отдельного теста нет |
| 11 | `convert --out` молча писал пустой STL, если тел не осталось | `src/main.rs` (`run_convert`) | `regression`/`cli` — пустой вывод не создаётся |
| 12 | `check-batch` писал в отчёт пути с префиксом `\\?\` | `src/main.rs` (`plain_path`) | ручная проверка вывода батча |
| 13 | SDF: пустое поле молча давало пустой STL | `src/sdf.rs` (`Field::mesh`) | `regression::broken_sdf_specs_are_rejected` (`sdf_no_ops.json`) |
| 14 | SDF: `segments`/`points` трубки не были ограничены (переполнение и память), радиус трубки мог быть нулевым | `src/sdf.rs` | `sdf::tests::tube_rejects_unbounded_segments`, `tube_rejects_zero_radius`, `regression::…` |
| 15 | SDF: решётка с `size/h` больше usize падала на переполнении | `src/sdf.rs` (`Field::new`) | `sdf::tests::field_rejects_grid_that_overflows_usize` |
| 16 | SDF: порядок компонент зависел от обхода хеш-таблицы | `src/sdf.rs` (`components`) | детерминированная сортировка по первому треугольнику |
| 17 | 3MF: `xml_escape` пропускал не-символы (U+xFFFE/U+xFFFF) — невалидный XML | `src/three_mf.rs` | `three_mf::tests::escapes_xml_special_characters_and_drops_control` |
| 18 | 3MF: `parse_id` принимал id ≥ 2^31, хотя схема ограничивает `ST_ResourceID` | `src/three_mf.rs` | `three_mf::tests::rejects_ids_outside_schema_range` |
| 19 | Python-клиент читал вывод ядра в локали (cp1251): пути с кириллицей «исчезали» | `python/geo_client.py` (`run`) | ручная проверка на кириллическом каталоге |
| 20 | Python-клиент: таймаут и ошибка запуска падали сырым исключением; кривой `extruder` — тоже | `python/geo_client.py` | `GeoError` во всех трёх случаях |
| 21 | MCP: `params` не-объект ронял сервер; результат батча терялся; схема ответа не проверялась | `mcp/geo_engine_mcp.py` | `python mcp/self_test_client.py` в `verify_all.py` |
| 22 | `tools/verify_real_3mf.py` применял матрицу 3MF как транспонированную | `tools/verify_real_3mf.py` (`apply`) | сверка 5 реальных моделей в `verify_all.py` |
| 23 | `tools/verify_real_3mf.py` падал, если реальной модели нет на диске | `tools/verify_real_3mf.py` | SKIP вместо падения |

## Проверено — менять не нужно

| Что | Вывод | Основание |
| --- | --- | --- |
| 3MF `id="0"` отклоняется | Так и должно быть | `ST_ResourceID` в схеме 3MF — `xs:positiveInteger` с `maxExclusive 2147483648` |
| В `[Content_Types].xml` нет `Default` для `config` | Так пишет сам Bambu/OrcaSlicer | исходник `bbs_3mf.cpp`: только `rels`, `model`, `png`, `jpg`, `jpeg`, `json`, `gcode` |
| Глубина вложенности компонентов 3MF (`depth <= MAX`) | Эффективная глубина на 1 больше константы, но это не ошибка | стек не переполняется, поведение задокументировано |

## Осталось

| Что | Где | Почему важно |
| --- | --- | --- |
| `_pack_plates`: высота ряда берётся из первого объекта, а не максимум | `blender/geo_engine_addon.py` | раскладка наезжает при разной высоте |
| `world_geometry`: при `det < 0` не переворачивается обход граней | `blender/geo_engine_addon.py` | зеркальные объекты дают вывернутый меш |
| `export_plates_3mf`: одинаковые имена временных STL | `blender/geo_engine_addon.py` | коллизия файлов при совпадающих именах |
| `stl_import` может отсутствовать в старых сборках Blender | `blender/geo_engine_addon.py` | падение вместо понятного сообщения |
| `geo_sdf` в MCP не проверяет схему ответа | `mcp/geo_engine_mcp.py` | клиент молча прочитает чужой контракт |
| `compare_with_trimesh` не сверяет габарит | `python/geo_client.py` | golden-тест пропустит ошибку масштаба |
| Запись отчётов не атомарна | `src/main.rs` | оборванный JSON при падении посреди записи |
| Дубли имён объектов в `export-3mf` не проверяются | `src/main.rs` | Bambu может склеить объекты |
