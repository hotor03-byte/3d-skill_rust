"""Аддон Blender: проверка печати, ориентация и ремонт меша через geo-engine.

Установка:
    Edit → Preferences → Add-ons → Install from Disk → geo_engine_addon.py
    (или скопировать в .../scripts/addons/ и включить)

Использование:
    N-панель → вкладка "Geo":
      "Проверить печать"     - отчёт по каждому выделенному мешу;
      "Применить ориентацию" - повернуть объект в лучшую ориентацию из отчёта,
                               положить на стол и центрировать по XY;
      "На стол"              - только сдвиг: min Z = 0, центр XY на столе;
      "Разложить на столе"   - несколько моделей рядами, с зазором и отступом
                               от края, каждая низом на Z = 0; перебор порядка
                               укладки и поворота на 90° по минимуму площади,
                               по настройке - сначала лучшая ориентация;
      "Разложить на пластины" - минимальное число пластин, в сцене пластины
                               показываются рядом; свежую раскладку можно
                               экспортировать в один 3MF с локальными координатами;
      "Импорт через ядро"    - 3MF/GLB/glTF/OBJ/STL → объекты Blender: единицы
                               и трансформации приведены к мм, каждое тело
                               отдельным объектом;
      "Экспорт 3MF (Bambu)"  - выбранные объекты → 3MF-пакет с метаданными
                               пластины Bambu Studio и необязательным профилем
                               печати из Bambu Studio;
      "Подсветить тонкие стенки" - цветовой атрибут geo_thin по карте толщин
                               ядра: красный - тоньше порога, зелёный - норма;
      "Починить меш"         - сварка, дыры, нормали, дубли, loose-вершины,
                               затем (по настройке) повторная проверка.

Важно: аддон НЕ импортирует Rust в интерпретатор. Он выгружает меш в
временный бинарный STL напрямую из вершин (foreach_get, без bpy.ops) и
запускает отдельный бинарник. Blender = GPL, geo-engine = отдельный процесс.

Единицы: 1 единица Blender = 1 мм. STL не хранит единицы, поэтому масштаб
сцены аддон не пересчитывает.
"""

bl_info = {
    "name": "Geo Engine (print checks)",
    "author": "geo-engine",
    "version": (0, 14, 0),
    "blender": (3, 6, 0),
    "location": "View3D > Sidebar > Geo",
    "description": "Проверки печати, ориентация, раскладка, импорт, экспорт 3MF, подсветка и ремонт меша через geo-engine",
    "category": "Object",
}

import json
import math
import os
import struct
import subprocess
import tempfile

import bpy
from bpy.props import (
    BoolProperty,
    EnumProperty,
    FloatProperty,
    IntProperty,
    PointerProperty,
    StringProperty,
)
from bpy.types import Operator, Panel, PropertyGroup

try:
    import numpy as np
except ImportError:  # Blender всегда несёт numpy, но на всякий случай
    np = None

try:
    import bmesh
except ImportError:  # bmesh есть в любом Blender, но импорт не должен ронять аддон
    bmesh = None


# ---------------------------------------------------------------- общие помощники

def _exe_path(settings) -> str:
    """Путь к бинарнику: пусто и "geo-engine" означают поиск в PATH."""
    raw = settings.exe.strip()
    if not raw or raw == "geo-engine":
        return "geo-engine"
    return bpy.path.abspath(raw)


def _selected_meshes(context) -> list:
    return [o for o in context.selected_objects if o.type == "MESH"]


def _object_mode(context) -> None:
    """Выйти из Edit/Sculpt в Object: правка mesh-данных требует Object mode."""
    ob = context.view_layer.objects.active
    if ob is not None and ob.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")


def _load_reports(context) -> list:
    raw = context.scene.get("geo_last_reports")
    if not raw:
        return []
    try:
        return json.loads(raw)
    except (json.JSONDecodeError, TypeError):
        return []


def _save_reports(context, reports: list) -> None:
    context.scene["geo_last_reports"] = json.dumps(reports, ensure_ascii=False)


def _report_for(reports: list, name: str):
    for rep in reports:
        if rep.get("_object") == name:
            return rep
    return None


def _mark_stale(context, names: set) -> None:
    """После поворота или ремонта старый отчёт больше не соответствует мешу."""
    reports = _load_reports(context)
    changed = False
    for rep in reports:
        if rep.get("_object") in names:
            rep["_stale"] = True
            changed = True
    if changed:
        _save_reports(context, reports)


def _merge_reports(context, fresh: list) -> None:
    """Свежие отчёты заменяют старые записи по тем же объектам."""
    names = {r.get("_object") for r in fresh}
    reports = [r for r in _load_reports(context) if r.get("_object") not in names]
    reports.extend(fresh)
    _save_reports(context, reports)


# ---------------------------------------------------------------- экспорт STL

def _write_binary_stl(path: str, verts: "np.ndarray", tris: "np.ndarray") -> None:
    """Пишет бинарный STL напрямую из numpy-массивов. Без bpy.ops."""
    v = verts[tris]                      # (T, 3, 3)
    n = np.cross(v[:, 1] - v[:, 0], v[:, 2] - v[:, 0])
    ln = np.linalg.norm(n, axis=1, keepdims=True)
    ln[ln == 0] = 1.0
    n = n / ln

    rec = np.zeros(len(tris), dtype=[
        ("n", "<f4", (3,)), ("v", "<f4", (3, 3)), ("attr", "<u2"),
    ])
    rec["n"] = n
    rec["v"] = v
    with open(path, "wb") as f:
        f.write(b"geo-engine addon".ljust(80, b"\0"))
        f.write(struct.pack("<I", len(tris)))
        f.write(rec.tobytes())


def world_geometry(obj, max_triangles: int = 0):
    """Треугольники объекта в мировых координатах (модификаторы применены).

    Возвращает (verts float32 (N,3), tris int32 (T,3)) или None для пустого меша.
    """
    if np is None:
        raise RuntimeError("нет numpy")

    deps = bpy.context.evaluated_depsgraph_get()
    ev = obj.evaluated_get(deps)            # модификаторы уже применены
    me = ev.to_mesh()
    try:
        try:
            me.calc_loop_triangles()
        except AttributeError:              # в новых версиях триангуляция ленивая
            pass
        nv = len(me.vertices)
        nt = len(me.loop_triangles)
        if nv == 0 or nt == 0:
            return None
        if max_triangles and nt > max_triangles:
            raise ValueError(f"{obj.name}: {nt} треугольников, предел {max_triangles}")

        co = np.empty(nv * 3, dtype=np.float32)
        me.vertices.foreach_get("co", co)
        co = co.reshape(nv, 3).astype(np.float64)

        # мировая матрица: локальные координаты → мировые
        mw = np.array(ev.matrix_world, dtype=np.float64)
        co = co @ mw[:3, :3].T + mw[:3, 3]

        idx = np.empty(nt * 3, dtype=np.int32)
        me.loop_triangles.foreach_get("vertices", idx)
        idx = idx.reshape(-1, 3)
        if np.linalg.det(mw[:3, :3]) < 0.0:
            # Отражение меняет ориентацию базиса, поэтому обход граней тоже меняется.
            idx = idx[:, [0, 2, 1]]
        return co.astype(np.float32), idx
    finally:
        ev.to_mesh_clear()


def export_object_stl(obj, path: str, max_triangles: int = 0,
                      offset: tuple[float, float, float] = (0.0, 0.0, 0.0)) -> int:
    """Выгружает объект в бинарный STL. Возвращает число треугольников."""
    geo = world_geometry(obj, max_triangles=max_triangles)
    if geo is None:
        return 0
    co, idx = geo
    if offset != (0.0, 0.0, 0.0):
        co = co - np.asarray(offset, dtype=np.float32)
    _write_binary_stl(path, co, idx)
    return len(idx)


# ---------------------------------------------------------------- ориентация и стол

def _valid_rotation(matrix) -> bool:
    """Проверяет, что матрица 3x3 - собственный поворот (det = +1)."""
    try:
        m = np.asarray(matrix, dtype=np.float64)
    except (TypeError, ValueError):
        return False
    if m.shape != (3, 3) or not np.isfinite(m).all():
        return False
    if abs(float(np.linalg.det(m)) - 1.0) > 1e-3:
        return False
    if abs(float(np.linalg.norm(m @ m.T - np.eye(3)))) > 1e-3:
        return False
    return True


def apply_orientation(obj, matrix) -> None:
    """Поворачивает объект матрицей из отчёта.

    В отчёте `matrix[i]` - это i-я новая ось в исходной системе координат,
    то есть строки. Поворот геометрии - транспонирование: p' = M^T p.
    """
    from mathutils import Matrix

    if not _valid_rotation(matrix):
        raise ValueError("матрица ориентации не является поворотом")
    rows = tuple(
        tuple(float(matrix[j][i]) for j in range(3)) for i in range(3)
    )
    obj.matrix_world = Matrix(rows).to_4x4() @ obj.matrix_world
    bpy.context.view_layer.update()


