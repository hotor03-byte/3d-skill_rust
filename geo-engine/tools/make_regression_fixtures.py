#!/usr/bin/env python3
"""Генерирует регрессионный корпус geo-engine (без зависимостей).

    python3 tools/make_regression_fixtures.py [КАТАЛОГ]

По умолчанию пишет в tests/fixtures/regression. Каждый файл — реальный вход,
на котором ядро обязано вести себя предсказуемо: либо понятная ошибка, либо
корректный отчёт. Ожидания закреплены в tests/regression.rs, поэтому после
правки ядра достаточно прогнать `cargo test --test regression`.

Файлы маленькие и детерминированные — их можно коммитить.
"""

from __future__ import annotations

import json
import math
import struct
import sys
import zipfile
from pathlib import Path

CONTENT_TYPES = (
    '<?xml version="1.0" encoding="UTF-8"?>\n'
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">\n'
    ' <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>\n'
    ' <Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>\n'
    "</Types>\n"
)

ROOT_RELS = (
    '<?xml version="1.0" encoding="UTF-8"?>\n'
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">\n'
    ' <Relationship Target="/3D/3dmodel.model" Id="rel-1" '
    'Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>\n'
    "</Relationships>\n"
)


def write_stl(path: Path, tris) -> None:
    with open(path, "wb") as f:
        f.write(b"geo-engine regression fixture".ljust(80, b"\0"))
        f.write(struct.pack("<I", len(tris)))
        for a, b, c in tris:
            ux, uy, uz = b[0] - a[0], b[1] - a[1], b[2] - a[2]
            vx, vy, vz = c[0] - a[0], c[1] - a[1], c[2] - a[2]
            nx, ny, nz = uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx
            ln = math.sqrt(nx * nx + ny * ny + nz * nz) or 1.0
            f.write(struct.pack("<3f", nx / ln, ny / ln, nz / ln))
            for p in (a, b, c):
                f.write(struct.pack("<3f", *p))
            f.write(b"\0\0")


def cube(size: float = 10.0, offset: tuple[float, float, float] = (0.0, 0.0, 0.0)):
    ox, oy, oz = offset
    v = [
        (ox, oy, oz),
        (ox + size, oy, oz),
        (ox + size, oy + size, oz),
        (ox, oy + size, oz),
        (ox, oy, oz + size),
        (ox + size, oy, oz + size),
        (ox + size, oy + size, oz + size),
        (ox, oy + size, oz + size),
    ]
    tris = [
        (v[0], v[2], v[1]),
        (v[0], v[3], v[2]),
        (v[4], v[5], v[6]),
        (v[4], v[6], v[7]),
        (v[0], v[1], v[5]),
        (v[0], v[5], v[4]),
        (v[2], v[3], v[7]),
        (v[2], v[7], v[6]),
        (v[1], v[2], v[6]),
        (v[1], v[6], v[5]),
        (v[3], v[0], v[4]),
        (v[3], v[4], v[7]),
    ]
    return tris


def inverted(tris):
    return [(a, c, b) for a, b, c in tris]


def write_3mf(path: Path, model_xml: str, *, with_model: bool = True) -> None:
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", CONTENT_TYPES)
        z.writestr("_rels/.rels", ROOT_RELS)
        if with_model:
            z.writestr("3D/3dmodel.model", model_xml)


def dag_model(levels: int) -> str:
    """Граф компонентов, который разворачивается в 2^levels объектов."""
    leaf = (
        '<object id="1" type="model"><mesh>'
        '<vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/>'
        '<vertex x="0" y="1" z="0"/></vertices>'
        '<triangles><triangle v1="0" v2="1" v3="2"/></triangles>'
        "</mesh></object>"
    )
    objects = [leaf]
    for i in range(2, levels + 1):
        objects.append(
            f'<object id="{i}" type="model"><components>'
            f'<component objectid="{i - 1}"/><component objectid="{i - 1}"/>'
            "</components></object>"
        )
    return (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">\n'
        " <resources>\n  " + "\n  ".join(objects) + "\n </resources>\n"
        f' <build><item objectid="{levels}"/></build>\n'
        "</model>\n"
    )


def gltf_document(uri: str) -> dict:
    return {
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "buffers": [{"uri": uri, "byteLength": 8}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 8},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"},
            {"bufferView": 0, "componentType": 5123, "count": 3, "type": "SCALAR"},
        ],
    }


def sdf_spec(**overrides) -> dict:
    spec = {
        "bounds": {"lo": [-12, -12, -12], "hi": [12, 12, 12]},
        "step": 1.0,
        "ops": [{"op": "add", "k": 0.0, "shape": {"type": "sphere", "c": [0, 0, 0], "r": 5}}],
    }
    spec.update(overrides)
    return spec


