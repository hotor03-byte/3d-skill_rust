#!/usr/bin/env python3
"""MCP-сервер geo-engine: stdio + JSON-RPC 2.0, только стандартная библиотека.

Инструменты:
    geo_check        полный отчёт по модели (топология, толщина, ориентация)
    geo_check_batch  пакетная проверка по JSON-манифесту
    geo_convert      STL/OBJ/3MF/GLB/glTF → бинарный STL в мм
    geo_export_3mf   модели → 3MF-пакет с метаданными пластины Bambu Studio
    geo_sdf          поле расстояний по спецификации → STL
    geo_self_test    самопроверка бинарника на встроенном кубе

Путь к бинарнику: переменная окружения GEO_ENGINE_BIN, иначе
`<репозиторий>/target/release/geo-engine[.exe]`, иначе `geo-engine` из PATH.
Таймаут: GEO_ENGINE_TIMEOUT (секунды, по умолчанию 300).

Запуск вручную:
    python geo_engine_mcp.py
Регистрация в клиенте MCP: команда `python`, аргумент — полный путь к этому файлу.
"""

from __future__ import annotations

import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Iterable

PROTOCOL_VERSION = "2024-11-05"
SERVER_INFO = {"name": "geo-engine", "version": "0.11.0"}
DEFAULT_TIMEOUT = 300.0
SDF_SCHEMA = "geo-engine/sdf/v1"
SDF_MAX_POINTS = 64_000_000
F32_MAX = 3.4028234663852886e38
U64_MAX = (1 << 64) - 1

PARSE_ERROR = -32700
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
INTERNAL_ERROR = -32603

CHECK_PROPERTIES: dict[str, Any] = {
    "path": {"type": "string", "description": "Путь к модели: .stl, .obj, .3mf, .glb или .gltf"},
    "min_wall": {"type": "number", "description": "Минимальная толщина стенки, мм", "default": 0.8},
    "thin_sample_ratio": {
        "type": "number",
        "description": "Доля тонких замеров, при которой THIN_WALL становится ошибкой (0..1)",
        "default": 0.0,
    },
    "bed": {"type": "string", "description": "Стол печати, например 256x256x250", "default": "256x256x250"},
    "overhang": {"type": "number", "description": "Порог нависаний, градусы от вертикали", "default": 45.0},
    "samples": {"type": "integer", "description": "Лучей на треугольник (1..16)", "default": 1},
    "scale": {"type": "number", "description": "Масштаб после перевода в мм", "default": 1.0},
    "top": {"type": "integer", "description": "Сколько ориентаций вернуть (1..24)", "default": 3},
    "no_orientation": {"type": "boolean", "description": "Не считать ориентацию", "default": False},
    "profile": {
        "type": "string",
        "description": (
            "Путь к JSON-профилю проверки: значения по умолчанию для параметров; "
            "явно переданные аргументы важнее профиля"
        ),
    },
}