def place_on_plate(obj, mode: str, bed_x: float, bed_y: float) -> bool:
    """min Z = 0, центр XY - в начале координат или в центре стола."""
    from mathutils import Matrix

    geo = world_geometry(obj)
    if geo is None:
        return False
    co = geo[0]
    lo = co.min(axis=0)
    hi = co.max(axis=0)
    if mode == "BED_CENTER":
        cx, cy = bed_x * 0.5, bed_y * 0.5
    else:
        cx, cy = 0.0, 0.0
    shift = (
        float(cx - (lo[0] + hi[0]) * 0.5),
        float(cy - (lo[1] + hi[1]) * 0.5),
        float(-lo[2]),
    )
    obj.matrix_world = Matrix.Translation(shift) @ obj.matrix_world
    bpy.context.view_layer.update()
    return True


def _bounds(obj):
    """Мировые габариты объекта: (min xyz, size xyz) или None."""
    geo = world_geometry(obj)
    if geo is None:
        return None
    co = geo[0]
    lo = co.min(axis=0)
    hi = co.max(axis=0)
    return lo, hi - lo


def _pack_rows(sizes: list, usable_w: float, gap: float) -> tuple:
    """Полки по ширине стола. sizes — список (w, h) в порядке укладки.

    Возвращает (rows, total_w, total_h); в row["items"] лежат
    (позиция в sizes, w, h).
    """
    rows = []
    row = []
    row_w = 0.0
    row_h = 0.0
    for index, (w, h) in enumerate(sizes):
        extra = w if not row else gap + w
        if row and row_w + extra > usable_w + 1e-6:
            rows.append({"items": row, "width": row_w, "height": row_h})
            row = []
            row_w = 0.0
            row_h = 0.0
            extra = w
        row.append((index, w, h))
        row_w += extra
        row_h = max(row_h, h)
    if row:
        rows.append({"items": row, "width": row_w, "height": row_h})
    total_w = max(r["width"] for r in rows)
    total_h = sum(r["height"] for r in rows) + gap * (len(rows) - 1)
    return rows, total_w, total_h


def _layout_order(items: list) -> list:
    """Порядок укладки: по убыванию большей стороны, затем меньшей, затем имя."""
    return sorted(
        range(len(items)),
        key=lambda i: (-round(max(items[i]["sx"], items[i]["sy"]), 6),
                       -round(min(items[i]["sx"], items[i]["sy"]), 6),
                       items[i]["obj"].name),
    )


def _choose_rotations(items: list, order: list, usable_w: float, gap: float) -> tuple:
    """Жадно решает, какие модели повернуть на 90° вокруг Z.

    Для каждой модели в порядке укладки перебираются оба варианта и берётся тот,
    что даёт меньшую высоту раскладки (при равенстве — без поворота).
    Возвращает (rotations, sizes) в индексах items.
    """
    sizes = [(it["sx"], it["sy"]) for it in items]
    rotations = [False] * len(items)
    for position, index in enumerate(order):
        best = None
        for rotate in (False, True):
            if rotate:
                w, h = items[index]["sy"], items[index]["sx"]
            else:
                w, h = items[index]["sx"], items[index]["sy"]
            trial = [sizes[i] for i in order[:position]] + [(w, h)]
            _, tw, th = _pack_rows(trial, usable_w, gap)
            key = (round(th, 6), round(tw, 6), rotate)
            if best is None or key < best[0]:
                best = (key, rotate, (w, h))
        rotations[index] = best[1]
        sizes[index] = best[2]
    return rotations, sizes


def _candidate_orders(items: list) -> list:
    """Порядки-кандидаты: основной плюс сортировки по площади, высоте и ширине."""
    indices = list(range(len(items)))
    base = _layout_order(items)
    by_area = sorted(
        indices,
        key=lambda i: (-round(items[i]["sx"] * items[i]["sy"], 6), base.index(i)),
    )
    by_height = sorted(
        indices,
        key=lambda i: (-round(items[i]["sy"], 6), -round(items[i]["sx"], 6),
                       items[i]["obj"].name),
    )
    by_width = sorted(
        indices,
        key=lambda i: (-round(items[i]["sx"], 6), -round(items[i]["sy"], 6),
                       items[i]["obj"].name),
    )
    orders = [base]
    for candidate in (by_area, by_height, by_width):
        if candidate not in orders:
            orders.append(candidate)
    return orders


def _best_layout(items: list, usable_w: float, gap: float, rotate: bool) -> tuple:
    """Перебирает порядки (и повороты), берёт раскладку с минимальной площадью.

    Возвращает (order, rotations, sizes): порядок индексов, флаги поворота и
    размеры (w, h) по индексам items. Первый кандидат - основной порядок, поэтому
    без выигрыша раскладка не меняется.
    """
    best = None
    for order in _candidate_orders(items):
        base_sizes = [(items[i]["sx"], items[i]["sy"]) for i in order]
        _, width, height = _pack_rows(base_sizes, usable_w, gap)
        rotations = [False] * len(items)
        sizes = {i: (items[i]["sx"], items[i]["sy"]) for i in range(len(items))}
        if rotate:
            flags, rot_sizes = _choose_rotations(items, order, usable_w, gap)
            _, rot_w, rot_h = _pack_rows([rot_sizes[i] for i in order], usable_w, gap)
            if rot_w * rot_h < width * height - 1e-6:
                rotations = flags
                sizes = {i: rot_sizes[i] for i in range(len(items))}
                width, height = rot_w, rot_h
        key = (round(width * height, 6), round(height, 6), round(width, 6))
        if best is None or key < best[0]:
            best = (key, order, rotations, sizes)
    return best[1], best[2], best[3]


def arrange_on_plate(context, objs: list, bed_x: float, bed_y: float,
                     margin: float, gap: float, mode: str,
                     rotate: bool = True) -> dict:
    """Раскладка объектов полками на столе: столбцы по X, ряды по Y.

    Объекты укладываются в ряды, пока ряд помещается в ширину стола. Между
    объектами `gap`, от края `margin`, каждый опускается на стол (min Z = 0).
    При `rotate` модели могут поворачиваться на 90° вокруг Z. Перебираются
    несколько порядков укладки; берётся вариант с минимальной площадью.
    """
    from mathutils import Matrix

    items = []
    skipped = []
    for obj in objs:
        bounds = _bounds(obj)
        if bounds is None:
            skipped.append(obj.name)
            continue
        lo, size = bounds
        items.append({
            "obj": obj,
            "lo": lo,
            "sx": float(size[0]),
            "sy": float(size[1]),
        })
    if not items:
        return {"placed": 0, "skipped": skipped, "rows": 0, "rotated": 0,
                "width_mm": 0.0, "height_mm": 0.0, "fits_bed": False}

    margin = max(margin, 0.0)
    gap = max(gap, 0.0)
    usable_w = max(bed_x - 2.0 * margin, 1e-6)

    order, rotations, sizes = _best_layout(items, usable_w, gap, rotate)

    rotated = 0
    for index, it in enumerate(items):
        if rotations[index]:
            it["obj"].matrix_world = (
                Matrix.Rotation(math.pi * 0.5, 4, "Z") @ it["obj"].matrix_world
            )
            rotated += 1
    if rotated:
        bpy.context.view_layer.update()
        for it in items:
            bounds = _bounds(it["obj"])
            if bounds is not None:
                it["lo"] = bounds[0]

    rows, total_w, total_h = _pack_rows([sizes[i] for i in order], usable_w, gap)

    if mode == "BED_CENTER":
        x0 = (bed_x - total_w) * 0.5
        y0 = (bed_y - total_h) * 0.5
    else:
        x0 = -total_w * 0.5
        y0 = -total_h * 0.5

    placed = 0
    y_cursor = y0
    for r in rows:
        x_cursor = x0
        for position, w, _h in r["items"]:
            it = items[order[position]]
            shift = (
                float(x_cursor - it["lo"][0]),
                float(y_cursor - it["lo"][1]),
                float(-it["lo"][2]),
            )
            it["obj"].matrix_world = (
                Matrix.Translation(shift) @ it["obj"].matrix_world
            )
            x_cursor += w + gap
            placed += 1
        y_cursor += r["height"] + gap

    bpy.context.view_layer.update()
    fits = (total_w <= bed_x + 1e-6) and (total_h <= bed_y + 1e-6)
    return {
        "placed": placed,
        "skipped": skipped,
        "rows": len(rows),
        "rotated": rotated,
        "width_mm": round(total_w, 4),
        "height_mm": round(total_h, 4),
        "fits_bed": bool(fits),
    }


def _pack_plates(sizes: list, order: list, usable_w: float, usable_h: float,
                 gap: float) -> list:
    """Раскладывает модели по полкам на минимальное число пластин."""
    plates = []
    current = None
    for index in order:
        w, h = sizes[index]
        if w > usable_w + 1e-6 or h > usable_h + 1e-6:
            plates.append({
                "rows": [],
                "width": w,
                "height": h,
                "oversized": True,
                "items": [index],
            })
            current = None
            continue
        if current is None:
            current = {
                "rows": [],
                "width": 0.0,
                "height": 0.0,
                "oversized": False,
                "items": [],
            }
            plates.append(current)
        row = current["rows"][-1] if current["rows"] else None
        if row is not None and row["width"] + gap + w > usable_w + 1e-6:
            row = None
        if row is None:
            added_h = h if not current["rows"] else gap + h
            if current["rows"] and current["height"] + added_h > usable_h + 1e-6:
                current = {
                    "rows": [],
                    "width": 0.0,
                    "height": 0.0,
                    "oversized": False,
                    "items": [],
                }
                plates.append(current)
            row = {"items": [], "width": 0.0, "height": h}
            current["rows"].append(row)
            current["height"] += h if len(current["rows"]) == 1 else gap + h
        row["height"] = max(row["height"], h)
        row["items"].append((index, w, h))
        row["width"] += w if len(row["items"]) == 1 else gap + w
        current["width"] = max(current["width"], row["width"])
        current["items"].append(index)
    return plates


