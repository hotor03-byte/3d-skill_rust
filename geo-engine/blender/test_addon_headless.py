"""Headless-тест аддона geo-engine (Blender 3.6+/5.x).

Запуск:
    blender -b --factory-startup --python-exit-code 2 --python test_addon_headless.py

Проверяет без UI и без физической печати:
  1. экспорт бинарного STL из numpy;
  2. полный отчёт geo-engine по кубу (замкнутость, толщина 10 мм);
  3. применение лучшей ориентации: высота и центр совпадают с отчётом;
  4. сдвиг на стол и центрирование;
  5. раскладка нескольких моделей рядами: зазор, отступ, низ на Z = 0;
 6. раскладка на несколько пластин и экспорт одного 3MF с локальными координатами;
  6. ремонт: дубли граней, дыра, loose-вершина → замкнутый меш и чистый отчёт;
  7. чистый меш ремонт не меняет;
  8. матрица с масштабом отвергается;
  9. импорт 3MF/glTF через ядро;
  10. экспорт 3MF: состав пакета, имена объектов, пластина, профиль.

Тест не заменяет ручную проверку в UI и не печатает детали.
"""

import importlib.util
import json
import os
import struct
import sys
import xml.etree.ElementTree as ET
import zipfile

import bpy
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
ADDON = os.path.join(HERE, "geo_engine_addon.py")
EXE = os.path.join(os.path.dirname(HERE), "target", "release", "geo-engine.exe")

spec = importlib.util.spec_from_file_location("geo_engine_addon", ADDON)
addon = importlib.util.module_from_spec(spec)
spec.loader.exec_module(addon)
addon.register()

SCENE = bpy.context.scene
ST = SCENE.geo_settings
ST.exe = EXE
ST.place_mode = "ORIGIN"
ST.min_wall = 0.8
ST.auto_check = False
ST.max_triangles = 1_000_000

checks = []


def check(name, actual, expected, tol=1e-3):
    ok = abs(float(actual) - float(expected)) <= tol
    checks.append((name, ok, f"{actual!r} vs {expected!r}"))
    print(f"[{'ok' if ok else 'FAIL'}] {name}: {actual!r} (ожидалось {expected!r})")


def check_true(name, value):
    checks.append((name, bool(value), repr(value)))
    print(f"[{'ok' if value else 'FAIL'}] {name}: {value!r}")


BOX_TRIS = [
    (0, 2, 1), (0, 3, 2),          # низ, -Z
    (4, 5, 6), (4, 6, 7),          # верх, +Z
    (0, 1, 5), (0, 5, 4),          # перед, -Y
    (1, 2, 6), (1, 6, 5),          # право, +X
    (2, 3, 7), (2, 7, 6),          # зад, +Y
    (3, 0, 4), (3, 4, 7),          # лево, -X
]


def make_mesh(name, verts, tris):
    me = bpy.data.meshes.new(name)
    me.from_pydata([tuple(float(c) for c in v) for v in verts],
                   [], [tuple(int(i) for i in t) for t in tris])
    me.update()
    ob = bpy.data.objects.new(name, me)
    SCENE.collection.objects.link(ob)
    return ob


def make_box(name, sx, sy, sz, offset=(0.0, 0.0, 0.0), tris=None):
    ox, oy, oz = offset
    verts = [
        (0, 0, 0), (sx, 0, 0), (sx, sy, 0), (0, sy, 0),
        (0, 0, sz), (sx, 0, sz), (sx, sy, sz), (0, sy, sz),
    ]
    verts = [(x + ox, y + oy, z + oz) for x, y, z in verts]
    return make_mesh(name, verts, BOX_TRIS if tris is None else tris)


def stl_triangle_count(path):
    with open(path, "rb") as f:
        head = f.read(84)
    return struct.unpack("<I", head[80:84])[0], os.path.getsize(path)


def world_bbox(obj):
    geo = addon.world_geometry(obj)
    if geo is None:
        return None
    co = geo[0]
    lo = co.min(axis=0)
    hi = co.max(axis=0)
    return lo, hi, hi - lo, (lo + hi) * 0.5


def select(*objs):
    for ob in SCENE.objects:
        ob.select_set(False)
    for ob in objs:
        ob.select_set(True)
    bpy.context.view_layer.objects.active = objs[0]


# 1. Экспорт STL ------------------------------------------------------------
cube = make_box("cube10", 10.0, 10.0, 10.0)
out = os.path.join(HERE, "_test_cube.stl")
count = addon.export_object_stl(cube, out)
tris_in_file, size = stl_triangle_count(out)
check("export: треугольников", count, 12)
check("export: записано в STL", tris_in_file, 12)
check("export: размер файла", size, 84 + 12 * 50)