def main() -> int:
    # консоль Windows живёт в cp1251: без этого любая не-кириллица роняет скрипт
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(errors="replace")
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "tests/fixtures/regression")
    out.mkdir(parents=True, exist_ok=True)

    # --- STL: битые и крайние случаи ---
    (out / "empty.stl").write_bytes(b"")
    (out / "zero_tris.stl").write_bytes(b"geo-engine".ljust(80, b"\0") + struct.pack("<I", 0))

    with open(out / "trunc.stl", "wb") as f:
        f.write(b"geo-engine".ljust(80, b"\0"))
        f.write(struct.pack("<I", 2))
        f.write(b"\0" * 50)  # заявлено 2 треугольника, записан один

    with open(out / "huge.stl", "wb") as f:
        f.write(b"geo-engine".ljust(80, b"\0"))
        f.write(struct.pack("<I", 0xFFFFFFFF))  # счётчик треугольников не совпадает с файлом

    write_stl(out / "nan.stl", [((0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (float("nan"), 1.0, 0.0))])
    write_stl(out / "inf.stl", [((0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, float("inf"), 0.0))])
    write_stl(out / "degenerate.stl", [((0.0, 0.0, 0.0), (0.0, 0.0, 0.0), (0.0, 0.0, 0.0))] * 2)

    # --- STL: численные крайние случаи, которые обязаны давать корректный отчёт ---
    write_stl(out / "cube_far.stl", cube(10.0, offset=(1.0e6, 0.0, 0.0)))
    write_stl(out / "cube_inverted.stl", inverted(cube(10.0)))

    # --- OBJ ---
    (out / "bad_index.obj").write_text(
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 7\n", encoding="utf-8"
    )
    (out / "no_faces.obj").write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\n", encoding="utf-8")

    # --- 3MF ---
    (out / "not_a_zip.3mf").write_text("это не архив\n", encoding="utf-8")
    write_3mf(out / "no_model.3mf", "", with_model=False)
    write_3mf(out / "component_dag.3mf", dag_model(24))

    # --- glTF ---
    (out / "truncated.glb").write_bytes(b"glTF" + struct.pack("<II", 2, 4096))
    (out / "missing_buffer.gltf").write_text(
        json.dumps(gltf_document("missing.bin")), encoding="utf-8"
    )
    (out / "buffer_traversal.gltf").write_text(
        json.dumps(gltf_document("../secret.bin")), encoding="utf-8"
    )

    # --- SDF: спецификации, которые обязаны отклоняться ---
    specs = {
        "sdf_unknown_op.json": sdf_spec(ops=[{"op": "xor", "k": 0.0, "shape": {"type": "sphere", "c": [0, 0, 0], "r": 5}}]),
        "sdf_negative_k.json": sdf_spec(ops=[{"op": "add", "k": -1.0, "shape": {"type": "sphere", "c": [0, 0, 0], "r": 5}}]),
        "sdf_zero_step.json": sdf_spec(step=0.0),
        "sdf_negative_radius.json": sdf_spec(ops=[{"op": "add", "k": 0.0, "shape": {"type": "sphere", "c": [0, 0, 0], "r": -5}}]),
        "sdf_lo_above_hi.json": sdf_spec(bounds={"lo": [12, -12, -12], "hi": [-12, 12, 12]}),
        "sdf_no_bounds.json": {"step": 1.0, "ops": []},
        "sdf_no_ops.json": {"bounds": {"lo": [-12, -12, -12], "hi": [12, 12, 12]}, "step": 1.0, "ops": []},
        "sdf_tube_zero_radius.json": sdf_spec(
            ops=[{"op": "add", "k": 0.0, "shape": {"type": "tube", "points": [[0, 0, 0, 0], [5, 0, 0, 2]]}}]
        ),
        "sdf_tube_huge_segments.json": sdf_spec(
            ops=[{"op": "add", "k": 0.0, "shape": {"type": "tube", "points": [[0, 0, 0, 2], [5, 0, 0, 2]], "segments": 18446744073709551615}}]
        ),
    }
    for name, spec in specs.items():
        (out / name).write_text(json.dumps(spec, ensure_ascii=False), encoding="utf-8")

    # --- профили проверки ---
    (out / "profile_ok.json").write_text(
        json.dumps(
            {
                "min_wall": 1.5,
                "bed": "180x180x180",
                "overhang": 40.0,
                "samples": 2,
                "thin_sample_ratio": 0.01,
                "top": 5,
                "orientation": True,
            },
            ensure_ascii=False,
            indent=2,
        ),
        encoding="utf-8",
    )
    (out / "profile_unknown_field.json").write_text(
        json.dumps({"min_wall": 1.0, "minwall": 2.0}), encoding="utf-8"
    )
    (out / "profile_bad_value.json").write_text(
        json.dumps({"samples": 99}), encoding="utf-8"
    )

    print(f"записано файлов: {len(list(out.iterdir()))} → {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
