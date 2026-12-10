#!/usr/bin/env python3
"""Сверяет geo-engine с независимым 3MF-разбором на stdlib ElementTree."""

from __future__ import annotations

import argparse
import json
import math
import subprocess
import time
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

DEFAULT_MODELS = [
    Path(r"C:/Users/user/Documents/3D/Зерносушилка/stol_01_seryj_korpus_v5.3mf"),
    Path(r"C:/Users/user/Documents/3D/Части для робота/руки/stack-chan-arm (1).3mf"),
    Path(r"C:/Users/user/Documents/3D/Сушилка/build/ASSEMBLY_COLOR.3mf"),
    Path(r"C:/Users/user/Documents/3D/Зерносушилка/Зерносушилка_на_трале/tmp/native/06/geometry.3mf"),
    Path(r"C:/Users/user/Documents/3D/Части для робота/StackChan+Brick+Hat+–+Front2.3mf"),
]
UNIT_SCALE = {
    "micron": 0.001,
    "millimeter": 1.0,
    "centimeter": 10.0,
    "inch": 25.4,
    "foot": 304.8,
    "meter": 1000.0,
}
IDENTITY = (1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0)


def local(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def attr_local(element: ET.Element, name: str) -> str | None:
    for key, value in element.attrib.items():
        if local(key) == name:
            return value
    return None


def normalize(base: str, target: str) -> str:
    combined = target.lstrip("/") if target.startswith("/") else f"{base.rsplit('/', 1)[0]}/{target}" if "/" in base else target
    parts: list[str] = []
    for part in combined.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            if not parts:
                raise ValueError(f"path escapes archive: {target}")
            parts.pop()
        else:
            parts.append(part)
    return "/".join(parts)


def parse_transform(value: str | None) -> tuple[float, ...]:
    if value is None:
        return IDENTITY
    result = tuple(float(v) for v in value.split())
    if len(result) != 12 or not all(math.isfinite(v) for v in result):
        raise ValueError("invalid transform")
    return result


def apply(m: tuple[float, ...], p: tuple[float, float, float]) -> tuple[float, float, float]:
    # 3MF хранит матрицу по строкам: m00 m01 m02 m10 m11 m12 m20 m21 m22 m30 m31 m32
    x, y, z = p
    return (
        m[0] * x + m[1] * y + m[2] * z + m[9],
        m[3] * x + m[4] * y + m[5] * z + m[10],
        m[6] * x + m[7] * y + m[8] * z + m[11],
    )


def compose(a: tuple[float, ...], b: tuple[float, ...]) -> tuple[float, ...]:
    basis = []
    for row in range(3):
        for col in range(3):
            basis.append(sum(a[row * 3 + k] * b[k * 3 + col] for k in range(3)))
    translation = apply(a, (b[9], b[10], b[11]))
    return (*basis, *translation)


def determinant(m: tuple[float, ...]) -> float:
    return (
        m[0] * (m[4] * m[8] - m[5] * m[7])
        - m[1] * (m[3] * m[8] - m[5] * m[6])
        + m[2] * (m[3] * m[7] - m[4] * m[6])
    )


def parse_model(archive: zipfile.ZipArchive, path: str, cache: dict) -> tuple[dict, list, str, float]:
    if path in cache:
        return cache[path]
    root = ET.fromstring(archive.read(path))
    unit = root.attrib.get("unit", "millimeter")
    scale = UNIT_SCALE[unit]
    objects: dict[int, tuple] = {}
    build: list[tuple[int, tuple[float, ...]]] = []
    for node in root:
        if local(node.tag) == "resources":
            for obj in node:
                if local(obj.tag) != "object":
                    continue
                object_id = int(obj.attrib["id"])
                mesh = next((child for child in obj if local(child.tag) == "mesh"), None)
                if mesh is not None:
                    vertices = [
                        (float(v.attrib["x"]), float(v.attrib["y"]), float(v.attrib["z"]))
                        for v in mesh.iter() if local(v.tag) == "vertex"
                    ]
                    triangles = [
                        (int(t.attrib["v1"]), int(t.attrib["v2"]), int(t.attrib["v3"]))
                        for t in mesh.iter() if local(t.tag) == "triangle"
                    ]
                    objects[object_id] = ("mesh", vertices, triangles)
                else:
                    components = []
                    for component in obj.iter():
                        if local(component.tag) != "component":
                            continue
                        target = attr_local(component, "path")
                        target = normalize(path, target) if target else path
                        components.append((int(component.attrib["objectid"]), parse_transform(component.attrib.get("transform")), target))
                    objects[object_id] = ("components", components)
        elif local(node.tag) == "build":
            for item in node:
                if local(item.tag) == "item":
                    build.append((int(item.attrib["objectid"]), parse_transform(item.attrib.get("transform"))))
    cache[path] = (objects, build, unit, scale)
    return cache[path]


def reference(path: Path) -> dict:
    with zipfile.ZipFile(path) as archive:
        rels = ET.fromstring(archive.read("_rels/.rels"))
        target = next(
            rel.attrib["Target"] for rel in rels.iter()
            if local(rel.tag) == "Relationship" and rel.attrib.get("Type", "").endswith("/3dmodel")
        )
        root_path = normalize("", target)
        root_objects, build, unit, scale = parse_model(archive, root_path, {})
        cache = {root_path: (root_objects, build, unit, scale)}
        minimum = [math.inf, math.inf, math.inf]
        maximum = [-math.inf, -math.inf, -math.inf]
        volume = 0.0
        area = 0.0
        triangles = 0
        bodies = 0
        active: set[tuple[str, int]] = set()

        def append(model_path: str, object_id: int, transform: tuple[float, ...], depth: int = 0) -> None:
            nonlocal volume, area, triangles, bodies
            if depth > 64:
                raise ValueError("component depth limit")
            key = (model_path, object_id)
            if key in active:
                raise ValueError("component cycle")
            active.add(key)
            objects, _, part_unit, part_scale = parse_model(archive, model_path, cache)
            if part_unit != unit or part_scale != scale:
                raise ValueError("mixed units")
            obj = objects[object_id]
            if obj[0] == "mesh":
                bodies += 1
                vertices = [apply(transform, p) for p in obj[1]]
                for p in vertices:
                    for axis in range(3):
                        minimum[axis] = min(minimum[axis], p[axis])
                        maximum[axis] = max(maximum[axis], p[axis])
                flip = determinant(transform) < 0.0
                for ia, ib, ic in obj[2]:
                    if flip:
                        ib, ic = ic, ib
                    a, b, c = vertices[ia], vertices[ib], vertices[ic]
                    volume += (a[0] * (b[1] * c[2] - b[2] * c[1])
                               + a[1] * (b[2] * c[0] - b[0] * c[2])
                               + a[2] * (b[0] * c[1] - b[1] * c[0])) / 6.0
                    u = (b[0] - a[0], b[1] - a[1], b[2] - a[2])
                    v = (c[0] - a[0], c[1] - a[1], c[2] - a[2])
                    cross = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
                    area += 0.5 * math.sqrt(sum(value * value for value in cross))
                    triangles += 1
            else:
                for child_id, child_transform, child_path in obj[1]:
                    append(child_path, child_id, compose(transform, child_transform), depth + 1)
            active.remove(key)

        for object_id, transform in build:
            append(root_path, object_id, transform)
        return {
            "bodies": bodies,
            "triangles": triangles,
            "size_mm": [(maximum[i] - minimum[i]) * scale for i in range(3)],
            "volume_mm3": abs(volume) * scale ** 3,
            "surface_area_mm2": area * scale ** 2,
            "source_units": unit,
        }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("models", nargs="*", type=Path)
    parser.add_argument("--exe", type=Path, default=Path("target/release/geo-engine.exe"))
    parser.add_argument("--out-dir", type=Path, default=Path("target/real-3mf"))
    args = parser.parse_args()
    args.out_dir.mkdir(parents=True, exist_ok=True)
    models = [m for m in (args.models or DEFAULT_MODELS) if m.is_file()]
    for model in args.models or DEFAULT_MODELS:
        if not model.is_file():
            print(f"SKIP {model.name}: файла нет")
    if not models:
        print("SKIP: нет ни одной реальной 3MF для сверки")
        return 0
    failed = False
    for index, model in enumerate(models):
        started = time.perf_counter()
        ref = reference(model)
        ref_seconds = time.perf_counter() - started
        output = args.out_dir / f"reference-{index}.json"
        started = time.perf_counter()
        proc = subprocess.run(
            [str(args.exe), "check", "--in", str(model), "--out", str(output), "--quiet", "--compact", "--no-orientation"],
            capture_output=True, text=True,
        )
        engine_seconds = time.perf_counter() - started
        if proc.returncode != 0:
            print(f"FAIL {model.name}: geo-engine rc={proc.returncode}: {proc.stderr.strip()}")
            failed = True
            continue
        report = json.loads(output.read_text(encoding="utf-8"))
        mesh = report["mesh"]
        checks = {
            "bodies": mesh["bodies"] == ref["bodies"],
            "triangles": mesh["triangles"] == ref["triangles"],
            "size": all(abs(a - b) <= 1e-3 for a, b in zip(mesh["size_mm"], ref["size_mm"])),
            "volume": abs(mesh["volume_mm3"] - ref["volume_mm3"]) <= max(1e-3, abs(ref["volume_mm3"]) * 1e-5),
            "area": abs(mesh["surface_area_mm2"] - ref["surface_area_mm2"]) <= max(1e-3, abs(ref["surface_area_mm2"]) * 1e-5),
            "units": report["input"]["source_units"] == ref["source_units"],
        }
        status = "PASS" if all(checks.values()) else "FAIL"
        failed |= not all(checks.values())
        print(
            f"{status} {model.name}: bodies={ref['bodies']} tris={ref['triangles']} "
            f"size={[round(v, 4) for v in ref['size_mm']]} vol={ref['volume_mm3']:.3f} "
            f"ref={ref_seconds:.2f}s engine={engine_seconds:.2f}s checks={checks}"
        )
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