# 2. Полный отчёт -----------------------------------------------------------
select(cube)
reports, failures = addon.run_checks(bpy.context, [cube])
check_true("check: отчёт получен", len(reports) == 1 and not failures)
rep = reports[0]
check("check: треугольников в отчёте", rep["mesh"]["triangles"], 12)
check("check: объём куба", rep["mesh"]["volume_mm3"], 1000.0, tol=0.5)
check_true("check: в отчёте нет ошибок", rep["printability"]["ok"])
check("check: минимальная стенка", rep["thickness"]["min_mm"], 10.0, tol=0.05)
check_true("check: есть ориентация", bool(rep["orientation"]["best"]))

# 3. Ориентация: брусок 30x2x20 должен лечь на грань 30x20 ---------------
slab = make_box("slab", 30.0, 2.0, 20.0)
select(slab)
reports, failures = addon.run_checks(bpy.context, [slab])
check_true("orient: отчёт получен", len(reports) == 1 and not failures)
rep = reports[0]
best = rep["orientation"]["best"]
check("orient: лучшая высота в отчёте", best["height_mm"], 2.0, tol=0.05)
addon._save_reports(bpy.context, reports)
select(slab)
result = bpy.ops.geo.apply_orientation()
check_true("orient: оператор завершён", result == {"FINISHED"})
lo, hi, size, center = world_bbox(slab)
check("orient: высота после поворота", size[2], best["height_mm"], tol=0.01)
check("orient: низ на Z = 0", lo[2], 0.0, tol=1e-3)
check("orient: центр X = 0", center[0], 0.0, tol=1e-3)
check("orient: центр Y = 0", center[1], 0.0, tol=1e-3)
check_true("orient: отчёт помечен устаревшим",
           bool(addon._load_reports(bpy.context)[0].get("_stale")))

# 4. Сдвиг на стол и центр стола ------------------------------------------
slab.matrix_world.translation = (75.0, -40.0, 55.0)
bpy.context.view_layer.update()
select(slab)
ST.place_mode = "ORIGIN"
result = bpy.ops.geo.drop_to_bed()
check_true("drop: оператор завершён", result == {"FINISHED"})
lo, hi, size, center = world_bbox(slab)
check("drop: низ на Z = 0", lo[2], 0.0, tol=1e-3)
check("drop: центр X = 0", center[0], 0.0, tol=1e-3)
check("drop: центр Y = 0", center[1], 0.0, tol=1e-3)

ST.place_mode = "BED_CENTER"
select(slab)
result = bpy.ops.geo.drop_to_bed()
check_true("drop: оператор завершён (центр стола)", result == {"FINISHED"})
lo, hi, size, center = world_bbox(slab)
check("drop: центр X = стол/2", center[0], ST.bed_x * 0.5, tol=1e-3)
check("drop: центр Y = стол/2", center[1], ST.bed_y * 0.5, tol=1e-3)
ST.place_mode = "ORIGIN"

# 4a. Устаревший отчёт не применяется, сдвиг отчёт не устаревает --------
stale_box = make_box("stale_box", 10.0, 10.0, 10.0)
select(stale_box)
reports, _ = addon.run_checks(bpy.context, [stale_box])
addon._save_reports(bpy.context, reports)
addon._mark_stale(bpy.context, {"stale_box"})
before = world_bbox(stale_box)[3]
result = bpy.ops.geo.apply_orientation()
after = world_bbox(stale_box)[3]
check_true("stale: оператор отказал", result == {"CANCELLED"})
check("stale: положение не изменилось", after[0], before[0], tol=1e-6)

select(stale_box)
reports, _ = addon.run_checks(bpy.context, [stale_box])
addon._save_reports(bpy.context, reports)
select(stale_box)
bpy.ops.geo.drop_to_bed()
check_true("stale: после сдвига отчёт свежий",
           not addon._load_reports(bpy.context)[0].get("_stale"))


def bbox2d(obj):
    lo, hi, size, center = world_bbox(obj)
    return lo[0], lo[1], hi[0], hi[1]


# 4b. Раскладка на столе: ряды, зазор, отступ, низ на Z = 0 --------------
a = make_box("plate_a", 20.0, 20.0, 10.0, offset=(100.0, 0.0, 0.0))
b = make_box("plate_b", 30.0, 10.0, 5.0, offset=(0.0, 100.0, 0.0))
c = make_box("plate_c", 10.0, 10.0, 8.0, offset=(0.0, 0.0, 100.0))
layout_objs = [a, b, c]
select(*layout_objs)
ST.layout_gap = 5.0
ST.layout_margin = 3.0
ST.place_mode = "ORIGIN"
result = bpy.ops.geo.arrange_plate()
check_true("layout: оператор завершён", result == {"FINISHED"})
info = json.loads(SCENE["geo_last_layout"])
check("layout: разложено", info["placed"], 3)
check("layout: один ряд", info["rows"], 1)
check_true("layout: влезает в стол", info["fits_bed"])
check("layout: ширина с зазорами", info["width_mm"], 20 + 30 + 10 + 2 * 5, tol=1e-3)
check("layout: высота ряда", info["height_mm"], 20.0, tol=1e-3)