def _plate_positions(plate: dict, gap: float) -> tuple:
    """Координаты нижних левых углов моделей внутри пластины и габарит раскладки."""
    positions = {}
    y = 0.0
    for row in plate["rows"]:
        x = 0.0
        for index, w, _h in row["items"]:
            positions[index] = (x, y)
            x += w + gap
        y += row["height"] + gap
    return positions, plate["width"], plate["height"]


def _matrix_signature(obj) -> list:
    return [round(float(value), 6) for row in obj.matrix_world for value in row]


def plan_multi_plate_layout(objs: list, bed_x: float, bed_y: float,
                            margin: float, gap: float, rotate: bool = True) -> dict:
    """Планирует раскладку на несколько пластин, не меняя объекты сцены."""
    items = []
    skipped = []
    for obj in objs:
        bounds = _bounds(obj)
        if bounds is None:
            skipped.append(obj.name)
            continue
        _lo, size = bounds
        items.append({
            "obj": obj,
            "sx": float(size[0]),
            "sy": float(size[1]),
        })
    if not items:
        return {"items": [], "skipped": skipped, "plates": [], "rotations": []}

    margin = max(margin, 0.0)
    gap = max(gap, 0.0)
    usable_w = bed_x - 2.0 * margin
    usable_h = bed_y - 2.0 * margin
    if usable_w <= 0.0 or usable_h <= 0.0:
        raise ValueError("отступ от края не оставляет места на столе")

    best = None
    for order in _candidate_orders(items):
        sizes = {i: (items[i]["sx"], items[i]["sy"]) for i in range(len(items))}
        rotations = [False] * len(items)
        plates = _pack_plates(sizes, order, usable_w, usable_h, gap)
        key = (
            len(plates),
            round(sum(p["width"] * p["height"] for p in plates), 6),
            round(max(p["height"] for p in plates), 6),
        )
        if best is None or key < best[0]:
            best = (key, order, rotations, sizes, plates)
        if rotate:
            flags, rot_sizes = _choose_rotations(items, order, usable_w, gap)
            rot_plates = _pack_plates(rot_sizes, order, usable_w, usable_h, gap)
            rot_key = (
                len(rot_plates),
                round(sum(p["width"] * p["height"] for p in rot_plates), 6),
                round(max(p["height"] for p in rot_plates), 6),
            )
            if rot_key < best[0]:
                best = (rot_key, order, flags, rot_sizes, rot_plates)

    _key, order, rotations, sizes, plates = best
    return {
        "items": items,
        "skipped": skipped,
        "order": order,
        "rotations": rotations,
        "sizes": sizes,
        "plates": plates,
    }


def arrange_on_plates(context, objs: list, bed_x: float, bed_y: float,
                      margin: float, gap: float, mode: str,
                      rotate: bool = True) -> dict:
    """Раскладывает объекты на несколько пластин, показывая их рядом в сцене."""
    from mathutils import Matrix

    plan = plan_multi_plate_layout(objs, bed_x, bed_y, margin, gap, rotate)
    if not plan["items"]:
        return {
            "multi_plate": True,
            "placed": 0,
            "skipped": plan["skipped"],
            "plate_count": 0,
            "plates": [],
            "objects": [],
            "scene_offsets": [],
            "matrices": {},
            "rotated": 0,
            "fits_bed": False,
        }

    items = plan["items"]
    rotated = 0
    for index, it in enumerate(items):
        if plan["rotations"][index]:
            it["obj"].matrix_world = (
                Matrix.Rotation(math.pi * 0.5, 4, "Z") @ it["obj"].matrix_world
            )
            rotated += 1
    if rotated:
        bpy.context.view_layer.update()
        for it in items:
            it["lo"] = _bounds(it["obj"])[0]

    plate_reports = []
    object_reports = []
    scene_offsets = []
    matrices = {}
    for plate_index, plate in enumerate(plan["plates"]):
        positions, total_w, total_h = _plate_positions(plate, gap)
        if plate["oversized"]:
            x0 = (bed_x - total_w) * 0.5
            y0 = (bed_y - total_h) * 0.5
        elif mode == "BED_CENTER":
            x0 = (bed_x - total_w) * 0.5
            y0 = (bed_y - total_h) * 0.5
        else:
            x0 = -total_w * 0.5
            y0 = -total_h * 0.5
        scene_x = plate_index * (bed_x + gap)
        scene_offsets.append([scene_x, 0.0])
        names = []
        for index in plate["items"]:
            it = items[index]
            obj = it["obj"]
            if "lo" not in it:
                it["lo"] = _bounds(obj)[0]
            px, py = positions.get(index, (0.0, 0.0))
            shift = (
                float(x0 + px + scene_x - it["lo"][0]),
                float(y0 + py - it["lo"][1]),
                float(-it["lo"][2]),
            )
            obj.matrix_world = Matrix.Translation(shift) @ obj.matrix_world
            names.append(obj.name)
            matrices[obj.name] = _matrix_signature(obj)
            object_reports.append({
                "name": obj.name,
                "plate": plate_index + 1,
                "rotated": bool(plan["rotations"][index]),
            })
        plate_reports.append({
            "name": f"Пластина {plate_index + 1}",
            "objects": names,
            "rows": len(plate["rows"]),
            "width_mm": round(total_w, 4),
            "height_mm": round(total_h, 4),
            "fits_bed": not plate["oversized"],
        })

    bpy.context.view_layer.update()
    matrices = {it["obj"].name: _matrix_signature(it["obj"]) for it in items}
    return {
        "multi_plate": True,
        "placed": len(items),
        "skipped": plan["skipped"],
        "plate_count": len(plan["plates"]),
        "plates": plate_reports,
        "objects": object_reports,
        "scene_offsets": scene_offsets,
        "matrices": matrices,
        "rotated": rotated,
        "fits_bed": all(p["fits_bed"] for p in plate_reports),
    }


# ---------------------------------------------------------------- ремонт меша

def repair_object(obj, settings) -> dict:
    """Ремонт базового меша через bmesh. Модификаторы не применяются."""
    if bmesh is None:
        raise RuntimeError("bmesh недоступен")

    if obj.data.shape_keys is not None:
        raise ValueError(f"{obj.name}: объект с shape keys не ремонтируется")

    me = obj.data
    if me.users > 1:                        # не менять связанные копии
        obj.data = me.copy()
        me = obj.data

    scale = max(abs(v) for v in obj.matrix_world.to_scale())
    if scale <= 1e-9:
        scale = 1.0
    weld_local = max(settings.weld_mm, 0.0) / scale

    bm = bmesh.new()
    bm.from_mesh(me)
    before = (len(bm.verts), len(bm.faces))
    stats = {
        "object": obj.name,
        "weld_mm": float(settings.weld_mm),
        "before_vertices": before[0],
        "before_faces": before[1],
        "duplicates_removed": 0,
        "holes_filled": 0,
        "loose_removed": 0,
    }

    if weld_local > 0.0:
        bmesh.ops.remove_doubles(bm, verts=list(bm.verts), dist=weld_local)

    bmesh.ops.dissolve_degenerate(
        bm, dist=max(weld_local * 0.1, 1e-7), edges=list(bm.edges)
    )

    # Дубли ищем после сварки: у STL вершины разбиты, и совпадающие грани
    # становятся одинаковыми только после объединения вершин.
    if settings.drop_duplicates:
        bm.verts.index_update()
        seen = set()
        dups = []
        for face in bm.faces:
            key = tuple(sorted(v.index for v in face.verts))
            if key in seen:
                dups.append(face)
            else:
                seen.add(key)
        if dups:
            stats["duplicates_removed"] = len(dups)
            bmesh.ops.delete(bm, geom=dups, context="FACES")

    if settings.fill_mode != "NONE":
        boundary = [e for e in bm.edges if e.is_boundary]
        if boundary:
            faces_before = len(bm.faces)
            if settings.fill_mode == "TRIANGLE":
                bmesh.ops.triangle_fill(
                    bm, use_beauty=True, use_dissolve=False, edges=boundary
                )
            else:
                bmesh.ops.holes_fill(bm, edges=boundary, sides=0)
            stats["holes_filled"] = max(0, len(bm.faces) - faces_before)

    if settings.recalc_normals:
        bmesh.ops.recalc_face_normals(bm, faces=list(bm.faces))

    if settings.drop_loose:
        loose_verts = [v for v in bm.verts if not v.link_faces]
        if loose_verts:
            stats["loose_removed"] += len(loose_verts)
            bmesh.ops.delete(bm, geom=loose_verts, context="VERTS")
        loose_edges = [e for e in bm.edges if not e.link_faces]
        if loose_edges:
            stats["loose_removed"] += len(loose_edges)
            bmesh.ops.delete(bm, geom=loose_edges, context="EDGES")

    bm.normal_update()
    bm.to_mesh(me)
    bm.free()
    me.update()

    stats["after_vertices"] = len(me.vertices)
    stats["after_faces"] = len(me.polygons)
    return stats


