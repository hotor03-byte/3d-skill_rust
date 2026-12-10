#!/usr/bin/env python3
"""Сравнение geo-engine (Rust) и Python-стека (numpy + trimesh + scipy) по этапам.

Что сравнивается и как:
  load        чтение файла (trimesh против собственного загрузчика geo-engine)
  prepare     сварка вершин + удаление вырожденных треугольников
  topology    рёбра, граничные/non-manifold, дубли, оболочки, знаковый объём
  thickness   лучи внутрь из центров треугольников (только если есть rtree/embreex)
  orientation 24 осевые ориентации, площадь нависаний

Время Rust берётся из его же отчёта (timings_ms), то есть оба стека меряют свои
этапы одинаково: от начала этапа до конца, без записи отчёта.

Ограничения (важно для интерпретации):
  * толщина в Python идёт через trimesh.ray (rtree или embreex), в Rust — через BVH
    parry3d: это разные алгоритмы, а не только разные языки;
  * Rust считает параллельно (rayon), Python — в один поток, кроме векторизованных
    операций numpy;
  * сварка в Python делается через np.unique (сортировка), в Rust — хеш-таблица;
  * для 3MF Python не приводит единицы к мм — на время это не влияет, но объёмы
    в отчётах сравнивать нельзя;
  * `mesh.triangles` в отчёте geo-engine — исходное число треугольников до подготовки,
    поэтому после чистки вырожденных число треугольников сверяется только по Python.

Запуск:
    python tools/bench_vs_python.py --out bench_mesh.json
"""

from __future__ import annotations

import argparse
import json
import platform
import statistics
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable

import numpy as np
import scipy.sparse as sp
from scipy.sparse.csgraph import connected_components

REPO = Path(__file__).resolve().parent.parent
EXE = REPO / "target" / "release" / ("geo-engine.exe" if platform.system() == "Windows" else "geo-engine")

DEFAULT_MODELS = [
    Path(r"C:/Users/user/Documents/3D/Зерносушилка/stol_01_seryj_korpus_v5.3mf"),
    Path(r"C:/Users/user/Documents/3D/Части для робота/руки/stack-chan-arm (1).3mf"),
    Path(r"C:/Users/user/Documents/3D/Сушилка/build/ASSEMBLY_COLOR.3mf"),
    Path(r"C:/Users/user/Documents/3D/Зерносушилка/Зерносушилка_на_трале/tmp/native/06/geometry.3mf"),
    Path(r"C:/Users/user/Documents/3D/Части для робота/StackChan+Brick+Hat+–+Front2.3mf"),
]

ORIENTATION_LABELS = [
    f"up {'+' if sz > 0 else '-'}{axis}"
    for axis in "XYZ"
    for sz in (1, -1)
    for other in "XYZ"
    if other != axis
    for _ in (0,)
]


def timed(fn: Callable[[], Any]) -> tuple[Any, float]:
    start = time.perf_counter()
    result = fn()
    return result, (time.perf_counter() - start) * 1000.0


def rust_stages(model: Path, with_orientation: bool) -> dict[str, Any]:
    args = [str(EXE), "check", "--in", str(model), "--quiet", "--compact"]
    if not with_orientation:
        args.append("--no-orientation")
    proc = subprocess.run(args, capture_output=True, text=True, encoding="utf-8", check=False)
    if proc.returncode not in (0, 3):
        raise RuntimeError(f"geo-engine: {proc.stderr.strip()}")
    report = json.loads(proc.stdout)
    return {
        "timings_ms": report["timings_ms"],
        "triangles": report["mesh"]["triangles"],
        "vertices_after_weld": report["mesh"]["vertices_after_weld"],
        "bodies": report["mesh"]["bodies"],
        "topology": report["topology"],
        "thickness": {
            "min_mm": report["thickness"]["min_mm"],
            "median_mm": report["thickness"]["median_mm"],
            "hits": report["thickness"]["hits"],
            "samples": report["thickness"]["samples"],
            "method": report["thickness"]["method"],
        },
        "printability_ok": report["printability"]["ok"],
    }