for ob in layout_objs:
    lo, hi, size, center = world_bbox(ob)
    check(f"layout: {ob.name} низ на Z = 0", lo[2], 0.0, tol=1e-3)

boxed = sorted((bbox2d(ob), ob.name) for ob in layout_objs)
for (_r1, n1), (_r2, n2) in zip(boxed, boxed[1:]):
    gap_x = _r2[0] - _r1[2]
    check(f"layout: зазор {n1}→{n2}", gap_x, 5.0, tol=1e-3)

xs = [r[0] for r, _ in boxed]
ys = [r[1] for r, _ in boxed]
xe = [r[2] for r, _ in boxed]
ye = [r[3] for r, _ in boxed]
check("layout: центр X = 0", (min(xs) + max(xe)) * 0.5, 0.0, tol=1e-3)
check("layout: центр Y = 0", (min(ys) + max(ye)) * 0.5, 0.0, tol=1e-3)

ST.place_mode = "BED_CENTER"
select(*layout_objs)
bpy.ops.geo.arrange_plate()
boxed = sorted(bbox2d(ob) for ob in layout_objs)
xs = [r[0] for r in boxed]
ys = [r[1] for r in boxed]
xe = [r[2] for r in boxed]
ye = [r[3] for r in boxed]
check("layout: центр X = стол/2",
      (min(xs) + max(xe)) * 0.5, ST.bed_x * 0.5, tol=1e-3)
check("layout: центр Y = стол/2",
      (min(ys) + max(ye)) * 0.5, ST.bed_y * 0.5, tol=1e-3)
check_true("layout: внутри отступа стола",
           min(xs) >= ST.layout_margin - 1e-3
           and min(ys) >= ST.layout_margin - 1e-3)

ST.bed_x, ST.bed_y = 40.0, 40.0
select(*layout_objs)
bpy.ops.geo.arrange_plate()
info = json.loads(SCENE["geo_last_layout"])
check_true("layout: тесный стол отмечен", not info["fits_bed"])

# два ряда: при столе 60 мм две модели по 30 не встают в один ряд
ST.bed_x, ST.bed_y = 60.0, 60.0
r1 = make_box("row_1", 30.0, 10.0, 4.0, offset=(0.0, 0.0, 0.0))
r2 = make_box("row_2", 30.0, 10.0, 4.0, offset=(0.0, 0.0, 50.0))
select(r1, r2)
bpy.ops.geo.arrange_plate()
info = json.loads(SCENE["geo_last_layout"])
check("layout: два ряда", info["rows"], 2)
check("layout: высота двух рядов", info["height_mm"], 10 + 5 + 10, tol=1e-3)
b1 = bbox2d(r1)
b2 = bbox2d(r2)
lower, upper = sorted((b1, b2), key=lambda r: r[1])
check("layout: зазор между рядами", upper[1] - lower[3], 5.0, tol=1e-3)

# высота ряда определяется самым высоким объектом, а не первым
vary_a = make_box("vary_a", 30.0, 10.0, 4.0)
vary_b = make_box("vary_b", 30.0, 30.0, 4.0)
ST.layout_gap = 5.0
ST.layout_margin = 0.0
ST.layout_rotate = False
select(vary_a, vary_b)
bpy.ops.geo.arrange_plate()
vary_info = json.loads(SCENE["geo_last_layout"])
check("layout: ряды разной высоты", vary_info["rows"], 2)
check("layout: общая высота разных рядов", vary_info["height_mm"], 45.0, tol=1e-3)
va, vb = sorted((bbox2d(vary_a), bbox2d(vary_b)), key=lambda r: r[1])
check("layout: зазор рядов разной высоты", vb[1] - va[3], 5.0, tol=1e-3)
ST.layout_rotate = True
ST.layout_margin = 5.0
ST.bed_x, ST.bed_y = 256.0, 256.0
ST.place_mode = "ORIGIN"

# одна модель: не раскладка, а постановка на стол
solo = make_box("solo", 12.0, 8.0, 6.0, offset=(50.0, 60.0, 70.0))
select(solo)
result = bpy.ops.geo.arrange_plate()
check_true("layout: одна модель завершена", result == {"FINISHED"})
lo, hi, size, center = world_bbox(solo)
check("layout: одна модель низ на Z = 0", lo[2], 0.0, tol=1e-3)
check("layout: одна модель центр X = 0", center[0], 0.0, tol=1e-3)