# ---------------------------------------------------------------- настройки

class GEO_PG_settings(PropertyGroup):
    exe: StringProperty(
        name="geo-engine",
        description="Путь к бинарнику; пусто или geo-engine - поиск в PATH",
        subtype="FILE_PATH",
        default="geo-engine",
    )

    # проверка
    min_wall: FloatProperty(name="Мин. стенка, мм", default=0.8, min=0.05, max=20.0)
    thin_ratio: FloatProperty(
        name="Доля тонких, %",
        description="Сколько замеров могут быть тоньше порога, чтобы это осталось "
                    "предупреждением. 0 - любой тонкий замер ошибка",
        default=0.0, min=0.0, max=100.0, subtype="PERCENTAGE",
    )
    overhang: FloatProperty(name="Нависания, °", default=45.0, min=0.0, max=90.0)
    samples: IntProperty(name="Лучей на грань", default=1, min=1, max=16)
    top_n: IntProperty(name="Альтернатив", default=3, min=1, max=24)
    orientation: BoolProperty(
        name="Считать ориентацию",
        description="Выключить для очень больших мешей: быстрее, но без поворота",
        default=True,
    )
    max_triangles: IntProperty(
        name="Предел треугольников",
        description="Не отправлять в geo-engine больше этого числа (0 - без предела)",
        default=1_000_000, min=0, max=50_000_000,
    )
    bed_x: FloatProperty(name="Стол X", default=256.0, min=10.0)
    bed_y: FloatProperty(name="Стол Y", default=256.0, min=10.0)
    bed_z: FloatProperty(name="Стол Z", default=250.0, min=10.0)
    layout_gap: FloatProperty(
        name="Зазор, мм",
        description="Расстояние между моделями при раскладке на столе",
        default=5.0, min=0.0, max=100.0,
    )
    layout_margin: FloatProperty(
        name="Отступ от края, мм",
        description="Свободное поле по краям стола при раскладке",
        default=3.0, min=0.0, max=100.0,
    )
    layout_rotate: BoolProperty(
        name="Поворот на 90°",
        description="Разрешить поворачивать модели на 90° вокруг Z, если это "
                    "уменьшает площадь раскладки",
        default=True,
    )
    layout_orient: BoolProperty(
        name="Сначала лучшая ориентация",
        description="Перед раскладкой повернуть каждую модель в лучшую ориентацию "
                    "из отчёта (отчёт считается заново)",
        default=False,
    )

    # подготовка
    place_mode: EnumProperty(
        name="Ставить",
        items=[
            ("BED_CENTER", "В центр стола",
             "Центр стола Bambu: X = стол X / 2, Y = стол Y / 2"),
            ("ORIGIN", "В начало координат", "Центр модели в (0, 0)"),
        ],
        default="BED_CENTER",
    )
    weld_mm: FloatProperty(
        name="Сварка, мм",
        description="Расстояние сварки вершин при ремонте; 0 - не сваривать",
        default=0.01, min=0.0, max=5.0, precision=4,
    )
    fill_mode: EnumProperty(
        name="Дыры",
        items=[
            ("TRIANGLE", "Треугольниками",
             "Заполнять границы треугольниками (надёжнее для печати)"),
            ("NGON", "Полигонами", "Заполнять границы одним полигоном"),
            ("NONE", "Не заполнять", "Только сварка и чистка"),
        ],
        default="TRIANGLE",
    )
    recalc_normals: BoolProperty(name="Пересчитать нормали", default=True)
    drop_loose: BoolProperty(name="Убрать loose", default=True)
    drop_duplicates: BoolProperty(name="Убрать дубли граней", default=True)
    auto_check: BoolProperty(
        name="Проверять после ремонта",
        description="Сразу запустить geo-engine на исправленных объектах",
        default=True,
    )

    # экспорт 3MF
    export_plate: StringProperty(
        name="Имя пластины",
        description="Plate name в Metadata/model_settings.config; пусто - без имени",
        default="",
    )
    export_multi_plate: BoolProperty(
        name="Несколько пластин",
        description="Экспортировать по свежей раскладке geo.arrange_plates; "
                    "каждая пластина получает свои локальные координаты",
        default=False,
    )
    export_profile: StringProperty(
        name="Профиль печати",
        description="JSON project_settings.config из Bambu Studio (необязательно). "
                    "Встраивается в пакет без изменений; пусто - настройки слайсера",
        subtype="FILE_PATH",
        default="",
    )


# ---------------------------------------------------------------- запуск проверки

def run_checks(context, objs: list):
    """Пакетная проверка одним вызовом `check-batch`.

    Возвращает (reports, failures). Бросает RuntimeError, если бинарник не найден
    или ядро не отдало пригодный batch.json.
    """
    st = context.scene.geo_settings
    exe = _exe_path(st)
    reports = []
    failures = []
    exported = []                      # (объект, имя STL в манифесте)

    with tempfile.TemporaryDirectory(prefix="geo-engine-") as td:
        for index, obj in enumerate(objs):
            stl = os.path.join(td, f"obj_{index}.stl")
            try:
                count = export_object_stl(obj, stl, max_triangles=st.max_triangles)
            except ValueError as err:
                failures.append(str(err))
                continue
            if count == 0:
                failures.append(f"{obj.name}: пустой меш")
                continue
            exported.append((obj, os.path.basename(stl)))

        if not exported:
            return reports, failures

        manifest = os.path.join(td, "models.json")
        with open(manifest, "w", encoding="utf-8") as f:
            json.dump({"models": [name for _, name in exported]}, f)

        out_dir = os.path.join(td, "reports")
        cmd = [
            exe, "check-batch", "--in", manifest, "--out-dir", out_dir,
            "--min-wall", str(st.min_wall),
            "--thin-sample-ratio", str(st.thin_ratio / 100.0),
            "--overhang", str(st.overhang),
            "--samples", str(st.samples),
            "--top", str(st.top_n),
            "--bed", f"{st.bed_x:g}x{st.bed_y:g}x{st.bed_z:g}",
            "--quiet", "--compact",
        ]
        if not st.orientation:
            cmd.append("--no-orientation")
        try:
            proc = subprocess.run(
                cmd, capture_output=True, encoding="utf-8", errors="replace",
                timeout=600,
            )
        except FileNotFoundError:
            raise RuntimeError(f"не найден бинарник: {exe}") from None
        except subprocess.TimeoutExpired:
            raise RuntimeError("geo-engine не уложился в таймаут 600 с") from None
        # 1 — ошибка обработки отдельной модели, 3 — ошибки печатаемости:
        # в обоих случаях batch.json уже записан и его нужно разобрать.
        if proc.returncode not in (0, 1, 3):
            detail = (proc.stderr or "").strip()[:300] or f"код {proc.returncode}"
            raise RuntimeError(detail)

        try:
            with open(os.path.join(out_dir, "batch.json"), encoding="utf-8") as f:
                batch = json.load(f)
        except (OSError, json.JSONDecodeError) as err:
            raise RuntimeError(f"битый batch.json ({err})") from None

        items = batch.get("models") or []
        if len(items) != len(exported):
            raise RuntimeError(
                f"в batch.json {len(items)} моделей вместо {len(exported)}"
            )
        for (obj, _), item in zip(exported, items):
            rep = item.get("report")
            if item.get("status") == "ok" and rep:
                rep["_object"] = obj.name
                reports.append(rep)
            else:
                failures.append(f"{obj.name}: {item.get('error') or 'нет отчёта'}")

    return reports, failures


# ---------------------------------------------------------------- импорт через ядро

IMPORT_EXTENSIONS = (".3mf", ".glb", ".gltf", ".obj", ".stl")


def convert_to_stl_files(exe: str, src: str, out_dir: str) -> list:
    """Просит ядро перевести модель в STL (мм), по файлу на тело.

    Возвращает список записанных путей. Бросает RuntimeError с текстом ядра.
    """
    cmd = [exe, "convert", "--in", src, "--out-dir", out_dir, "--quiet"]
    try:
        proc = subprocess.run(
            cmd, capture_output=True, encoding="utf-8", errors="replace",
            timeout=600,
        )
    except FileNotFoundError:
        raise RuntimeError(f"не найден бинарник: {exe}") from None
    except subprocess.TimeoutExpired:
        raise RuntimeError("конвертация не уложилась в таймаут 600 с") from None
    if proc.returncode != 0:
        detail = (proc.stderr or "").strip()[:300] or f"код {proc.returncode}"
        raise RuntimeError(detail)
    files = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    if not files:
        raise RuntimeError("ядро не записало ни одного STL")
    return files


def _import_stl_file(path: str) -> None:
    """Импорт бинарного STL: C++-импортёр 4.2+ или прежний аддон io_mesh_stl."""
    if hasattr(bpy.ops.wm, "stl_import"):
        bpy.ops.wm.stl_import(filepath=path)
    elif hasattr(bpy.ops.import_mesh, "stl"):
        bpy.ops.import_mesh.stl(filepath=path)
    else:
        raise RuntimeError(
            "Blender не содержит импортёр STL: включите аддон Import-Export: STL "
            "или обновите Blender до версии с bpy.ops.wm.stl_import"
        )