TOOLS: list[dict[str, Any]] = [
    {
        "name": "geo_check",
        "description": (
            "Полный отчёт geo-engine по модели: замкнутость и оболочки, толщина стенок "
            "лучевым методом, ориентация на столе. Возвращает JSON схемы geo-engine/report/v1."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                **CHECK_PROPERTIES,
                "thin_map": {
                    "type": "string",
                    "description": (
                        "Куда записать карту толщин по треугольникам исходного файла "
                        "(схема geo-engine/thin-map/v1)"
                    ),
                },
            },
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "geo_check_batch",
        "description": (
            "Пакетная проверка по манифесту {\"models\": [...]}. Пишет report-N.json и batch.json "
            "в out_dir; возвращает манифест схемы geo-engine/batch/v1."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "manifest": {"type": "string", "description": "Путь к JSON-манифесту"},
                "out_dir": {"type": "string", "description": "Каталог для отчётов"},
                **{k: v for k, v in CHECK_PROPERTIES.items() if k != "path"},
            },
            "required": ["manifest", "out_dir"],
            "additionalProperties": False,
        },
    },
    {
        "name": "geo_convert",
        "description": (
            "Конвертация STL/OBJ/3MF/GLB/glTF в бинарный STL в миллиметрах силами ядра: "
            "единицы и трансформации 3MF/glTF применяются автоматически. out — один STL "
            "со всеми телами; out_dir — по одному STL на тело (body-N.stl), тела не "
            "смешиваются. Возвращает список записанных файлов."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Путь к исходной модели"},
                "out": {"type": "string", "description": "Один STL со всеми телами"},
                "out_dir": {"type": "string", "description": "Каталог: по одному STL на тело"},
                "scale": {
                    "type": "number",
                    "description": "Масштаб координат после перевода в мм",
                    "default": 1.0,
                },
                "weld": {
                    "type": "number",
                    "description": "Допуск сварки вершин, мм (0 — отключить; по умолчанию авто)",
                },
            },
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "geo_export_3mf",
        "description": (
            "Собрать 3MF-пакет для Bambu Studio: геометрия в мм плюс "
            "Metadata/model_settings.config (имена объектов, экструдеры, пластины). "
            "Источник — ровно одно из двух: paths (одна пластина) или plates "
            "(несколько пластин с объектами). out — путь к 3MF. profile — готовый JSON "
            "project_settings.config из Bambu Studio, встраивается без изменений. "
            "Возвращает путь записанного файла."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "paths": {
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 1,
                    "description": "Файлы моделей одной пластины; каждое тело станет объектом",
                },
                "plates": {
                    "type": "array",
                    "minItems": 1,
                    "description": "Несколько пластин: имя и список объектов",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "description": "Имя пластины"},
                            "objects": {
                                "type": "array",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "path": {"type": "string", "description": "Файл модели"},
                                        "name": {"type": "string", "description": "Имя объекта"},
                                        "extruder": {
                                            "type": "integer",
                                            "minimum": 1,
                                            "maximum": 16,
                                            "default": 1,
                                            "description": "Слот экструдера (AMS)",
                                        },
                                    },
                                    "required": ["path"],
                                    "additionalProperties": False,
                                },
                            },
                        },
                        "required": ["objects"],
                        "additionalProperties": False,
                    },
                },
                "out": {"type": "string", "description": "Куда записать 3MF-пакет"},
                "plate_name": {
                    "type": "string",
                    "description": "Имя пластины для paths (с plates имена берутся из задания)",
                    "default": "",
                },
                "profile": {
                    "type": "string",
                    "description": "JSON-профиль печати Bambu (project_settings.config)",
                },
                "scale": {
                    "type": "number",
                    "description": "Масштаб координат после перевода в мм",
                    "default": 1.0,
                },
                "weld": {
                    "type": "number",
                    "description": "Допуск сварки вершин, мм (0 — отключить; по умолчанию авто)",
                },
            },
            "required": ["out"],
            "additionalProperties": False,
        },
    },
    {
        "name": "geo_sdf",
        "description": (
            "Строит поле расстояний по JSON-спецификации (bounds, step, ops) и извлекает сетку "
            "surface nets. Пишет STL и возвращает отчёт схемы geo-engine/sdf/v1."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "spec": {"type": "string", "description": "Путь к JSON-спецификации поля"},
                "out": {"type": "string", "description": "Куда записать STL"},
                "field_only": {"type": "boolean", "description": "Только поле, без сетки", "default": False},
                "min_volume": {
                    "type": "number",
                    "description": "Объём куска, ниже которого он считается шумом, мм³",
                    "default": 1.0,
                },
            },
            "required": ["spec"],
            "additionalProperties": False,
        },
    },
    {
        "name": "geo_self_test",
        "description": "Самопроверка бинарника на встроенном кубе 10x10x10 мм.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
]


class ToolError(RuntimeError):
    """Ошибка инструмента: возвращается клиенту как isError, а не как ошибка JSON-RPC."""


def resolve_binary() -> str:
    env = os.environ.get("GEO_ENGINE_BIN")
    if env:
        path = Path(env).expanduser()
        if not path.is_file():
            raise ToolError(f"GEO_ENGINE_BIN указывает на несуществующий файл: {path}")
        return str(path)
    name = "geo-engine.exe" if os.name == "nt" else "geo-engine"
    local = Path(__file__).resolve().parent.parent / "target" / "release" / name
    if local.is_file():
        return str(local)
    found = shutil.which("geo-engine")
    if found:
        return found
    raise ToolError(
        "не найден бинарник geo-engine: соберите `cargo build --release` "
        "или задайте GEO_ENGINE_BIN"
    )