# 4c. Пакетная проверка одним вызовом и раскладка с поворотом -----------
batch_a = make_box("batch_a", 10.0, 10.0, 10.0, offset=(300.0, 0.0, 0.0))
batch_b = make_box("batch_b", 20.0, 5.0, 4.0, offset=(0.0, 300.0, 0.0))
reports, failures = addon.run_checks(bpy.context, [batch_a, batch_b])
check_true("batch: два отчёта без ошибок", len(reports) == 2 and not failures)
check_true("batch: отчёты по именам объектов",
           [r["_object"] for r in reports] == ["batch_a", "batch_b"])
check("batch: треугольников первой модели", reports[0]["mesh"]["triangles"], 12)
check("batch: габарит второй модели", reports[1]["mesh"]["size_mm"][0], 20.0,
      tol=1e-3)

empty = make_mesh("batch_empty", [], [])
reports, failures = addon.run_checks(bpy.context, [batch_a, empty])
check_true("batch: пустой меш в failures",
           len(reports) == 1 and len(failures) == 1 and "batch_empty" in failures[0])

ST.bed_x, ST.bed_y = 60.0, 60.0
ST.layout_gap = 5.0
ST.layout_margin = 3.0
ST.place_mode = "ORIGIN"
wide = make_box("rot_wide", 50.0, 10.0, 5.0, offset=(0.0, 0.0, 0.0))
deep = make_box("rot_deep", 10.0, 50.0, 5.0, offset=(0.0, 0.0, 40.0))
select(wide, deep)
bpy.ops.geo.arrange_plate()
info = json.loads(SCENE["geo_last_layout"])
check_true("rotate: раскладка влезает в стол", info["fits_bed"])
check_true("rotate: хотя бы одна модель повёрнута", info["rotated"] >= 1)
check("rotate: площадь меньше исходной",
      info["width_mm"] * info["height_mm"], 1250.0, tol=1e-3)

wide2 = make_box("rot_wide2", 50.0, 10.0, 5.0, offset=(0.0, 0.0, 80.0))
deep2 = make_box("rot_deep2", 10.0, 50.0, 5.0, offset=(0.0, 0.0, 120.0))
select(wide2, deep2)
ST.layout_rotate = False
bpy.ops.geo.arrange_plate()
info_no_rot = json.loads(SCENE["geo_last_layout"])
check("rotate: без поворота площадь больше",
      info_no_rot["width_mm"] * info_no_rot["height_mm"], 3250.0, tol=1e-3)
check("rotate: без поворота ничего не повёрнуто", info_no_rot["rotated"], 0)
check_true("rotate: без поворота не влезает в стол", not info_no_rot["fits_bed"])
ST.layout_rotate = True
ST.bed_x, ST.bed_y = 256.0, 256.0

# 4d. Перебор порядка укладки -------------------------------------------
ST.bed_x, ST.bed_y = 56.0, 56.0
ST.layout_gap = 5.0
ST.layout_margin = 3.0
ST.place_mode = "ORIGIN"
order_objs = [
    make_box("ord_a", 40.0, 20.0, 5.0, offset=(0.0, 0.0, 0.0)),
    make_box("ord_b", 20.0, 10.0, 5.0, offset=(0.0, 0.0, 10.0)),
    make_box("ord_c", 15.0, 10.0, 5.0, offset=(0.0, 0.0, 20.0)),
    make_box("ord_d", 15.0, 25.0, 5.0, offset=(0.0, 0.0, 30.0)),
]
order_items = []
for ob in order_objs:
    lo, size = addon._bounds(ob)
    order_items.append({"obj": ob, "sx": float(size[0]), "sy": float(size[1])})
base_order = addon._layout_order(order_items)
_, base_w, base_h = addon._pack_rows(
    [(order_items[i]["sx"], order_items[i]["sy"]) for i in base_order], 50.0, 5.0)
check("order: базовый порядок без поворотов", base_w * base_h, 2600.0, tol=1e-3)

select(*order_objs)
bpy.ops.geo.arrange_plate()
info = json.loads(SCENE["geo_last_layout"])
check("order: площадь с перебором", info["width_mm"] * info["height_mm"], 2200.0,
      tol=1e-3)
check("order: разложено", info["placed"], 4)


def xy_separation(ob1, ob2):
    r1, r2 = bbox2d(ob1), bbox2d(ob2)
    dx = max(r2[0] - r1[2], r1[0] - r2[2])
    dy = max(r2[1] - r1[3], r1[1] - r2[3])
    return max(dx, dy)


pairs = [(a, b) for i, a in enumerate(order_objs) for b in order_objs[i + 1:]]
check_true("order: модели не пересекаются и держат зазор",
           all(xy_separation(a, b) >= ST.layout_gap - 1e-3 for a, b in pairs))