# ---------------------------------------------------------------- экспорт 3MF

def _safe_stem(name: str) -> str:
    """Безопасное имя файла из имени объекта: без разделителей пути."""
    cleaned = "".join(ch if ch.isalnum() or ch in " -_." else "_" for ch in name)
    return cleaned.strip(" .") or "object"


def _unique_stem(name: str, used: set) -> str:
    stem = _safe_stem(name)
    unique = stem
    index = 2
    while unique.lower() in used:
        unique = f"{stem}_{index}"
        index += 1
    used.add(unique.lower())
    return unique


def export_plate_3mf(context, objs: list, path: str) -> tuple:
    """Собирает 3MF-пакет для Bambu Studio через `export-3mf`.

    Возвращает (объектов, треугольников). Бросает RuntimeError с текстом ядра.
    Имена объектов в пакете - имена меш-объектов Blender: ядро берёт их из
    имён временных STL, поэтому файлы называются по объектам, а не obj_N.
    """
    st = context.scene.geo_settings
    exe = _exe_path(st)
    triangles = 0
    used = set()

    with tempfile.TemporaryDirectory(prefix="geo-export-") as td:
        inputs = []
        for obj in objs:
            unique = _unique_stem(obj.name, used)
            stl = os.path.join(td, unique + ".stl")
            count = export_object_stl(obj, stl, max_triangles=st.max_triangles)
            if count == 0:
                raise RuntimeError(f"{obj.name}: пустой меш")
            triangles += count
            inputs.append(stl)

        cmd = [exe, "export-3mf"]
        for stl in inputs:
            cmd += ["--in", stl]
        cmd += ["--out", path, "--quiet"]
        if st.export_plate.strip():
            cmd += ["--plate-name", st.export_plate.strip()]
        profile = st.export_profile.strip()
        if profile:
            profile = bpy.path.abspath(profile)
            if not os.path.isfile(profile):
                raise RuntimeError(f"нет профиля: {profile}")
            cmd += ["--profile", profile]
        try:
            proc = subprocess.run(
                cmd, capture_output=True, encoding="utf-8", errors="replace",
                timeout=600,
            )
        except FileNotFoundError:
            raise RuntimeError(f"не найден бинарник: {exe}") from None
        except subprocess.TimeoutExpired:
            raise RuntimeError("экспорт не уложился в таймаут 600 с") from None
        if proc.returncode != 0:
            detail = (proc.stderr or "").strip()[:300] or f"код {proc.returncode}"
            raise RuntimeError(detail)

    return len(inputs), triangles


def _fresh_multi_plate_layout(context, objs: list) -> dict:
    """Возвращает раскладку, только если она ещё соответствует выделению и матрицам."""
    raw = context.scene.get("geo_last_layout")
    if not raw:
        raise RuntimeError("нет раскладки: сначала выполните «Разложить на пластины»")
    try:
        layout = json.loads(raw)
    except (json.JSONDecodeError, TypeError):
        raise RuntimeError("битая раскладка: выполните «Разложить на пластины» снова") from None
    if not layout.get("multi_plate") or not layout.get("plates"):
        raise RuntimeError("нет раскладки на несколько пластин")
    expected = set(layout.get("matrices") or {})
    selected = {obj.name for obj in objs}
    if selected != expected:
        raise RuntimeError("выделение изменилось после раскладки: разложите пластины снова")
    by_name = {obj.name: obj for obj in objs}
    for name, signature in (layout.get("matrices") or {}).items():
        if _matrix_signature(by_name[name]) != signature:
            raise RuntimeError("объекты двигались после раскладки: разложите пластины снова")
    return layout


def export_plates_3mf(context, objs: list, path: str, layout: dict) -> tuple:
    """Экспортирует свежую раскладку на несколько пластин в один 3MF-пакет."""
    st = context.scene.geo_settings
    exe = _exe_path(st)
    by_name = {obj.name: obj for obj in objs}
    triangles = 0
    object_count = 0

    with tempfile.TemporaryDirectory(prefix="geo-export-plates-") as td:
        jobs = {"plates": []}
        used = set()
        for plate_index, plate in enumerate(layout["plates"]):
            offset = layout["scene_offsets"][plate_index]
            spec_objects = []
            for name in plate["objects"]:
                obj = by_name[name]
                unique = _unique_stem(name, used)
                stl = os.path.join(td, f"p{plate_index + 1}_{unique}.stl")
                count = export_object_stl(
                    obj, stl, max_triangles=st.max_triangles,
                    offset=(offset[0], offset[1], 0.0),
                )
                if count == 0:
                    raise RuntimeError(f"{obj.name}: пустой меш")
                triangles += count
                object_count += 1
                spec_objects.append({
                    "path": stl,
                    "name": name,
                    "extruder": 1,
                })
            base = st.export_plate.strip()
            if base:
                plate_name = base if plate_index == 0 else f"{base} {plate_index + 1}"
            else:
                plate_name = f"Пластина {plate_index + 1}"
            jobs["plates"].append({"name": plate_name, "objects": spec_objects})

        jobs_path = os.path.join(td, "jobs.json")
        with open(jobs_path, "w", encoding="utf-8") as f:
            json.dump(jobs, f, ensure_ascii=False)
        cmd = [exe, "export-3mf", "--jobs", jobs_path, "--out", path, "--quiet"]
        profile = st.export_profile.strip()
        if profile:
            profile = bpy.path.abspath(profile)
            if not os.path.isfile(profile):
                raise RuntimeError(f"нет профиля: {profile}")
            cmd += ["--profile", profile]
        try:
            proc = subprocess.run(
                cmd, capture_output=True, encoding="utf-8", errors="replace",
                timeout=600,
            )
        except FileNotFoundError:
            raise RuntimeError(f"не найден бинарник: {exe}") from None
        except subprocess.TimeoutExpired:
            raise RuntimeError("экспорт не уложился в таймаут 600 с") from None
        if proc.returncode != 0:
            detail = (proc.stderr or "").strip()[:300] or f"код {proc.returncode}"
            raise RuntimeError(detail)

    return object_count, triangles, len(layout["plates"])


def import_model_via_engine(context, src: str) -> tuple:
    """Импортирует модель через ядро. Возвращает (новые объекты, имя исходника)."""
    stem = os.path.splitext(os.path.basename(src))[0]
    _object_mode(context)

    imported = []
    with tempfile.TemporaryDirectory(prefix="geo-import-") as td:
        files = convert_to_stl_files(_exe_path(context.scene.geo_settings), src, td)
        for index, path in enumerate(files):
            before = set(bpy.data.objects)
            _import_stl_file(path)
            new = [o for o in bpy.data.objects if o not in before]
            if len(new) != 1:
                raise RuntimeError(
                    f"Blender создал {len(new)} объектов из {os.path.basename(path)}"
                )
            obj = new[0]
            obj.name = stem if len(files) == 1 else f"{stem}_{index + 1}"
            imported.append(obj)

    for obj in context.view_layer.objects:
        obj.select_set(False)
    for obj in imported:
        obj.select_set(True)
    context.view_layer.objects.active = imported[0]
    return imported, stem


def orient_before_layout(context, objs: list) -> tuple:
    """Поворачивает объекты в лучшую ориентацию из свежего отчёта.

    Возвращает (повёрнутые имена, проблемы). Отчёт после поворота помечается
    устаревшим: матрица ориентации и толщина уже не соответствуют мешу.
    """
    try:
        reports, failures = run_checks(context, objs)
    except RuntimeError as err:
        return [], [str(err)]

    by_name = {r.get("_object"): r for r in reports}
    rotated = []
    problems = list(failures)
    for obj in objs:
        rep = by_name.get(obj.name)
        best = ((rep or {}).get("orientation") or {}).get("best")
        if not best or not best.get("matrix"):
            problems.append(f"{obj.name}: в отчёте нет ориентации")
            continue
        try:
            apply_orientation(obj, best["matrix"])
        except ValueError as err:
            problems.append(f"{obj.name}: {err}")
            continue
        rotated.append(obj.name)

    if reports:
        _merge_reports(context, reports)
    if rotated:
        _mark_stale(context, set(rotated))
    return rotated, problems


# ---------------------------------------------------------------- подсветка тонких стенок

THIN_ATTR = "geo_thin"
THIN_SCHEMA = "geo-engine/thin-map/v1"
COLOR_THIN = (1.0, 0.0, 0.0, 1.0)
COLOR_OK = (0.1, 0.8, 0.2, 1.0)
COLOR_UNKNOWN = (0.5, 0.5, 0.5, 1.0)