def load_python(model: Path) -> list[tuple[np.ndarray, np.ndarray]]:
    """Список тел (вершины, треугольники) с применёнными трансформациями, как в geo-engine."""
    import trimesh

    loaded = trimesh.load(model, process=False)
    meshes = loaded.dump(concatenate=False) if hasattr(loaded, "dump") else [loaded]
    return [(np.asarray(m.vertices, dtype=np.float64), np.asarray(m.faces, dtype=np.int64)) for m in meshes]


def weld_body(vertices: np.ndarray, faces: np.ndarray) -> tuple[np.ndarray, np.ndarray, dict[str, Any]]:
    tol = min(max(float(np.linalg.norm(vertices.max(axis=0) - vertices.min(axis=0))) * 1e-6, 1e-6), 1e-3)
    keys = np.round(vertices / tol).astype(np.int64)
    _, first, inverse = np.unique(keys, axis=0, return_index=True, return_inverse=True)
    inverse = inverse.reshape(-1)
    welded = vertices[first]
    remapped = inverse[faces]

    keep = (
        (remapped[:, 0] != remapped[:, 1])
        & (remapped[:, 1] != remapped[:, 2])
        & (remapped[:, 0] != remapped[:, 2])
    )
    tri = welded[remapped]
    area = 0.5 * np.linalg.norm(
        np.cross(tri[:, 1] - tri[:, 0], tri[:, 2] - tri[:, 0]), axis=1
    )
    keep &= area > 1e-12
    dropped = {
        "count": int((~keep).sum()),
        "max_area_mm2": float(area[~keep].max()) if (~keep).any() else 0.0,
    }
    return welded, remapped[keep], dropped


def prepare_python(bodies: list[tuple[np.ndarray, np.ndarray]]) -> tuple[np.ndarray, np.ndarray, dict[str, Any]]:
    """Сварка каждого тела отдельно (тела не сливаются), затем склейка со сдвигом индексов."""
    verts_out: list[np.ndarray] = []
    faces_out: list[np.ndarray] = []
    dropped_count = 0
    dropped_area = 0.0
    offset = 0
    for vertices, faces in bodies:
        welded, kept, dropped = weld_body(vertices, faces)
        verts_out.append(welded)
        faces_out.append(kept + offset)
        offset += len(welded)
        dropped_count += dropped["count"]
        dropped_area = max(dropped_area, dropped["max_area_mm2"])
    return (
        np.concatenate(verts_out),
        np.concatenate(faces_out),
        {"dropped": dropped_count, "max_dropped_area_mm2": dropped_area},
    )


def topology_python(vertices: np.ndarray, faces: np.ndarray) -> dict[str, Any]:
    directed = np.stack(
        [faces[:, [0, 1]], faces[:, [1, 2]], faces[:, [2, 0]]], axis=1
    ).reshape(-1, 2)
    undirected = np.sort(directed, axis=1)
    uniq_edges, edge_index, counts = np.unique(
        undirected, axis=0, return_inverse=True, return_counts=True
    )
    edge_index = edge_index.reshape(-1)

    boundary = int((counts == 1).sum())
    non_manifold = int((counts > 2).sum())

    _, directed_counts = np.unique(directed, axis=0, return_counts=True)
    inconsistent = int((directed_counts[directed_counts > 1] - 1).sum())

    sorted_faces = np.sort(faces, axis=1)
    _, face_counts = np.unique(sorted_faces, axis=0, return_counts=True)
    duplicates = int((face_counts[face_counts > 1] - 1).sum())

    n_tris = len(faces)
    n_edges = len(uniq_edges)
    tri_ids = np.repeat(np.arange(n_tris), 3)
    graph = sp.coo_matrix(
        (
            np.ones(len(tri_ids) * 2, dtype=np.int8),
            (
                np.concatenate([tri_ids, n_tris + edge_index]),
                np.concatenate([n_tris + edge_index, tri_ids]),
            ),
        ),
        shape=(n_tris + n_edges, n_tris + n_edges),
    )
    _, labels = connected_components(graph, directed=False)
    shells = int(len(np.unique(labels[:n_tris])))

    tri = vertices[faces]
    volume = float(np.einsum("ij,ij->i", tri[:, 0], np.cross(tri[:, 1], tri[:, 2])).sum() / 6.0)

    return {
        "closed": boundary == 0 and non_manifold == 0 and n_tris > 0,
        "boundary_edges": boundary,
        "non_manifold_edges": non_manifold,
        "duplicate_faces": duplicates,
        "inconsistent_faces": inconsistent,
        "shells": shells,
        "euler": int(len(vertices) - n_edges + n_tris),
        "inverted": volume < 0.0,
        "volume": volume,
    }