check_true("order: все на столе",
           all(world_bbox(ob)[0][2] >= -1e-3 for ob in order_objs))

# 4e. Сначала лучшая ориентация ------------------------------------------
ST.layout_orient = True
orient_a = make_box("orient_slab", 30.0, 2.0, 20.0, offset=(0.0, 0.0, 0.0))
orient_b = make_box("orient_cube", 10.0, 10.0, 10.0, offset=(60.0, 0.0, 0.0))
select(orient_a, orient_b)
bpy.ops.geo.arrange_plate()
info = json.loads(SCENE["geo_last_layout"])
check("orient: повёрнуто в ориентацию", info["oriented"], 2)
lo, hi, size, center = world_bbox(orient_a)
check("orient: брусок лёг на грань 30x20", size[2], 2.0, tol=0.01)
check("orient: низ на Z = 0", lo[2], 0.0, tol=1e-3)
reports_now = {r.get("_object"): r for r in addon._load_reports(bpy.context)}
check_true("orient: отчёт помечен устаревшим",
           reports_now.get("orient_slab", {}).get("_stale") is True)
ST.layout_orient = False
ST.bed_x, ST.bed_y = 256.0, 256.0

# 4f. Автоматическая раскладка и экспорт нескольких пластин -----------------
ST.bed_x, ST.bed_y = 40.0, 40.0
ST.place_mode = "BED_CENTER"
ST.layout_margin = 2.0
ST.layout_gap = 2.0
multi_objs = [
    make_box("multi_a", 20.0, 20.0, 10.0),
    make_box("multi_b", 20.0, 20.0, 10.0, offset=(30.0, 0.0, 0.0)),
    make_box("multi_c", 20.0, 20.0, 10.0, offset=(60.0, 0.0, 0.0)),
]
select(*multi_objs)
result = bpy.ops.geo.arrange_plates()
check_true("multi: оператор раскладки завершён", result == {"FINISHED"})
multi = json.loads(SCENE["geo_last_layout"])
check_true("multi: создано больше одной пластины", multi["plate_count"] > 1)
check("multi: все модели размещены", multi["placed"], 3)
check_true("multi: пластины стоят рядом в сцене",
           len({offset[0] for offset in multi["scene_offsets"]}) == multi["plate_count"])
check_true("multi: локальные координаты помещаются на стол",
           all(0.0 <= world_bbox(obj)[0][0] - multi["scene_offsets"][item["plate"] - 1][0]
               and world_bbox(obj)[1][0] - multi["scene_offsets"][item["plate"] - 1][0] <= ST.bed_x + 1e-3
               and 0.0 <= world_bbox(obj)[0][1]
               and world_bbox(obj)[1][1] <= ST.bed_y + 1e-3
               for item in multi["objects"]
               for obj in multi_objs if obj.name == item["name"]))
ST.export_multi_plate = True
ST.export_plate = "Мульти"
multi_package = os.path.join(HERE, "_test_multi.3mf")


def export_result(path):
    try:
        return bpy.ops.geo.export_3mf(filepath=path)
    except RuntimeError:
        return {"CANCELLED"}


result = bpy.ops.geo.export_3mf(filepath=multi_package)
check_true("multi: экспорт завершён", result == {"FINISHED"})
check_true("multi: 3MF создан", os.path.isfile(multi_package))
with zipfile.ZipFile(multi_package) as archive:
    multi_model = archive.read("3D/3dmodel.model").decode("utf-8")
    multi_settings = archive.read("Metadata/model_settings.config").decode("utf-8")
check("multi: пластин в 3MF", multi_settings.count("<plate>"), multi["plate_count"])
check("multi: объектов в 3MF", multi_settings.count("<object id="), 3)
multi_root = ET.fromstring(multi_model)
ns = {"m": "http://schemas.microsoft.com/3dmanufacturing/core/2015/02"}
multi_vertices = multi_root.findall(".//m:vertex", ns)
check_true("multi: экспортированная геометрия в координатах пластины",
           all(0.0 <= float(v.attrib["x"]) <= ST.bed_x + 1e-3
               and 0.0 <= float(v.attrib["y"]) <= ST.bed_y + 1e-3
               for v in multi_vertices))
multi_objs[0].location.x += 1.0
result = export_result(multi_package)
check_true("multi: устаревшая раскладка отклонена", result == {"CANCELLED"})

# совпадающие безопасные имена не должны затирать временные STL
collision_a = make_box("collision:a", 10.0, 10.0, 2.0)
collision_b = make_box("collision?a", 10.0, 10.0, 2.0)
select(collision_a, collision_b)
bpy.ops.geo.arrange_plates()
collision_layout = json.loads(SCENE["geo_last_layout"])
check_true("multi: коллизионные имена на одной пластине",
           collision_layout["plate_count"] == 1)