def run_thin_map(context, obj) -> list:
    """Карта толщин по треугольникам объекта в порядке экспортируемого STL.

    Значения в мм; None — вырожденный треугольник или луч не нашёл вторую стенку.
    """
    st = context.scene.geo_settings
    exe = _exe_path(st)

    with tempfile.TemporaryDirectory(prefix="geo-thin-") as td:
        stl = os.path.join(td, "obj.stl")
        report = os.path.join(td, "report.json")
        thin = os.path.join(td, "thin.json")
        count = export_object_stl(obj, stl, max_triangles=st.max_triangles)
        if count == 0:
            raise RuntimeError(f"{obj.name}: пустой меш")

        cmd = [
            exe, "check", "--in", stl, "--out", report, "--thin-map", thin,
            "--min-wall", str(st.min_wall),
            "--samples", str(st.samples),
            "--no-orientation", "--quiet", "--compact",
        ]
        try:
            proc = subprocess.run(
                cmd, capture_output=True, encoding="utf-8", errors="replace",
                timeout=600,
            )
        except FileNotFoundError:
            raise RuntimeError(f"не найден бинарник: {exe}") from None
        except subprocess.TimeoutExpired:
            raise RuntimeError("geo-engine не уложился в таймаут 600 с") from None
        if proc.returncode not in (0, 3):
            detail = (proc.stderr or "").strip()[:300] or f"код {proc.returncode}"
            raise RuntimeError(detail)

        try:
            with open(thin, encoding="utf-8") as f:
                data = json.load(f)
        except (OSError, json.JSONDecodeError) as err:
            raise RuntimeError(f"битая карта толщин ({err})") from None

    if data.get("schema") != THIN_SCHEMA:
        raise RuntimeError(f"несовместимая схема карты: {data.get('schema')!r}")
    bodies = data.get("bodies") or []
    if len(bodies) != 1:
        raise RuntimeError(f"в карте {len(bodies)} тел вместо одного")
    values = bodies[0].get("values_mm") or []
    if len(values) != count:
        raise RuntimeError(
            f"в карте {len(values)} значений, экспортировано {count} треугольников"
        )
    return values


def thin_colors(values, threshold: float) -> "np.ndarray":
    """Цвета на треугольник: красный — тоньше порога, зелёный — норма, серый — нет замера."""
    out = np.empty((len(values), 4), dtype=np.float32)
    out[:] = COLOR_UNKNOWN
    for index, value in enumerate(values):
        if value is None:
            continue
        out[index] = COLOR_OK
        if value < threshold:
            # чем тоньше, тем краснее; на пороге — оранжевый
            ratio = 0.0 if threshold <= 0 else max(float(value) / threshold, 0.0)
            out[index] = (1.0, 0.6 * ratio, 0.0, 1.0)
    return out


def apply_thin_colors(obj, values, threshold: float) -> dict:
    """Пишет цветовой атрибут `geo_thin` (CORNER) по карте толщин."""
    if np is None:
        raise RuntimeError("нет numpy")
    me = obj.data
    try:
        me.calc_loop_triangles()
    except AttributeError:                  # в новых версиях триангуляция ленивая
        pass
    nt = len(me.loop_triangles)
    if nt != len(values):
        raise RuntimeError(
            f"{obj.name}: {nt} треугольников в меше, {len(values)} в карте"
        )

    loops = np.empty(nt * 3, dtype=np.int32)
    me.loop_triangles.foreach_get("loops", loops)

    colors = thin_colors(values, threshold)
    per_loop = np.zeros((len(me.loops), 4), dtype=np.float32)
    per_loop[loops.reshape(-1, 3)] = colors[:, None, :]

    if THIN_ATTR in me.color_attributes:
        me.color_attributes.remove(me.color_attributes[THIN_ATTR])
    attr = me.color_attributes.new(THIN_ATTR, "FLOAT_COLOR", "CORNER")
    attr.data.foreach_set("color", per_loop.ravel())
    me.color_attributes.active_color = attr
    me.update()

    thin = sum(1 for v in values if v is not None and v < threshold)
    unknown = sum(1 for v in values if v is None)
    return {"object": obj.name, "triangles": nt, "thin": thin, "unknown": unknown}


def clear_thin_colors(obj) -> bool:
    """Убирает подсветку. True — атрибут был."""
    me = obj.data
    if THIN_ATTR not in me.color_attributes:
        return False
    me.color_attributes.remove(me.color_attributes[THIN_ATTR])
    me.update()
    return True


def show_thin_in_viewport(context) -> bool:
    """Переключает 3D-вид на показ цветового атрибута. False — вид недоступен."""
    screen = getattr(context, "screen", None)
    if screen is None:
        return False
    shown = False
    for area in screen.areas:
        if area.type != "VIEW_3D":
            continue
        for space in area.spaces:
            if space.type != "VIEW_3D":
                continue
            for mode in ("ATTRIBUTE", "VERTEX"):
                try:
                    space.shading.color_type = mode
                    shown = True
                    break
                except TypeError:
                    continue
    return shown


# ---------------------------------------------------------------- операторы

class GEO_OT_check(Operator):
    bl_idname = "geo.check_print"
    bl_label = "Проверить печать"
    bl_description = "Толщина стенок, замкнутость, ориентация через geo-engine"
    bl_options = {"REGISTER"}

    def execute(self, context):
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        try:
            reports, failures = run_checks(context, objs)
        except RuntimeError as err:
            self.report({"ERROR"}, str(err))
            return {"CANCELLED"}

        if not reports:
            detail = "; ".join(failures[:3]) or "нечего проверять"
            self.report({"ERROR"}, detail)
            return {"CANCELLED"}

        _merge_reports(context, reports)
        worst = min(r["printability"]["ok"] for r in reports)
        n_err = sum(r["printability"]["errors"] for r in reports)
        msg = f"проверено {len(reports)}: ошибок {n_err}"
        if failures:
            msg += f", не проверено {len(failures)}"
        self.report({"INFO"} if worst else {"WARNING"}, msg)
        return {"FINISHED"}


class GEO_OT_apply_orientation(Operator):
    bl_idname = "geo.apply_orientation"
    bl_label = "Применить ориентацию"
    bl_description = ("Повернуть объекты в лучшую ориентацию из последнего отчёта, "
                      "положить на стол и центрировать")
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        st = context.scene.geo_settings
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}

        reports = _load_reports(context)
        missing = []
        stale = []
        no_orient = []
        applied = 0
        for obj in objs:
            rep = _report_for(reports, obj.name)
            if rep is None:
                missing.append(obj.name)
                continue
            if rep.get("_stale"):
                stale.append(obj.name)
                continue
            best = (rep.get("orientation") or {}).get("best")
            if not best or not best.get("matrix"):
                no_orient.append(obj.name)
                continue
            try:
                apply_orientation(obj, best["matrix"])
            except ValueError as err:
                self.report({"ERROR"}, f"{obj.name}: {err}")
                return {"CANCELLED"}
            if not place_on_plate(obj, st.place_mode, st.bed_x, st.bed_y):
                self.report({"ERROR"}, f"{obj.name}: пустой меш после поворота")
                return {"CANCELLED"}
            applied += 1

        if applied:
            _mark_stale(context, {o.name for o in objs})
        if missing:
            self.report({"WARNING"},
                        f"нет отчёта: {', '.join(missing[:3])} - сначала проверьте печать")
        elif stale:
            self.report({"WARNING"},
                        f"отчёт устарел: {', '.join(stale[:3])} - проверьте печать снова")
        elif no_orient:
            self.report({"WARNING"},
                        f"в отчёте нет ориентации: {', '.join(no_orient[:3])}")
        if not applied:
            if not (missing or stale or no_orient):
                self.report({"WARNING"}, "нечего применять")
            return {"CANCELLED"}
        return {"FINISHED"}


class GEO_OT_drop_to_bed(Operator):
    bl_idname = "geo.drop_to_bed"
    bl_label = "На стол"
    bl_description = "Сдвинуть объекты: низ на Z = 0, центр XY на столе или в начале"
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        st = context.scene.geo_settings
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        moved = 0
        for obj in objs:
            if place_on_plate(obj, st.place_mode, st.bed_x, st.bed_y):
                moved += 1
        if not moved:
            self.report({"ERROR"}, "нечего сдвигать")
            return {"CANCELLED"}
        # Сдвиг не меняет форму и не меняет оси модели, поэтому отчёт
        # остаётся годным: устаревают только поворот и ремонт.
        return {"FINISHED"}


class GEO_OT_arrange_plate(Operator):
    bl_idname = "geo.arrange_plate"
    bl_label = "Разложить на столе"
    bl_description = ("Уложить выбранные объекты рядами с зазором и отступом "
                      "от края, низ каждого на Z = 0; перебор порядка и поворота "
                      "на 90° по минимуму площади")
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        st = context.scene.geo_settings
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        _object_mode(context)

        oriented = 0
        if st.layout_orient:
            rotated, problems = orient_before_layout(context, objs)
            oriented = len(rotated)
            if problems:
                self.report({"WARNING"},
                            f"ориентация: {problems[0]}"
                            + (f" (ещё {len(problems) - 1})" if len(problems) > 1 else ""))

        if len(objs) == 1:
            # одна модель - это не раскладка, а постановка на стол
            if not place_on_plate(objs[0], st.place_mode, st.bed_x, st.bed_y):
                self.report({"ERROR"}, "пустой меш")
                return {"CANCELLED"}
            self.report({"INFO"}, "одна модель: поставлена на стол")
            return {"FINISHED"}

        result = arrange_on_plate(
            context, objs, st.bed_x, st.bed_y,
            st.layout_margin, st.layout_gap, st.place_mode,
            rotate=st.layout_rotate,
        )
        result["oriented"] = oriented
        context.scene["geo_last_layout"] = json.dumps(result, ensure_ascii=False)
        if not result["placed"]:
            self.report({"ERROR"}, "нечего раскладывать: пустые меши")
            return {"CANCELLED"}
        if not result["fits_bed"]:
            self.report(
                {"WARNING"},
                f"разложено {result['placed']}, но {result['width_mm']:.1f}x"
                f"{result['height_mm']:.1f} мм больше стола",
            )
        else:
            msg = (f"разложено {result['placed']} в {result['rows']} ряд(а), "
                   f"{result['width_mm']:.1f}x{result['height_mm']:.1f} мм")
            if result["skipped"]:
                msg += f", пропущено {len(result['skipped'])}"
            self.report({"INFO"}, msg)
        return {"FINISHED"}