def orientation_matrices() -> np.ndarray:
    axes = np.eye(3)
    out = []
    for uz in range(3):
        for sz in (1.0, -1.0):
            z = axes[uz] * sz
            for ux in range(3):
                if ux == uz:
                    continue
                for sx in (1.0, -1.0):
                    x = axes[ux] * sx
                    y = np.cross(z, x)
                    out.append(np.stack([x, y, z], axis=1))
    return np.array(out)


def orientation_python(vertices: np.ndarray, faces: np.ndarray, overhang_deg: float, bed: list[float]) -> dict[str, Any]:
    tri = vertices[faces]
    cross = np.cross(tri[:, 1] - tri[:, 0], tri[:, 2] - tri[:, 0])
    lengths = np.linalg.norm(cross, axis=1)
    valid = lengths > 1e-12
    normals = cross[valid] / lengths[valid, None]
    areas = 0.5 * lengths[valid]
    total_area = float(areas.sum())
    limit = float(np.cos(np.radians(overhang_deg)))

    lo = vertices.min(axis=0)
    hi = vertices.max(axis=0)
    corners = np.array(
        [[lo[0] if i & 1 == 0 else hi[0], lo[1] if i & 2 == 0 else hi[1], lo[2] if i & 4 == 0 else hi[2]] for i in range(8)]
    )

    best_score = None
    best = None
    for matrix in orientation_matrices():
        rotated = normals @ matrix.T
        mask = (rotated[:, 2] < 0.0) & (-rotated[:, 2] >= limit)
        overhang = float(areas[mask].sum())
        ratio = overhang / total_area if total_area else 0.0
        size = (corners @ matrix.T).max(axis=0) - (corners @ matrix.T).min(axis=0)
        fits = size[0] <= bed[0] and size[1] <= bed[1] and size[2] <= bed[2]
        score = 0.65 * ratio + 0.25 * (size[2] / max(float(np.linalg.norm(hi - lo)), 1e-6)) + 0.10 * (
            (size[0] * size[1]) / max(bed[0] * bed[1], 1.0)
        ) + (0.0 if fits else 10.0)
        if best_score is None or score < best_score:
            best_score = score
            best = {"overhang_ratio": ratio, "size_mm": size.tolist(), "fits_bed": bool(fits), "score": float(score)}
    return {"best": best, "total_area_mm2": total_area}