collision_package = os.path.join(HERE, "_test_collision.3mf")
result = bpy.ops.geo.export_3mf(filepath=collision_package)
check_true("multi: экспорт коллизионных имён завершён", result == {"FINISHED"})
with zipfile.ZipFile(collision_package) as archive:
    collision_model = archive.read("3D/3dmodel.model").decode("utf-8")
    collision_settings = archive.read("Metadata/model_settings.config").decode("utf-8")
check("multi: коллизионные STL не затираются", collision_model.count("<triangle "), 24)
check_true("multi: исходные имена сохранены",
           "collision:a" in collision_settings and "collision?a" in collision_settings)

ST.export_multi_plate = False
ST.export_plate = ""
ST.place_mode = "ORIGIN"
ST.bed_x, ST.bed_y = 256.0, 256.0
ST.layout_margin = 5.0
ST.layout_gap = 3.0

# 5. Ремонт: дубли, дыра, loose ------------------------------------------
broken_tris = [t for t in BOX_TRIS if t not in ((4, 5, 6), (4, 6, 7))]
broken_tris = broken_tris + broken_tris          # дубли оставшихся граней
broken = make_box("broken", 10.0, 10.0, 10.0, tris=broken_tris)
broken.data.vertices.add(1)
broken.data.vertices[-1].co = (200.0, 200.0, 200.0)   # loose-вершина

select(broken)
reports, _ = addon.run_checks(bpy.context, [broken])
check_true("repair: до ремонта есть ошибки", not reports[0]["printability"]["ok"])
check_true("repair: до ремонта не замкнут",
           reports[0]["topology"]["closed"] is False)

stats = addon.repair_object(broken, ST)
check("repair: дублей удалено", stats["duplicates_removed"], 10)
check_true("repair: дыра заполнена", stats["holes_filled"] >= 2)
check_true("repair: loose убран", stats["loose_removed"] >= 1)
check("repair: вершин после", stats["after_vertices"], 8)
check("repair: граней после", stats["after_faces"], 12)

select(broken)
reports, failures = addon.run_checks(bpy.context, [broken])
check_true("repair: отчёт после ремонта", len(reports) == 1 and not failures)
rep = reports[0]
topo = rep["topology"]
check("repair: граничных рёбер", topo["boundary_edges"], 0)
check("repair: non-manifold рёбер", topo["non_manifold_edges"], 0)
check("repair: дублей граней", topo["duplicate_faces"], 0)
check_true("repair: меш замкнут", topo["closed"])
check_true("repair: ошибок печатаемости нет", rep["printability"]["ok"])

# 5b. Дубли с разными индексами вершин (типичный STL) --------------------
split_verts = []
split_tris = []
for _ in range(2):
    base = len(split_verts)
    for corner in [(0, 0, 0), (10, 0, 0), (10, 10, 0), (0, 10, 0),
                   (0, 0, 10), (10, 0, 10), (10, 10, 10), (0, 10, 10)]:
        split_verts.append(corner)
    split_tris.extend(tuple(i + base for i in t) for t in BOX_TRIS)
doubled = make_mesh("doubled", split_verts, split_tris)
stats = addon.repair_object(doubled, ST)
check("split: граней до", stats["before_faces"], 24)
check("split: вершин после", stats["after_vertices"], 8)
check("split: граней после", stats["after_faces"], 12)

# 6. Чистый меш не меняется ----------------------------------------------
clean = make_box("clean", 10.0, 10.0, 10.0)
stats = addon.repair_object(clean, ST)
check("clean: вершины не изменились",
      stats["after_vertices"], stats["before_vertices"])
check("clean: грани не изменились", stats["after_faces"], stats["before_faces"])

# 7. Матрица с масштабом отвергается -------------------------------------
check_true("matrix: единичная принимается", addon._valid_rotation(
    [[1, 0, 0], [0, 1, 0], [0, 0, 1]]))
check_true("matrix: масштаб отвергается", not addon._valid_rotation(
    [[2, 0, 0], [0, 1, 0], [0, 0, 1]]))
check_true("matrix: отражение отвергается", not addon._valid_rotation(
    [[-1, 0, 0], [0, 1, 0], [0, 0, 1]]))

# 7a. Отрицательный масштаб не выворачивает экспортируемые грани -----------
from mathutils import Matrix
mirrored = make_box("mirrored", 10.0, 10.0, 10.0)
mirrored.matrix_world = Matrix.Diagonal((-1.0, 1.0, 1.0, 1.0))
bpy.context.view_layer.update()
mirrored_reports, mirrored_failures = addon.run_checks(bpy.context, [mirrored])
check_true("mirror: отчёт получен", len(mirrored_reports) == 1 and not mirrored_failures)
check("mirror: объём положительный", mirrored_reports[0]["mesh"]["volume_mm3"], 1000.0,
      tol=0.5)