class GEO_OT_arrange_plates(Operator):
    bl_idname = "geo.arrange_plates"
    bl_label = "Разложить на пластины"
    bl_description = ("Раскладывать выделенные объекты на минимальное число пластин; "
                      "в сцене пластины показываются рядом, каждая низом на Z = 0")
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        st = context.scene.geo_settings
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        _object_mode(context)

        oriented = 0
        if st.layout_orient:
            rotated, problems = orient_before_layout(context, objs)
            oriented = len(rotated)
            if problems:
                self.report({"WARNING"},
                            f"ориентация: {problems[0]}"
                            + (f" (ещё {len(problems) - 1})" if len(problems) > 1 else ""))

        try:
            result = arrange_on_plates(
                context, objs, st.bed_x, st.bed_y,
                st.layout_margin, st.layout_gap, st.place_mode,
                rotate=st.layout_rotate,
            )
        except ValueError as err:
            self.report({"ERROR"}, str(err))
            return {"CANCELLED"}
        result["oriented"] = oriented
        context.scene["geo_last_layout"] = json.dumps(result, ensure_ascii=False)
        if not result["placed"]:
            self.report({"ERROR"}, "нечего раскладывать: пустые меши")
            return {"CANCELLED"}
        if not result["fits_bed"]:
            self.report({"WARNING"},
                        f"раскладывать на несколько пластин: {result['placed']} объект(а), "
                        "есть модель больше usable area")
        else:
            self.report(
                {"INFO"},
                f"разложено {result['placed']} на {result['plate_count']} пластин(у)",
            )
        return {"FINISHED"}


class GEO_OT_import_model(Operator):
    bl_idname = "geo.import_model"
    bl_label = "Импорт через ядро"
    bl_description = ("Импортировать 3MF/GLB/glTF/OBJ/STL через geo-engine: единицы и "
                      "трансформации приводятся к мм, каждое тело - отдельный объект")
    bl_options = {"REGISTER", "UNDO"}

    filepath: StringProperty(
        name="Файл модели",
        description="Модель для импорта: .3mf, .glb, .gltf, .obj или .stl",
        subtype="FILE_PATH",
        default="",
    )
    filter_glob: StringProperty(
        default="*.3mf;*.glb;*.gltf;*.obj;*.stl", options={"HIDDEN"}
    )

    def invoke(self, context, event):
        context.window_manager.fileselect_add(self)
        return {"RUNNING_MODAL"}

    def execute(self, context):
        src = bpy.path.abspath(self.filepath)
        if not src or not os.path.isfile(src):
            self.report({"ERROR"}, f"нет файла: {src or '?'}")
            return {"CANCELLED"}
        if os.path.splitext(src)[1].lower() not in IMPORT_EXTENSIONS:
            self.report({"ERROR"},
                        "поддерживаются .3mf, .glb, .gltf, .obj и .stl")
            return {"CANCELLED"}

        try:
            imported, stem = import_model_via_engine(context, src)
        except RuntimeError as err:
            self.report({"ERROR"}, str(err))
            return {"CANCELLED"}

        tris = sum(len(o.data.polygons) for o in imported)
        self.report({"INFO"},
                    f"импортировано {len(imported)} объект(а) из {stem}, {tris} граней")
        return {"FINISHED"}


class GEO_OT_export_3mf(Operator):
    bl_idname = "geo.export_3mf"
    bl_label = "Экспорт 3MF (Bambu)"
    bl_description = ("Собрать 3MF-пакет из выделенных мешей: геометрия в мм, "
                      "имена объектов и метаданные пластины Bambu Studio; "
                      "профиль печати - по настройке")
    bl_options = {"REGISTER"}

    filepath: StringProperty(
        name="Файл 3MF",
        description="Куда записать пакет .3mf",
        subtype="FILE_PATH",
        default="",
    )
    filter_glob: StringProperty(default="*.3mf", options={"HIDDEN"})

    def invoke(self, context, event):
        if not self.filepath:
            self.filepath = "plate.3mf"
        context.window_manager.fileselect_add(self)
        return {"RUNNING_MODAL"}

    def execute(self, context):
        target = bpy.path.abspath(self.filepath)
        if not target:
            self.report({"ERROR"}, "укажите файл .3mf")
            return {"CANCELLED"}
        if os.path.splitext(target)[1].lower() != ".3mf":
            target += ".3mf"
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        _object_mode(context)

        try:
            if context.scene.geo_settings.export_multi_plate:
                layout = _fresh_multi_plate_layout(context, objs)
                count, triangles, plate_count = export_plates_3mf(
                    context, objs, target, layout
                )
            else:
                count, triangles = export_plate_3mf(context, objs, target)
                plate_count = 1
        except (RuntimeError, ValueError) as err:
            self.report({"ERROR"}, str(err))
            return {"CANCELLED"}

        self.report(
            {"INFO"},
            f"записано {count} объект(а) на {plate_count} пластин(у), "
            f"{triangles} треугольников: {os.path.basename(target)}",
        )
        return {"FINISHED"}


class GEO_OT_repair(Operator):
    bl_idname = "geo.repair_mesh"
    bl_label = "Починить меш"
    bl_description = ("Сварка, удаление дублей и loose, заполнение дыр, "
                      "пересчёт нормалей; затем повторная проверка")
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        st = context.scene.geo_settings
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        _object_mode(context)

        stats = []
        failed = []
        for obj in objs:
            try:
                stats.append(repair_object(obj, st))
            except (ValueError, RuntimeError) as err:
                failed.append(str(err))

        if not stats:
            self.report({"ERROR"}, "; ".join(failed[:3]) or "нечего ремонтировать")
            return {"CANCELLED"}

        context.scene["geo_last_repair"] = json.dumps(stats, ensure_ascii=False)
        _mark_stale(context, {s["object"] for s in stats})

        if st.auto_check:
            try:
                reports, failures = run_checks(context, objs)
            except RuntimeError as err:
                self.report({"WARNING"}, f"ремонт выполнен, проверка не удалась: {err}")
                return {"FINISHED"}
            if reports:
                _merge_reports(context, reports)
                for rep in reports:
                    rep.pop("_stale", None)
                _save_reports(context, _load_reports(context))
                n_err = sum(r["printability"]["errors"] for r in reports)
                self.report({"INFO"} if n_err == 0 else {"WARNING"},
                            f"отремонтировано {len(stats)}, ошибок после: {n_err}")
            else:
                self.report({"WARNING"},
                            "ремонт выполнен, проверить не удалось: "
                            + ("; ".join(failures[:2]) or "нет отчёта"))

        if failed:
            self.report({"WARNING"}, f"пропущено {len(failed)}: {failed[0]}")
        return {"FINISHED"}


class GEO_OT_thin_heatmap(Operator):
    bl_idname = "geo.thin_heatmap"
    bl_label = "Подсветить тонкие стенки"
    bl_description = ("Записать цветовой атрибут geo_thin: красный - тоньше порога, "
                      "зелёный - норма, серый - замера нет")
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        st = context.scene.geo_settings
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        _object_mode(context)

        stats = []
        failed = []
        for obj in objs:
            if obj.modifiers:
                failed.append(f"{obj.name}: есть модификаторы, примените их")
                continue
            try:
                values = run_thin_map(context, obj)
                stats.append(apply_thin_colors(obj, values, st.min_wall))
            except (ValueError, RuntimeError) as err:
                failed.append(str(err))

        if not stats:
            self.report({"ERROR"}, "; ".join(failed[:3]) or "нечего подсвечивать")
            return {"CANCELLED"}

        context.scene["geo_last_thin"] = json.dumps(stats, ensure_ascii=False)
        shown = show_thin_in_viewport(context)
        thin = sum(s["thin"] for s in stats)
        level = {"WARNING"} if thin else {"INFO"}
        msg = f"подсвечено {len(stats)} объект(а), тонких треугольников: {thin}"
        if not shown:
            msg += " (включите отображение атрибута вручную)"
        self.report(level, msg)
        if failed:
            self.report({"WARNING"}, f"пропущено {len(failed)}: {failed[0]}")
        return {"FINISHED"}


class GEO_OT_thin_clear(Operator):
    bl_idname = "geo.thin_clear"
    bl_label = "Убрать подсветку"
    bl_description = "Удалить цветовой атрибут geo_thin с выделенных объектов"
    bl_options = {"REGISTER", "UNDO"}

    def execute(self, context):
        objs = _selected_meshes(context)
        if not objs:
            self.report({"ERROR"}, "выделите меш-объекты")
            return {"CANCELLED"}
        _object_mode(context)
        cleared = sum(1 for obj in objs if clear_thin_colors(obj))
        context.scene["geo_last_thin"] = json.dumps([], ensure_ascii=False)
        self.report({"INFO"}, f"подсветка убрана с {cleared} объект(а)")
        return {"FINISHED"}


