#!/usr/bin/env python3
"""Сравнение geo-engine sdf (Rust) и Python-стека (numpy + scikit-image).

Этапы:
  field   заполнение решётки SDF по спецификации (numpy, только в рамке примитива + pad)
  mesh    извлечение сетки: surface nets в Rust против skimage.measure.marching_cubes
  write   запись бинарного STL

Семантика поля повторяет sdf_kit/geo-engine: FAR = 50, полиномиальный smin/smax,
pad для add = k + 2h + 0.5, pad для sub = 1 + k, NaN → FAR.

Ограничения:
  * meshing — принципиально разные алгоритмы (surface nets против marching cubes),
    поэтому число вершин и треугольников совпадать не обязано; сравниваются время и
    объём тела;
  * numpy считает поле векторизованно в один поток, Rust — rayon по x-слоям;
  * Python-версия пишет STL через trimesh, Rust — напрямую.

Запуск:
    python tools/bench_sdf.py --out bench_sdf.json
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

REPO = Path(__file__).resolve().parent.parent
EXE = REPO / "target" / "release" / ("geo-engine.exe" if platform.system() == "Windows" else "geo-engine")
FAR = 50.0


def timed(fn: Callable[[], Any]) -> tuple[Any, float]:
    start = time.perf_counter()
    result = fn()
    return result, (time.perf_counter() - start) * 1000.0


def median_of(fn: Callable[[], tuple[Any, float]], iters: int) -> tuple[Any, float]:
    runs = [fn() for _ in range(iters)]
    return runs[0][0], statistics.median(t for _, t in runs)


def shape_bounds(shape: dict[str, Any]) -> tuple[np.ndarray, np.ndarray]:
    kind = shape["type"]
    if kind == "sphere":
        c = np.array(shape["c"], dtype=float)
        r = float(shape["r"])
        return c - r, c + r
    if kind == "capsule":
        a = np.array(shape["a"], dtype=float)
        b = np.array(shape["b"], dtype=float)
        m = max(float(shape["r1"]), float(shape["r2"]))
        return np.minimum(a, b) - m, np.maximum(a, b) + m
    if kind == "ellipsoid":
        c = np.array(shape["c"], dtype=float)
        m = float(np.max(shape["radii"]))
        return c - m, c + m
    raise SystemExit(f"bench_sdf: примитив {kind!r} не поддерживается")


def eval_shape(shape: dict[str, Any], p: np.ndarray) -> np.ndarray:
    kind = shape["type"]
    if kind == "sphere":
        c = np.array(shape["c"], dtype=float)
        return np.linalg.norm(p - c, axis=-1) - float(shape["r"])
    if kind == "capsule":
        a = np.array(shape["a"], dtype=float)
        b = np.array(shape["b"], dtype=float)
        r1, r2 = float(shape["r1"]), float(shape["r2"])
        ry = float(shape.get("ry", 1.0))
        ba = b - a
        bay = ba[1] / ry
        l2 = max(float(ba[0] ** 2 + bay**2 + ba[2] ** 2), 1e-12)
        px = p[..., 0] - a[0]
        py = (p[..., 1] - a[1]) / ry
        pz = p[..., 2] - a[2]
        t = np.clip((px * ba[0] + py * bay + pz * ba[2]) / l2, 0.0, 1.0)
        d = np.stack([px - ba[0] * t, py - bay * t, pz - ba[2] * t], axis=-1)
        return (np.linalg.norm(d, axis=-1) - (r1 + (r2 - r1) * t)) * min(ry, 1.0)
    if kind == "ellipsoid":
        c = np.array(shape["c"], dtype=float)
        l, w, h = (float(v) for v in shape["radii"])
        axis = np.array(shape.get("axis", [0.0, 1.0, 0.0]), dtype=float)
        u = axis / np.linalg.norm(axis)
        e1 = np.cross(u, [0.0, 1.0, 0.0])
        if np.linalg.norm(e1) < 1e-6:
            e1 = np.array([1.0, 0.0, 0.0])
        e1 = e1 / np.linalg.norm(e1)
        e2 = np.cross(u, e1)
        q = p - c
        a = q @ u
        b1 = q @ e1
        b2 = q @ e2
        k0 = np.sqrt((a / l) ** 2 + (b1 / w) ** 2 + (b2 / h) ** 2)
        k1 = np.sqrt((a / l**2) ** 2 + (b1 / w**2) ** 2 + (b2 / h**2) ** 2)
        return k0 * (k0 - 1.0) / np.maximum(k1, 1e-9)
    raise SystemExit(f"bench_sdf: примитив {kind!r} не поддерживается")


def region(lo: np.ndarray, h: float, n: np.ndarray, bmin: np.ndarray, bmax: np.ndarray):
    i0 = np.zeros(3, dtype=int)
    i1 = np.zeros(3, dtype=int)
    for axis in range(3):
        low = np.floor((bmin[axis] - lo[axis]) / h)
        high = np.ceil((bmax[axis] - lo[axis]) / h) + 1.0
        i0[axis] = int(np.clip(0.0 if np.isnan(low) else low, 0, n[axis]))
        i1[axis] = int(np.clip(0.0 if np.isnan(high) else high, 0, n[axis]))
        if i0[axis] >= i1[axis]:
            return None
    return i0, i1


def combine(a: np.ndarray, value: np.ndarray, k: float, op: str) -> np.ndarray:
    if op == "add":
        if k <= 0.0:
            return np.minimum(a, value)
        hh = np.clip(0.5 + 0.5 * (value - a) / k, 0.0, 1.0)
        return value * (1.0 - hh) + a * hh - k * hh * (1.0 - hh)
    b = -value
    if k <= 0.0:
        return np.maximum(a, b)
    hh = np.clip(0.5 - 0.5 * (b - a) / k, 0.0, 1.0)
    return b * (1.0 - hh) + a * hh + k * hh * (1.0 - hh)


def build_field(spec: dict[str, Any]) -> tuple[np.ndarray, np.ndarray, float]:
    lo = np.array(spec["bounds"]["lo"], dtype=float)
    hi = np.array(spec["bounds"]["hi"], dtype=float)
    h = float(spec["step"])
    n = np.array([int(np.ceil((hi[a] - lo[a]) / h)) + 1 for a in range(3)], dtype=int)
    d = np.full(tuple(n), FAR, dtype=np.float32)

    for op in spec["ops"]:
        shape = op["shape"]
        k = float(op.get("k", 0.0))
        bmin, bmax = shape_bounds(shape)
        pad = k + 2.0 * h + 0.5 if op["op"] == "add" else 1.0 + k
        reg = region(lo, h, n, bmin - pad, bmax + pad)
        if reg is None:
            continue
        i0, i1 = reg
        xs = lo[0] + h * np.arange(i0[0], i1[0])
        ys = lo[1] + h * np.arange(i0[1], i1[1])
        zs = lo[2] + h * np.arange(i0[2], i1[2])
        grid = np.stack(np.meshgrid(xs, ys, zs, indexing="ij"), axis=-1)
        value = eval_shape(shape, grid)
        value = np.nan_to_num(value, nan=FAR, posinf=FAR, neginf=FAR).astype(np.float32)
        block = d[i0[0]:i1[0], i0[1]:i1[1], i0[2]:i1[2]]
        d[i0[0]:i1[0], i0[1]:i1[1], i0[2]:i1[2]] = combine(block, value, k, op["op"])
    return d, lo, h


def mesh_field(d: np.ndarray, lo: np.ndarray, h: float) -> tuple[np.ndarray, np.ndarray]:
    from skimage import measure

    verts, faces, _, _ = measure.marching_cubes(d, level=0.0, spacing=(h, h, h))
    return verts + lo, faces


def signed_volume(verts: np.ndarray, faces: np.ndarray) -> float:
    tri = verts[faces]
    return float(np.einsum("ij,ij->i", tri[:, 0], np.cross(tri[:, 1], tri[:, 2])).sum() / 6.0)


def rust_sdf(spec_path: Path, out_stl: Path) -> dict[str, Any]:
    proc = subprocess.run(
        [str(EXE), "sdf", "--in", str(spec_path), "--out", str(out_stl), "--quiet", "--compact"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"geo-engine sdf: {proc.stderr.strip()}")
    report = json.loads(proc.stdout)
    return {
        "timings_ms": report["timings_ms"],
        "grid": report["field"]["grid"],
        "points": report["field"]["points"],
        "touches_border": report["field"]["touches_border"],
        "triangles": report["mesh"]["triangles"],
        "vertices": report["mesh"]["vertices"],
        "volume_mm3": report["mesh"]["volume_mm3"],
    }


def bench_spec(spec_path: Path, iters: int, out_dir: Path) -> dict[str, Any]:
    spec = json.loads(spec_path.read_text(encoding="utf-8"))
    out_dir.mkdir(parents=True, exist_ok=True)
    rust = rust_sdf(spec_path, out_dir / f"{spec_path.stem}-rust.stl")

    d, lo, h = build_field(spec)
    (_, field_ms) = median_of(lambda: timed(lambda: build_field(spec)), iters)
    (verts, faces), mesh_ms = median_of(lambda: timed(lambda: mesh_field(d, lo, h)), iters)

    import trimesh

    stl_path = out_dir / f"{spec_path.stem}-python.stl"
    (_, write_ms) = median_of(
        lambda: timed(lambda: trimesh.Trimesh(verts, faces, process=False).export(stl_path)), iters
    )
    volume = signed_volume(verts, faces)

    return {
        "spec": str(spec_path),
        "rust": rust,
        "python": {
            "field_ms": field_ms,
            "mesh_ms": mesh_ms,
            "write_ms": write_ms,
            "grid": list(d.shape),
            "points": int(d.size),
            "triangles": int(len(faces)),
            "vertices": int(len(verts)),
            "volume_mm3": volume,
        },
        "ratio_rust_over_python": {
            "field": rust["timings_ms"]["field"] / field_ms,
            "mesh": rust["timings_ms"]["mesh"] / mesh_ms,
            "write": rust["timings_ms"]["write"] / write_ms,
        },
        "volume_delta_rel": abs(rust["volume_mm3"] - volume) / max(abs(rust["volume_mm3"]), 1e-9),
    }


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--specs", nargs="*", default=[str(REPO / "examples" / "sdf_sphere_cut.json")])
    parser.add_argument("--iters", type=int, default=3)
    parser.add_argument("--step", type=float, default=None, help="переопределить шаг поля (для крупных решёток)")
    parser.add_argument("--out-dir", type=Path, default=REPO / "target" / "bench")
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args()

    if not EXE.is_file():
        print(f"нет бинарника {EXE}: соберите cargo build --release", file=sys.stderr)
        return 1

    results = []
    for raw in args.specs:
        spec_path = Path(raw)
        if not spec_path.is_file():
            print(f"пропуск (нет файла): {spec_path}", file=sys.stderr)
            continue
        if args.step is not None:
            spec = json.loads(spec_path.read_text(encoding="utf-8"))
            spec["step"] = args.step
            args.out_dir.mkdir(parents=True, exist_ok=True)
            spec_path = args.out_dir / f"{spec_path.stem}-step{args.step}.json"
            spec_path.write_text(json.dumps(spec, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"== {spec_path.name}", flush=True)
        result = bench_spec(spec_path, args.iters, args.out_dir)
        results.append(result)
        rust, python = result["rust"], result["python"]
        print(f"   решётка: rust {rust['grid']} / python {python['grid']}")
        print(
            f"   треугольников: rust {rust['triangles']} / python {python['triangles']}; "
            f"объём rust {rust['volume_mm3']:.2f} мм³ / python {python['volume_mm3']:.2f} мм³ "
            f"(расхождение {result['volume_delta_rel'] * 100:.2f}%)"
        )
        for stage in ("field", "mesh", "write"):
            rs = rust["timings_ms"][stage]
            py = python[f"{stage}_ms"]
            print(f"   {stage:6s} rust {rs:9.1f} мс | python {py:9.1f} мс | rust/python {rs / py:6.2f}")

    payload = {
        "python": sys.version.split()[0],
        "numpy": np.__version__,
        "platform": platform.platform(),
        "iters": args.iters,
        "specs": results,
    }
    if args.out:
        args.out.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"записано: {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