check_true("mirror: нормали не вывернуты",
           all(issue["code"] != "INVERTED_NORMALS"
               for issue in mirrored_reports[0]["printability"]["issues"]))

# 7b. Импортёр STL: новый оператор, старый аддон и понятный отказ ----------
from types import SimpleNamespace
from unittest.mock import Mock, patch
modern_ops = SimpleNamespace(wm=SimpleNamespace(stl_import=Mock()),
                             import_mesh=SimpleNamespace(stl=Mock()))
with patch.object(addon, "bpy", SimpleNamespace(ops=modern_ops)):
    addon._import_stl_file("model.stl")
modern_ops.wm.stl_import.assert_called_once_with(filepath="model.stl")
modern_ops.import_mesh.stl.assert_not_called()
legacy_ops = SimpleNamespace(wm=SimpleNamespace(),
                             import_mesh=SimpleNamespace(stl=Mock()))
with patch.object(addon, "bpy", SimpleNamespace(ops=legacy_ops)):
    addon._import_stl_file("model.stl")
legacy_ops.import_mesh.stl.assert_called_once_with(filepath="model.stl")
try:
    with patch.object(addon, "bpy", SimpleNamespace(
            ops=SimpleNamespace(wm=SimpleNamespace(), import_mesh=SimpleNamespace()))):
        addon._import_stl_file("model.stl")
    check_true("stl: отсутствие импортёра даёт понятную ошибку", False)
except RuntimeError as err:
    check_true("stl: отсутствие импортёра даёт понятную ошибку",
               "импортёр STL" in str(err) and "Import-Export: STL" in str(err))

# 8. Импорт через ядро --------------------------------------------------
EXAMPLES = os.path.join(os.path.dirname(HERE), "examples")

before = set(bpy.data.objects)
result = bpy.ops.geo.import_model(filepath=os.path.join(EXAMPLES, "touching_cubes.3mf"))
check_true("import: 3MF оператор завершён", result == {"FINISHED"})
imported = [o for o in bpy.data.objects if o not in before]
check("import: 3MF объектов", len(imported), 2)
check_true("import: имена по исходнику",
           sorted(o.name for o in imported) == ["touching_cubes_1", "touching_cubes_2"])
for ob in imported:
    lo, hi, size, center = world_bbox(ob)
    check(f"import: {ob.name} габарит X", size[0], 10.0, tol=1e-3)
    check(f"import: {ob.name} граней", len(ob.data.polygons), 12)
centers = sorted(world_bbox(o)[3][0] for o in imported)
check("import: тела не слиты", centers[1] - centers[0], 10.0, tol=1e-3)

reports, failures = addon.run_checks(bpy.context, imported)
check_true("import: отчёт по импортированным", len(reports) == 2 and not failures)
check_true("import: тела замкнуты", all(r["topology"]["closed"] for r in reports))
check_true("import: без non-manifold",
           all(r["topology"]["non_manifold_edges"] == 0 for r in reports))

before = set(bpy.data.objects)
result = bpy.ops.geo.import_model(filepath=os.path.join(EXAMPLES, "cube.gltf"))
check_true("import: glTF оператор завершён", result == {"FINISHED"})
gltf_objs = [o for o in bpy.data.objects if o not in before]
check("import: glTF объектов", len(gltf_objs), 1)
check_true("import: glTF имя", gltf_objs[0].name == "cube")
lo, hi, size, center = world_bbox(gltf_objs[0])
check("import: glTF габарит в мм", size[2], 10.0, tol=1e-3)

def import_result(path):
    """Оператор с report(ERROR) при вызове через bpy.ops бросает RuntimeError."""
    try:
        return bpy.ops.geo.import_model(filepath=path)
    except RuntimeError:
        return {"CANCELLED"}


before = set(bpy.data.objects)
result = import_result(ADDON)
check_true("import: неподдерживаемый формат отклонён", result == {"CANCELLED"})
result = import_result(os.path.join(EXAMPLES, "нет-такого.3mf"))
check_true("import: отсутствующий файл отклонён", result == {"CANCELLED"})
check("import: при отказе объекты не созданы",
      len([o for o in bpy.data.objects if o not in before]), 0)

# 8a. Экспорт 3MF для Bambu Studio ---------------------------------------
export_dir = os.path.join(HERE, "_test_export")
os.makedirs(export_dir, exist_ok=True)
package = os.path.join(export_dir, "plate.3mf")
profile = os.path.join(export_dir, "profile.json")
with open(profile, "w", encoding="utf-8") as f:
    json.dump({"printer_model": "X1C", "layer_height": "0.2"}, f)