class GEO_OT_selftest(Operator):
    bl_idname = "geo.selftest"
    bl_label = "Self-test"
    bl_description = "Проверить, что бинарник найден и работает"

    def execute(self, context):
        st = context.scene.geo_settings
        exe = _exe_path(st)
        try:
            proc = subprocess.run(
                [exe, "self-test"], capture_output=True, encoding="utf-8",
                errors="replace", timeout=60,
            )
        except FileNotFoundError:
            self.report({"ERROR"}, f"не найден: {exe}")
            return {"CANCELLED"}
        except subprocess.TimeoutExpired:
            self.report({"ERROR"}, "self-test не уложился в 60 с")
            return {"CANCELLED"}
        if proc.returncode != 0:
            self.report({"ERROR"}, (proc.stderr or "").strip()[:200])
            return {"CANCELLED"}
        self.report({"INFO"}, "geo-engine работает")
        return {"FINISHED"}


# ---------------------------------------------------------------- панель

class GEO_PT_panel(Panel):
    bl_label = "Geo Engine"
    bl_space_type = "VIEW_3D"
    bl_region_type = "UI"
    bl_category = "Geo"

    def draw(self, context):
        layout = self.layout
        st = context.scene.geo_settings

        col = layout.column(align=True)
        col.prop(st, "exe")
        col.operator("geo.selftest", icon="CHECKMARK")

        box = layout.box()
        box.label(text="Печать", icon="MESH_ICOSPHERE")
        box.prop(st, "min_wall")
        box.prop(st, "thin_ratio")
        box.prop(st, "overhang")
        box.prop(st, "samples")
        box.prop(st, "top_n")
        box.prop(st, "orientation")
        box.prop(st, "max_triangles")
        row = box.row(align=True)
        row.prop(st, "bed_x")
        row.prop(st, "bed_y")
        row.prop(st, "bed_z")

        layout.operator("geo.check_print", icon="VIEWZOOM")

        box = layout.box()
        box.label(text="Тонкие стенки", icon="COLOR")
        row = box.row(align=True)
        row.operator("geo.thin_heatmap", icon="SHADING_SOLID")
        row.operator("geo.thin_clear", icon="X")

        box = layout.box()
        box.label(text="Импорт", icon="IMPORT")
        box.operator("geo.import_model", icon="IMPORT")

        box = layout.box()
        box.label(text="Экспорт 3MF", icon="EXPORT")
        box.operator("geo.export_3mf", icon="EXPORT")
        box.prop(st, "export_plate")
        box.prop(st, "export_multi_plate")
        box.prop(st, "export_profile")

        box = layout.box()
        box.label(text="Подготовка", icon="MODIFIER")
        box.prop(st, "place_mode")
        col = box.column(align=True)
        col.operator("geo.apply_orientation", icon="ORIENTATION_GIMBAL")
        col.operator("geo.drop_to_bed", icon="SNAP_ON")
        col.operator("geo.arrange_plate", icon="SNAP_GRID")
        col.operator("geo.arrange_plates", icon="SNAP_FACE")
        row = box.row(align=True)
        row.prop(st, "layout_gap")
        row.prop(st, "layout_margin")
        box.prop(st, "layout_rotate")
        box.prop(st, "layout_orient")
        box.operator("geo.repair_mesh", icon="TOOL_SETTINGS")
        box.prop(st, "weld_mm")
        box.prop(st, "fill_mode")
        row = box.row(align=True)
        row.prop(st, "recalc_normals")
        row.prop(st, "drop_loose")
        box.prop(st, "drop_duplicates")
        box.prop(st, "auto_check")

        raw = context.scene.get("geo_last_thin")
        if raw:
            try:
                thin_stats = json.loads(raw)
            except (json.JSONDecodeError, TypeError):
                thin_stats = []
            if thin_stats:
                info = layout.box()
                info.label(text="Подсветка", icon="COLOR")
                for item in thin_stats:
                    info.label(text=f"{item['object']}: тонких {item['thin']} из "
                                    f"{item['triangles']} тр."
                                    + (f", без замера {item['unknown']}"
                                       if item.get("unknown") else ""))

        raw = context.scene.get("geo_last_reports")
        if raw:
            try:
                reports = json.loads(raw)
            except (json.JSONDecodeError, TypeError):
                reports = []
            for rep in reports:
                self._draw_report(layout, rep)

        raw = context.scene.get("geo_last_repair")
        if raw:
            try:
                repaired = json.loads(raw)
            except (json.JSONDecodeError, TypeError):
                repaired = []
            if repaired:
                box = layout.box()
                box.label(text="Ремонт", icon="TOOL_SETTINGS")
                for item in repaired:
                    box.label(
                        text=f"{item['object']}: V {item['before_vertices']}→"
                             f"{item['after_vertices']}, F {item['before_faces']}→"
                             f"{item['after_faces']}"
                    )
                    extra = []
                    if item.get("duplicates_removed"):
                        extra.append(f"дублей {item['duplicates_removed']}")
                    if item.get("holes_filled"):
                        extra.append(f"дыр {item['holes_filled']}")
                    if item.get("loose_removed"):
                        extra.append(f"loose {item['loose_removed']}")
                    if extra:
                        box.label(text=", ".join(extra))

        raw = context.scene.get("geo_last_layout")
        if raw:
            try:
                stored = json.loads(raw)
            except (json.JSONDecodeError, TypeError):
                stored = None
            if stored and stored.get("placed"):
                info = self.layout.box()
                info.label(text="Раскладка", icon="SNAP_GRID")
                if stored.get("multi_plate"):
                    info.label(text=f"{stored['placed']} моделей, "
                                    f"{stored['plate_count']} пластин(у)")
                    for plate in stored.get("plates", []):
                        info.label(text=f"{plate['name']}: {len(plate['objects'])} obj, "
                                        f"{plate['width_mm']:.1f}x{plate['height_mm']:.1f} мм")
                else:
                    info.label(text=f"{stored['placed']} моделей, {stored['rows']} ряд(а), "
                                    f"{stored['width_mm']:.1f}x{stored['height_mm']:.1f} мм")
                if stored.get("rotated"):
                    info.label(text=f"повёрнуто на 90°: {stored['rotated']}")
                if stored.get("oriented"):
                    info.label(text=f"в лучшую ориентацию: {stored['oriented']}")
                if not stored.get("fits_bed", True):
                    info.label(text="больше стола - уменьшите модели или стол",
                               icon="ERROR")
                if stored.get("skipped"):
                    info.label(text=f"пропущено пустых: {len(stored['skipped'])}")

    @staticmethod
    def _draw_report(layout, rep):
        box = layout.box()
        p = rep["printability"]
        ok = bool(p.get("ok"))
        icon = "CHECKMARK" if ok else "ERROR"
        name = rep.get("_object", "?")
        box.label(text=f"{name}: {'OK' if ok else 'НЕ ГОТОВО'}", icon=icon)

        if rep.get("_stale"):
            box.label(text="отчёт устарел: меш изменён, запустите проверку",
                      icon="INFO")

        m = rep.get("mesh") or {}
        size = m.get("size_mm")
        if size:
            box.label(text=f"{m.get('triangles', 0)} тр., "
                           f"{size[0]:.1f}x{size[1]:.1f}x{size[2]:.1f} мм")

        t = rep.get("thickness") or {}
        if t.get("min_mm") is not None:
            box.label(text=f"стенка: {t['min_mm']:.2f} мм "
                           f"(порог {t['threshold_mm']:.2f}), "
                           f"тонких {t.get('thin_ratio', 0.0) * 100:.2f}%")

        best = (rep.get("orientation") or {}).get("best")
        if best:
            fit = "влезает" if best.get("fits_bed") else "НЕ влезает"
            box.label(text=f"лучше: {best.get('up_axis', '?')}, высота "
                           f"{best.get('height_mm', 0.0):.1f} мм, "
                           f"нависания {best.get('overhang_ratio', 0.0) * 100:.1f}%, "
                           f"{fit}")

        issues = p.get("issues") or []
        for issue in issues[:6]:
            sev = {"error": "CANCEL", "warning": "ERROR", "info": "INFO"}.get(
                issue.get("severity"), "INFO"
            )
            box.label(text=f"{issue.get('code')}: {issue.get('message')}", icon=sev)
        if len(issues) > 6:
            box.label(text=f"ещё {len(issues) - 6} замечаний")


# ---------------------------------------------------------------- регистрация

classes = (
    GEO_PG_settings,
    GEO_OT_check,
    GEO_OT_apply_orientation,
    GEO_OT_drop_to_bed,
    GEO_OT_arrange_plate,
    GEO_OT_arrange_plates,
    GEO_OT_import_model,
    GEO_OT_export_3mf,
    GEO_OT_repair,
    GEO_OT_thin_heatmap,
    GEO_OT_thin_clear,
    GEO_OT_selftest,
    GEO_PT_panel,
)


def register():
    for c in classes:
        bpy.utils.register_class(c)
    bpy.types.Scene.geo_settings = PointerProperty(type=GEO_PG_settings)


def unregister():
    for c in reversed(classes):
        bpy.utils.unregister_class(c)
    del bpy.types.Scene.geo_settings


if __name__ == "__main__":
    register()