def timeout() -> float:
    raw = os.environ.get("GEO_ENGINE_TIMEOUT")
    if not raw:
        return DEFAULT_TIMEOUT
    try:
        value = float(raw)
    except ValueError:
        raise ToolError(f"GEO_ENGINE_TIMEOUT не число: {raw!r}") from None
    if value <= 0:
        raise ToolError("GEO_ENGINE_TIMEOUT должен быть больше нуля")
    return value


def require_file(raw: str, what: str) -> str:
    path = Path(raw).expanduser()
    if not path.is_file():
        raise ToolError(f"{what} не найден: {path}")
    return str(path)


def number(value: Any, name: str, minimum: float | None = None, maximum: float | None = None) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ToolError(f"{name} должен быть числом, получено {value!r}")
    try:
        finite = math.isfinite(value)
    except OverflowError:
        finite = False
    if not finite:
        raise ToolError(f"{name} должен быть конечным числом, получено {value!r}")
    if minimum is not None and value < minimum:
        raise ToolError(f"{name} должен быть >= {minimum}, получено {value}")
    if maximum is not None and value > maximum:
        raise ToolError(f"{name} должен быть <= {maximum}, получено {value}")
    return float(value)


def integer(value: Any, name: str, minimum: int, maximum: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ToolError(f"{name} должен быть целым числом, получено {value!r}")
    if not minimum <= value <= maximum:
        raise ToolError(f"{name} должен быть в диапазоне {minimum}..{maximum}, получено {value}")
    return value


def flag(value: Any, name: str) -> bool:
    if not isinstance(value, bool):
        raise ToolError(f"{name} должен быть true/false, получено {value!r}")
    return value


def expect_schema(text: str, schema: str) -> str:
    """Проверка схемы до разбора: клиент не должен молча читать чужой контракт."""
    try:
        data = json.loads(text)
    except json.JSONDecodeError as err:
        raise ToolError(f"geo-engine вернул не JSON: {err}") from None
    got = data.get("schema") if isinstance(data, dict) else type(data).__name__
    if got != schema:
        raise ToolError(f"ожидалась схема {schema}, получено {got}")
    return text


def _object(value: Any, path: str, required: Iterable[str]) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise ToolError(f"{path} должен быть объектом, получено {type(value).__name__}")
    missing = sorted(set(required) - value.keys())
    if missing:
        raise ToolError(f"{path}: отсутствуют обязательные поля: {', '.join(missing)}")
    return value


def _array(value: Any, path: str, length: int) -> list[Any]:
    if not isinstance(value, list) or len(value) != length:
        raise ToolError(f"{path} должен быть списком длины {length}, получено {value!r}")
    return value


def _string(value: Any, path: str) -> str:
    if not isinstance(value, str) or not value:
        raise ToolError(f"{path} должен быть непустой строкой, получено {value!r}")
    return value


def _vector(
    value: Any,
    path: str,
    *,
    minimum: float | None = None,
    maximum: float | None = None,
) -> list[float]:
    return [
        number(item, f"{path}[{index}]", minimum=minimum, maximum=maximum)
        for index, item in enumerate(_array(value, path, 3))
    ]


def _close(got: float, expected: float, path: str) -> None:
    if not math.isclose(got, expected, rel_tol=1e-6, abs_tol=1e-6):
        raise ToolError(f"{path}: получено {got}, ожидалось {expected}")


def _sdf_bbox(value: Any, path: str) -> dict[str, list[float]]:
    bbox = _object(value, path, ("min", "max", "size", "center"))
    minimum = _vector(bbox["min"], f"{path}.min", maximum=F32_MAX)
    maximum = _vector(bbox["max"], f"{path}.max", maximum=F32_MAX)
    size = _vector(bbox["size"], f"{path}.size", minimum=0.0, maximum=F32_MAX)
    center = _vector(bbox["center"], f"{path}.center", maximum=F32_MAX)
    for axis in range(3):
        if maximum[axis] < minimum[axis]:
            raise ToolError(f"{path}: max должен быть >= min по оси {axis}")
        _close(size[axis], maximum[axis] - minimum[axis], f"{path}.size[{axis}]")
        _close(
            center[axis],
            minimum[axis] + (maximum[axis] - minimum[axis]) / 2.0,
            f"{path}.center[{axis}]",
        )
    return bbox


def _reject_json_constant(value: str) -> None:
    raise ValueError(f"некорректное JSON-число {value}")


def expect_sdf_report(text: str, *, field_only: bool) -> str:
    """Строгая проверка ответа geo-engine/sdf/v1 перед возвратом клиенту.

    Неизвестные дополнительные поля допускаются: версия контракта меняется
    аддитивно. Обязательные поля, их типы, диапазоны и связи проверяются.
    """
    expect_schema(text, SDF_SCHEMA)
    try:
        data = json.loads(text, parse_constant=_reject_json_constant)
    except (json.JSONDecodeError, ValueError) as err:
        raise ToolError(f"geo-engine вернул не JSON: {err}") from None

    report = _object(
        data,
        "ответ",
        ("schema", "tool_version", "spec", "field", "mesh", "output", "timings_ms"),
    )
    _string(report["tool_version"], "tool_version")

    spec = _object(
        report["spec"],
        "spec",
        ("path", "bytes", "step_mm", "bounds_mm", "operations", "min_part_volume_mm3"),
    )
    _string(spec["path"], "spec.path")
    integer(spec["bytes"], "spec.bytes", 0, U64_MAX)
    number(spec["step_mm"], "spec.step_mm", minimum=0.0, maximum=F32_MAX)
    if spec["step_mm"] <= 0.0:
        raise ToolError("spec.step_mm должен быть больше нуля")
    number(spec["min_part_volume_mm3"], "spec.min_part_volume_mm3", 0.0, F32_MAX)
    integer(spec["operations"], "spec.operations", 0, U64_MAX)
    bounds = _array(spec["bounds_mm"], "spec.bounds_mm", 2)
    bounds_lo = _vector(bounds[0], "spec.bounds_mm[0]", maximum=F32_MAX)
    bounds_hi = _vector(bounds[1], "spec.bounds_mm[1]", maximum=F32_MAX)
    for axis in range(3):
        if bounds_hi[axis] <= bounds_lo[axis]:
            raise ToolError(f"spec.bounds_mm: hi должен быть больше lo по оси {axis}")
        if bounds_hi[axis] - bounds_lo[axis] > F32_MAX:
            raise ToolError(f"spec.bounds_mm: размер по оси {axis} превышает предел f32")

    field = _object(
        report["field"],
        "field",
        ("grid", "points", "applied_operations", "touches_border"),
    )
    grid = [
        integer(item, f"field.grid[{axis}]", 2, SDF_MAX_POINTS)
        for axis, item in enumerate(_array(field["grid"], "field.grid", 3))
    ]
    points = integer(field["points"], "field.points", 1, SDF_MAX_POINTS)
    if points != grid[0] * grid[1] * grid[2]:
        raise ToolError(
            "field.points не соответствует произведению field.grid: "
            f"{points} != {grid[0] * grid[1] * grid[2]}"
        )
    integer(field["applied_operations"], "field.applied_operations", 0, U64_MAX)
    if not isinstance(field["touches_border"], bool):
        raise ToolError("field.touches_border должен быть true/false")

    mesh = report["mesh"]
    if mesh is not None:
        mesh = _object(
            mesh,
            "mesh",
            ("vertices", "triangles", "bbox", "size_mm", "volume_mm3", "surface_area_mm2"),
        )
        integer(mesh["vertices"], "mesh.vertices", 1, U64_MAX)
        integer(mesh["triangles"], "mesh.triangles", 1, U64_MAX)
        bbox = _sdf_bbox(mesh["bbox"], "mesh.bbox")
        size_mm = _vector(mesh["size_mm"], "mesh.size_mm", minimum=0.0, maximum=F32_MAX)
        for axis in range(3):
            _close(size_mm[axis], bbox["size"][axis], f"mesh.size_mm[{axis}]")
        number(mesh["volume_mm3"], "mesh.volume_mm3", minimum=0.0)
        number(mesh["surface_area_mm2"], "mesh.surface_area_mm2", minimum=0.0)

    output = report["output"]
    if output is not None:
        _string(output, "output")
    if field_only:
        if mesh is not None or output is not None:
            raise ToolError("field_only: mesh и output должны быть null")
    elif mesh is None or output is None:
        raise ToolError("без field_only поля mesh и output обязательны")
    if mesh is not None and field["touches_border"]:
        raise ToolError("mesh присутствует, но field.touches_border равен true")

    timings = _object(report["timings_ms"], "timings_ms", ("field", "mesh", "write", "total"))
    for name in ("field", "mesh", "write", "total"):
        number(timings[name], f"timings_ms.{name}", minimum=0.0)
    if field_only and (timings["mesh"] != 0.0 or timings["write"] != 0.0):
        raise ToolError("field_only: timings_ms.mesh и timings_ms.write должны быть нулями")
    return text


def check_options(arguments: dict[str, Any]) -> list[str]:
    args: list[str] = []
    if "min_wall" in arguments:
        args += ["--min-wall", str(number(arguments["min_wall"], "min_wall", minimum=0.0, maximum=1e4))]
    if "thin_sample_ratio" in arguments:
        args += [
            "--thin-sample-ratio",
            str(number(arguments["thin_sample_ratio"], "thin_sample_ratio", 0.0, 1.0)),
        ]
    if "bed" in arguments:
        bed = arguments["bed"]
        if not isinstance(bed, str):
            raise ToolError(f"bed должен быть строкой, получено {bed!r}")
        args += ["--bed", bed]
    if "overhang" in arguments:
        args += ["--overhang", str(number(arguments["overhang"], "overhang", 0.0, 90.0))]
    if "samples" in arguments:
        args += ["--samples", str(integer(arguments["samples"], "samples", 1, 16))]
    if "scale" in arguments:
        args += ["--scale", str(number(arguments["scale"], "scale", minimum=1e-9))]
    if "top" in arguments:
        args += ["--top", str(integer(arguments["top"], "top", 1, 24))]
    if "no_orientation" in arguments:
        if flag(arguments["no_orientation"], "no_orientation"):
            args.append("--no-orientation")
    if "profile" in arguments:
        profile = arguments["profile"]
        if not isinstance(profile, str) or not profile:
            raise ToolError("profile должен быть непустой строкой")
        args += ["--profile", require_file(profile, "профиль проверки")]
    return args


def run_engine(
    args: list[str],
    *,
    json_stdout: bool,
    ok_codes: tuple[int, ...] = (0, 3),
) -> str:
    binary = resolve_binary()
    try:
        proc = subprocess.run(
            [binary, *args],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=timeout(),
            check=False,
        )
    except subprocess.TimeoutExpired:
        raise ToolError(f"geo-engine не ответил за {timeout():.0f} с: {' '.join(args)}") from None
    if proc.returncode not in ok_codes:
        raise ToolError(
            f"geo-engine завершился с кодом {proc.returncode}: {proc.stderr.strip() or proc.stdout.strip()}"
        )
    if json_stdout:
        try:
            json.loads(proc.stdout)
        except json.JSONDecodeError as err:
            raise ToolError(f"geo-engine вернул не JSON: {err}") from None
    return proc.stdout


def _export_finish(arguments: dict[str, Any]) -> list[str]:
    """Общие для paths и plates флаги export-3mf: профиль, масштаб, сварка."""
    args: list[str] = []
    profile = arguments.get("profile")
    if profile is not None:
        if not isinstance(profile, str) or not profile:
            raise ToolError("profile должен быть непустой строкой")
        args += ["--profile", require_file(profile, "профиль")]
    if "scale" in arguments:
        args += ["--scale", str(number(arguments["scale"], "scale", minimum=1e-9))]
    if "weld" in arguments:
        args += ["--weld", str(number(arguments["weld"], "weld", minimum=0.0))]
    return args


def call_tool(name: str, arguments: dict[str, Any]) -> str:
    if name == "geo_check":
        path = require_file(arguments.get("path", ""), "файл модели")
        args = ["check", "--in", path, "--quiet", "--compact", *check_options(arguments)]
        thin_map = arguments.get("thin_map")
        if thin_map is not None:
            if not isinstance(thin_map, str) or not thin_map:
                raise ToolError("thin_map должен быть непустой строкой")
            args += ["--thin-map", str(Path(thin_map).expanduser())]
        return expect_schema(run_engine(args, json_stdout=True), "geo-engine/report/v1")

    if name == "geo_check_batch":
        manifest = require_file(arguments.get("manifest", ""), "манифест")
        out_dir = arguments.get("out_dir")
        if not isinstance(out_dir, str) or not out_dir:
            raise ToolError("out_dir обязателен")
        out_path = Path(out_dir).expanduser()
        args = [
            "check-batch",
            "--in",
            manifest,
            "--out-dir",
            str(out_path),
            "--quiet",
            "--compact",
            *check_options(arguments),
        ]
        # Код 1 — часть моделей не прочиталась, но batch.json уже записан:
        # терять результаты остальных моделей нельзя.
        run_engine(args, json_stdout=False, ok_codes=(0, 1, 3))
        batch_path = out_path / "batch.json"
        if not batch_path.is_file():
            raise ToolError(f"geo-engine не записал {batch_path}")
        try:
            return batch_path.read_text(encoding="utf-8")
        except OSError as err:
            raise ToolError(f"не удалось прочитать {batch_path}: {err}") from None

    if name == "geo_convert":
        path = require_file(arguments.get("path", ""), "файл модели")
        out = arguments.get("out")
        out_dir = arguments.get("out_dir")
        if (out is None) == (out_dir is None):
            raise ToolError("укажите ровно одно: out или out_dir")
        target = out if out is not None else out_dir
        if not isinstance(target, str) or not target:
            raise ToolError("out/out_dir должен быть непустой строкой")
        flag_name = "--out" if out is not None else "--out-dir"
        args = ["convert", "--in", path, flag_name, str(Path(target).expanduser()), "--quiet"]
        if "scale" in arguments:
            args += ["--scale", str(number(arguments["scale"], "scale", minimum=1e-9))]
        if "weld" in arguments:
            args += ["--weld", str(number(arguments["weld"], "weld", minimum=0.0))]
        return run_engine(args, json_stdout=False)

    if name == "geo_export_3mf":
        out = arguments.get("out")
        if not isinstance(out, str) or not out:
            raise ToolError("out обязателен")
        out_path = str(Path(out).expanduser())
        raw_paths = arguments.get("paths")
        raw_plates = arguments.get("plates", None)
        if (raw_paths is None) == (raw_plates is None):
            raise ToolError("укажите ровно одно: paths или plates")
        plate_name = arguments.get("plate_name")
        if plate_name is not None and not isinstance(plate_name, str):
            raise ToolError(f"plate_name должен быть строкой, получено {plate_name!r}")

        jobs_spec: dict[str, Any] | None = None
        args = ["export-3mf"]
        if raw_plates is not None:
            if plate_name:
                raise ToolError("plate_name работает только с paths: имена пластин берутся из plates")
            if not isinstance(raw_plates, list) or not raw_plates:
                raise ToolError("plates должен быть непустым списком")
            plates_out: list[dict[str, Any]] = []
            for plate_index, plate in enumerate(raw_plates, 1):
                if not isinstance(plate, dict):
                    raise ToolError(f"plates[{plate_index - 1}] должен быть объектом")
                objects = plate.get("objects")
                if not isinstance(objects, list) or not objects:
                    raise ToolError(f"пластина {plate_index}: objects должен быть непустым списком")
                objects_out: list[dict[str, Any]] = []
                for object_index, item in enumerate(objects, 1):
                    if not isinstance(item, dict):
                        raise ToolError(
                            f"пластина {plate_index}, объект {object_index}: нужен объект"
                        )
                    path = item.get("path")
                    if not isinstance(path, str) or not path:
                        raise ToolError(
                            f"пластина {plate_index}, объект {object_index}: path обязателен"
                        )
                    spec: dict[str, Any] = {
                        "path": require_file(path, "файл модели"),
                        "extruder": integer(
                            item.get("extruder", 1),
                            f"пластина {plate_index}, объект {object_index}: extruder",
                            1,
                            16,
                        ),
                    }
                    if item.get("name") is not None:
                        if not isinstance(item["name"], str) or not item["name"]:
                            raise ToolError(
                                f"пластина {plate_index}, объект {object_index}: name должен быть непустой строкой"
                            )
                        spec["name"] = item["name"]
                    objects_out.append(spec)
                plate_spec: dict[str, Any] = {"objects": objects_out}
                plate_name_value = plate.get("name")
                if plate_name_value is not None:
                    if not isinstance(plate_name_value, str):
                        raise ToolError(f"пластина {plate_index}: name должен быть строкой")
                    plate_spec["name"] = plate_name_value
                plates_out.append(plate_spec)
            jobs_spec = {"plates": plates_out}
        elif not isinstance(raw_paths, list) or not raw_paths:
            raise ToolError("paths должен быть непустым списком файлов")

        if jobs_spec is not None:
            with tempfile.TemporaryDirectory() as td:
                jobs_path = Path(td) / "jobs.json"
                jobs_path.write_text(
                    json.dumps(jobs_spec, ensure_ascii=False), encoding="utf-8"
                )
                args += ["--jobs", str(jobs_path), "--out", out_path, "--quiet"]
                args += _export_finish(arguments)
                return run_engine(args, json_stdout=False)

        for item in raw_paths:
            if not isinstance(item, str) or not item:
                raise ToolError(f"paths должен содержать строки, получено {item!r}")
            args += ["--in", require_file(item, "файл модели")]
        args += ["--out", out_path, "--quiet"]
        if plate_name:
            args += ["--plate-name", plate_name]
        args += _export_finish(arguments)
        return run_engine(args, json_stdout=False)

    if name == "geo_sdf":
        spec = require_file(arguments.get("spec", ""), "спецификация")
        field_only = flag(arguments.get("field_only", False), "field_only")
        out = arguments.get("out")
        if not field_only and not isinstance(out, str):
            raise ToolError("out обязателен, если не указан field_only")
        args = ["sdf", "--in", spec, "--quiet", "--compact"]
        if isinstance(out, str):
            args += ["--out", str(Path(out).expanduser())]
        if field_only:
            args.append("--field-only")
        if "min_volume" in arguments:
            args += ["--min-volume", str(number(arguments["min_volume"], "min_volume", minimum=0.0))]
        return expect_sdf_report(run_engine(args, json_stdout=True), field_only=field_only)

    if name == "geo_self_test":
        return run_engine(["self-test"], json_stdout=False)

    raise ToolError(f"неизвестный инструмент: {name}")


def handle(message: dict[str, Any]) -> dict[str, Any] | None:
    method = message.get("method")
    request_id = message.get("id")
    params = message.get("params")
    if params is None:
        params = {}
    if not isinstance(params, dict):
        return {
            "error": {
                "code": INVALID_PARAMS,
                "message": f"params должен быть объектом, получено {type(params).__name__}",
            }
        }

    if request_id is None:
        return None  # уведомление — ответа не требует

    if method == "initialize":
        client_version = params.get("protocolVersion")
        # По спецификации отвечаем запрошенной версией, только если она наша.
        version = (
            client_version
            if isinstance(client_version, str) and client_version == PROTOCOL_VERSION
            else PROTOCOL_VERSION
        )
        return {
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": False}},
            "serverInfo": SERVER_INFO,
        }

    if method == "ping":
        return {}

    if method == "tools/list":
        return {"tools": TOOLS}

    if method == "tools/call":
        name = params.get("name")
        arguments = params.get("arguments") or {}
        if not isinstance(name, str) or not isinstance(arguments, dict):
            return {
                "error": {"code": INVALID_PARAMS, "message": "нужны name (строка) и arguments (объект)"}
            }
        try:
            text = call_tool(name, arguments)
            return {"content": [{"type": "text", "text": text}], "isError": False}
        except ToolError as err:
            return {"content": [{"type": "text", "text": str(err)}], "isError": True}
        except Exception as err:  # noqa: BLE001 — клиенту отдаём текст, а не падение сервера
            return {"content": [{"type": "text", "text": f"внутренняя ошибка: {err}"}], "isError": True}

    return {"error": {"code": METHOD_NOT_FOUND, "message": f"метод не поддерживается: {method}"}}


def serve(stream_in: Iterable[str], stream_out: Any) -> None:
    for line in stream_in:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError as err:
            response: dict[str, Any] | None = {
                "jsonrpc": "2.0",
                "id": None,
                "error": {"code": PARSE_ERROR, "message": str(err)},
            }
        else:
            if not isinstance(message, dict):
                response = {
                    "jsonrpc": "2.0",
                    "id": None,
                    "error": {"code": INVALID_PARAMS, "message": "сообщение должно быть объектом"},
                }
            else:
                try:
                    result = handle(message)
                except Exception as err:  # noqa: BLE001 — одно битое сообщение не должно ронять сессию
                    result = {
                        "error": {
                            "code": INTERNAL_ERROR,
                            "message": f"внутренняя ошибка сервера: {err}",
                        }
                    }
                if result is None:
                    response = None
                elif "error" in result:
                    response = {"jsonrpc": "2.0", "id": message.get("id"), "error": result["error"]}
                else:
                    response = {"jsonrpc": "2.0", "id": message.get("id"), "result": result}
        if response is not None:
            stream_out.write(json.dumps(response, ensure_ascii=False) + "\n")
            stream_out.flush()


def main() -> int:
    for stream in (sys.stdin, sys.stdout):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8")
    serve(sys.stdin, sys.stdout)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