ST.export_plate = "Тест & <1>"
ST.export_profile = profile
select(cube, slab)
result = bpy.ops.geo.export_3mf(filepath=package)
check_true("export3mf: оператор завершён", result == {"FINISHED"})
check_true("export3mf: файл создан", os.path.isfile(package))

with zipfile.ZipFile(package) as archive:
    names = set(archive.namelist())
    model_xml = archive.read("3D/3dmodel.model").decode("utf-8")
    settings_xml = archive.read("Metadata/model_settings.config").decode("utf-8")
    embedded = archive.read("Metadata/project_settings.config").decode("utf-8")

check_true("export3mf: состав пакета",
           {"3D/3dmodel.model", "Metadata/model_settings.config"} <= names)
check_true("export3mf: профиль встроен без изменений",
           json.loads(embedded) == {"printer_model": "X1C", "layer_height": "0.2"})
check("export3mf: объектов в модели", model_xml.count("<object "), 2)
check("export3mf: объектов в настройках", settings_xml.count("<object id="), 2)
check_true("export3mf: имена объектов из Blender",
           "cube10" in settings_xml and "slab" in settings_xml)
check_true("export3mf: имя пластины экранировано",
           "Тест &amp; &lt;1&gt;" in settings_xml)
check("export3mf: треугольников", model_xml.count("<triangle "), 24)


bad_profile = os.path.join(export_dir, "bad_profile.json")
with open(bad_profile, "w", encoding="utf-8") as f:
    json.dump([1, 2, 3], f)
ST.export_profile = bad_profile
select(cube)
result = export_result(os.path.join(export_dir, "bad.3mf"))
check_true("export3mf: профиль не объект отклонён", result == {"CANCELLED"})
check_true("export3mf: битый пакет не записан",
           not os.path.isfile(os.path.join(export_dir, "bad.3mf")))

ST.export_profile = ""
for ob in SCENE.objects:
    ob.select_set(False)
result = export_result(os.path.join(export_dir, "empty.3mf"))
check_true("export3mf: без выделения отказ", result == {"CANCELLED"})
ST.export_plate = ""

# 9. Подсветка тонких стенок -------------------------------------------
plate = make_box("thin_plate", 20.0, 20.0, 0.5, offset=(0.0, 0.0, 0.0))
thick = make_box("thick_cube", 10.0, 10.0, 10.0, offset=(0.0, 0.0, 60.0))
select(plate, thick)
result = bpy.ops.geo.thin_heatmap()
check_true("heat: оператор завершён", result == {"FINISHED"})

stats = json.loads(SCENE["geo_last_thin"])
check("heat: объектов в сводке", len(stats), 2)
by_name = {s["object"]: s for s in stats}
check_true("heat: пластина помечена тонкой", by_name["thin_plate"]["thin"] > 0)
check("heat: у толстого куба тонких нет", by_name["thick_cube"]["thin"], 0)
check("heat: треугольников пластины", by_name["thin_plate"]["triangles"], 12)

for ob, expect_thin in ((plate, True), (thick, False)):
    me = ob.data
    check_true(f"heat: {ob.name} атрибут создан", addon.THIN_ATTR in me.color_attributes)
    attr = me.color_attributes[addon.THIN_ATTR]
    check_true(f"heat: {ob.name} домен CORNER", attr.domain == "CORNER")
    colors = np.empty(len(me.loops) * 4, dtype=np.float32)
    attr.data.foreach_get("color", colors)
    colors = colors.reshape(-1, 4)
    reds = int(np.sum(colors[:, 0] > 0.9))
    if expect_thin:
        check_true(f"heat: {ob.name} есть красные углы", reds > 0)
    else:
        check("heat: {0} красных углов нет".format(ob.name), reds, 0)

# несовпадение числа треугольников и карты должно отклоняться
try:
    addon.apply_thin_colors(plate, [1.0, 2.0], 0.8)
    check_true("heat: несовпадение длин отклонено", False)
except RuntimeError:
    check_true("heat: несовпадение длин отклонено", True)

select(plate, thick)
result = bpy.ops.geo.thin_clear()
check_true("heat: очистка завершена", result == {"FINISHED"})
check_true("heat: атрибуты удалены",
           all(addon.THIN_ATTR not in o.data.color_attributes for o in (plate, thick)))

# Итог --------------------------------------------------------------------
failed = [name for name, ok, _ in checks if not ok]
summary = {"checks": len(checks), "failed": failed}
print("@@JSON@@" + json.dumps(summary, ensure_ascii=False))

for path in (out, package, multi_package, collision_package, profile, bad_profile):
    try:
        os.remove(path)
    except OSError:
        pass
try:
    os.rmdir(export_dir)
except OSError:
    pass

if failed:
    raise AssertionError(f"провалено {len(failed)}: {failed}")
print("ВСЕ ПРОВЕРКИ ПРОЙДЕНЫ")