def thickness_bruteforce(
    vertices: np.ndarray, faces: np.ndarray, max_rays: int | None
) -> dict[str, Any]:
    """Точная трассировка «в лоб» на numpy: каждый луч против всех треугольников.

    Алгоритмически это O(лучи × треугольники), а не BVH, поэтому время нельзя
    масштабировать на полный меш — сравнение ведётся по стоимости одного луча.
    """
    tri = vertices[faces]
    v0 = tri[:, 0]
    e1 = tri[:, 1] - v0
    e2 = tri[:, 2] - v0
    cross = np.cross(e1, e2)
    lengths = np.linalg.norm(cross, axis=1)
    ok = lengths > 1e-12
    normals = np.zeros_like(cross)
    normals[ok] = cross[ok] / lengths[ok, None]

    diag = float(np.linalg.norm(vertices.max(axis=0) - vertices.min(axis=0)))
    eps = max(diag * 1e-5, 1e-6)
    max_toi = diag * 4.0

    indices = np.arange(len(faces))[ok]
    if max_rays is not None and len(indices) > max_rays:
        indices = indices[:: max(len(indices) // max_rays, 1)][:max_rays]

    chunk = 200_000
    distances = np.full(len(indices), np.nan)
    for slot, fi in enumerate(indices):
        origin = tri[fi].mean(axis=0) - normals[fi] * eps
        direction = -normals[fi]
        best = np.inf
        for start in range(0, len(faces), chunk):
            stop = min(start + chunk, len(faces))
            a0 = v0[start:stop]
            a1 = e1[start:stop]
            a2 = e2[start:stop]
            pvec = np.cross(direction, a2)
            det = np.einsum("ij,ij->i", pvec, a1)
            valid = np.abs(det) > 1e-18
            if not valid.any():
                continue
            inv = np.zeros_like(det)
            inv[valid] = 1.0 / det[valid]
            tvec = origin - a0
            u = np.einsum("ij,ij->i", tvec, pvec) * inv
            qvec = np.cross(tvec, a1)
            v = (qvec @ direction) * inv
            t = np.einsum("ij,ij->i", a2, qvec) * inv
            hit = valid & (u >= 0.0) & (v >= 0.0) & (u + v <= 1.0) & (t > 1e-9) & (t < max_toi)
            if hit.any():
                best = min(best, float(t[hit].min()))
        if np.isfinite(best):
            distances[slot] = best

    valid_hits = distances[~np.isnan(distances)]
    return {
        "method": "bruteforce-numpy",
        "rays": int(len(indices)),
        "hits": int(len(valid_hits)),
        "min_mm": float(valid_hits.min()) if len(valid_hits) else None,
        "median_mm": float(np.median(valid_hits)) if len(valid_hits) else None,
    }


def thickness_python(vertices: np.ndarray, faces: np.ndarray, max_rays: int | None) -> dict[str, Any] | None:
    try:
        import rtree  # noqa: F401
    except ImportError:
        try:
            import embreex  # noqa: F401
        except ImportError:
            return None
    import trimesh

    mesh = trimesh.Trimesh(vertices, faces, process=False)
    centers = mesh.triangles_center
    normals = mesh.face_normals
    if max_rays is not None and len(centers) > max_rays:
        step = len(centers) // max_rays
        centers = centers[::step][:max_rays]
        normals = normals[::step][:max_rays]
    hits = mesh.ray.intersects_first(centers, -normals)
    distances = np.array(
        [
            np.linalg.norm(centers[i] - mesh.vertices[h]) if h is not None else np.nan
            for i, h in enumerate(hits)
        ]
    )
    valid = distances[~np.isnan(distances)]
    return {
        "rays": int(len(centers)),
        "hits": int(len(valid)),
        "min_mm": float(valid.min()) if len(valid) else None,
        "median_mm": float(np.median(valid)) if len(valid) else None,
    }


def median_of(fn: Callable[[], tuple[Any, float]], iters: int) -> tuple[Any, float]:
    results = []
    for _ in range(iters):
        results.append(fn())
    times = [t for _, t in results]
    return results[0][0], statistics.median(times)


def bench_model(model: Path, iters: int, with_orientation: bool, max_rays: int | None) -> dict[str, Any]:
    rust = rust_stages(model, with_orientation)

    bodies, load_ms = median_of(lambda: timed(lambda: load_python(model)), iters)
    raw_triangles = int(sum(len(faces) for _, faces in bodies))
    (welded, faces, prep_info), prepare_ms = median_of(
        lambda: timed(lambda: prepare_python(bodies)), iters
    )
    topo, topo_ms = median_of(lambda: timed(lambda: topology_python(welded, faces)), iters)
    orient_ms = None
    orient = None
    if with_orientation:
        orient, orient_ms = median_of(
            lambda: timed(lambda: orientation_python(welded, faces, 45.0, [256.0, 256.0, 250.0])), iters
        )
    thickness_ms = None
    thickness = thickness_python(welded, faces, max_rays)
    if thickness is None:
        thickness, thickness_ms = median_of(
            lambda: timed(lambda: thickness_bruteforce(welded, faces, max_rays)), 1
        )
    else:
        thickness, thickness_ms = median_of(
            lambda: timed(lambda: thickness_python(welded, faces, max_rays)), 1
        )

    return {
        "model": str(model),
        "rust": rust,
        "python": {
            "load_ms": load_ms,
            "prepare_ms": prepare_ms,
            "topology_ms": topo_ms,
            "orientation_ms": orient_ms,
            "thickness_ms": thickness_ms,
            "bodies": len(bodies),
            "raw_triangles": raw_triangles,
            "triangles": int(len(faces)),
            "vertices_after_weld": int(len(welded)),
            "dropped_degenerate": prep_info,
            "topology": topo,
            "orientation": orient,
            "thickness": thickness,
        },
        "ratio_rust_over_python": {
            "load": rust["timings_ms"]["load"] / load_ms if load_ms else None,
            "prepare": rust["timings_ms"]["prepare"] / prepare_ms if prepare_ms else None,
            "topology": rust["timings_ms"]["topology"] / topo_ms if topo_ms else None,
            "orientation": (
                rust["timings_ms"]["orientation"] / orient_ms if orient_ms else None
            ),
            "thickness": (
                rust["timings_ms"]["thickness"] / thickness_ms if thickness_ms else None
            ),
        },
        "agreement": {
            "bodies": rust["bodies"] == len(bodies),
            "raw_triangles": rust["triangles"] == raw_triangles,
            "vertices_after_weld": rust["vertices_after_weld"] == int(len(welded)),
            "boundary_edges": rust["topology"]["boundary_edges"] == topo["boundary_edges"],
            "non_manifold_edges": rust["topology"]["non_manifold_edges"] == topo["non_manifold_edges"],
            "shells": rust["topology"]["shells"] == topo["shells"],
            "closed": rust["topology"]["closed"] == topo["closed"],
        },
    }


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--models", nargs="*", default=[str(p) for p in DEFAULT_MODELS])
    parser.add_argument("--iters", type=int, default=3)
    parser.add_argument("--no-orientation", action="store_true")
    parser.add_argument("--max-rays", type=int, default=None, help="ограничить число лучей в Python")
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args()

    if not EXE.is_file():
        print(f"нет бинарника {EXE}: соберите cargo build --release", file=sys.stderr)
        return 1

    results = []
    for raw in args.models:
        model = Path(raw)
        if not model.is_file():
            print(f"пропуск (нет файла): {model}", file=sys.stderr)
            continue
        print(f"== {model.name}", flush=True)
        result = bench_model(model, args.iters, not args.no_orientation, args.max_rays)
        results.append(result)
        rust, python = result["rust"], result["python"]
        print(
            f"   тел: rust {rust['bodies']} / python {python['bodies']}; "
            f"треугольников (исходных): rust {rust['triangles']} / python {python['raw_triangles']} "
            f"(после чистки python {python['triangles']}); "
            f"вершин после сварки: rust {rust['vertices_after_weld']} / python {python['vertices_after_weld']}"
        )
        mismatched = [k for k, ok in result["agreement"].items() if not ok]
        print(f"   совпадение метрик: {'да' if not mismatched else 'нет — ' + ', '.join(mismatched)}")
        for stage in ("load", "prepare", "topology", "orientation", "thickness"):
            py = python.get(f"{stage}_ms")
            rs = rust["timings_ms"].get(stage)
            if py is None or rs is None:
                print(f"   {stage:11s} rust {rs:9.1f} мс | python   —")
                continue
            print(f"   {stage:11s} rust {rs:9.1f} мс | python {py:9.1f} мс | rust/python {rs / py:6.2f}")
        if python["thickness"] is not None:
            py_t = python["thickness"]
            rs_t = rust["thickness"]
            per_ray_rs = rust["timings_ms"]["thickness"] / max(rs_t["samples"], 1)
            per_ray_py = python["thickness_ms"] / max(py_t["rays"], 1)
            print(
                f"   толщина: rust {rs_t['samples']} лучей ({rs_t['method']}), "
                f"{per_ray_rs * 1000:.2f} мкс/луч; python {py_t['rays']} лучей ({py_t['method']}), "
                f"{per_ray_py * 1000:.2f} мкс/луч"
            )

    payload = {
        "python": sys.version.split()[0],
        "numpy": np.__version__,
        "platform": platform.platform(),
        "iters": args.iters,
        "models": results,
    }
    if args.out:
        args.out.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"записано: {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
