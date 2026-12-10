"""Python-клиент к geo-engine.

Тонкая обёртка над CLI: запускает бинарник, парсит JSON, проверяет схему.
Никаких зависимостей, кроме стандартной библиотеки.

    from geo_client import GeoEngine
    eng = GeoEngine("./target/release/geo-engine")
    rep = eng.check("model.stl", min_wall=0.8, bed=(256, 256, 250))
    if not rep["printability"]["ok"]:
        for issue in rep["printability"]["issues"]:
            print(issue["severity"], issue["code"], issue["message"])
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable, Sequence

SCHEMA = "geo-engine/report/v1"
BATCH_SCHEMA = "geo-engine/batch/v1"


class GeoError(RuntimeError):
    pass


@dataclass
class GeoEngine:
    exe: str | Path = "geo-engine"
    timeout: float = 300.0

    def __post_init__(self) -> None:
        p = Path(self.exe)
        if p.is_file():
            self.exe = str(p)
            return
        found = shutil.which(str(self.exe))
        if not found:
            raise GeoError(
                f"не найден бинарник {self.exe!r}. "
                "Соберите: cargo build --release (см. README)"
            )
        self.exe = found

    # ---------- низкий уровень ----------

    def run(self, args: Sequence[str]) -> subprocess.CompletedProcess:
        try:
            return subprocess.run(
                [self.exe, *args],
                capture_output=True,
                text=True,
                # Ядро пишет UTF-8, а локаль Windows (cp1251) его искажает:
                # пути с кириллицей перестают существовать, сообщения — кракозябры.
                encoding="utf-8",
                errors="replace",
                timeout=self.timeout,
                check=False,
            )
        except subprocess.TimeoutExpired as err:
            raise GeoError(f"geo-engine не ответил за {self.timeout:g} с: {err.cmd}") from err
        except OSError as err:
            raise GeoError(f"не удалось запустить {self.exe}: {err}") from err

    def check(
        self,
        path: str | Path,
        *,
        min_wall: float | None = None,
        bed: tuple[float, float, float] | None = None,
        overhang: float | None = None,
        samples: int | None = None,
        scale: float | None = None,
        thin_sample_ratio: float | None = None,
        weld: float | None = None,
        top: int | None = None,
        orientation: bool | None = None,
        out: str | Path | None = None,
        thin_map: str | Path | None = None,
        profile: str | Path | None = None,
        fail_on_error: bool = False,
    ) -> dict[str, Any]:
        """Полный отчёт. Возвращает разобранный JSON.

        Не заданные явно параметры берутся из профиля (`profile`), а без него —
        из значений по умолчанию самого ядра.
        """
        path = Path(path)
        if not path.is_file():
            raise GeoError(f"нет файла: {path}")

        with tempfile.TemporaryDirectory() as td:
            outp = Path(out) if out else Path(td) / "report.json"
            args = [
                "check",
                "--in", str(path),
                "--out", str(outp),
                "--quiet",
                "--compact",
                *self._check_flags(
                    min_wall=min_wall,
                    bed=bed,
                    overhang=overhang,
                    samples=samples,
                    scale=scale,
                    thin_sample_ratio=thin_sample_ratio,
                    weld=weld,
                    top=top,
                    orientation=orientation,
                ),
            ]
            if thin_map is not None:
                args += ["--thin-map", str(thin_map)]
            if profile is not None:
                args += ["--profile", str(profile)]
            if fail_on_error:
                args.append("--fail-on-error")

            proc = self.run(args)
            if proc.returncode != 0 and not (fail_on_error and proc.returncode == 3):
                raise GeoError(f"geo-engine вернул {proc.returncode}: {proc.stderr.strip()}")
            data = json.loads(outp.read_text(encoding="utf-8"))

        if data.get("schema") != SCHEMA:
            raise GeoError(f"несовместимая схема отчёта: {data.get('schema')!r} != {SCHEMA!r}")
        return data

    @staticmethod
    def _check_flags(
        *,
        min_wall: float | None,
        bed: tuple[float, float, float] | None,
        overhang: float | None,
        samples: int | None,
        scale: float | None,
        thin_sample_ratio: float | None,
        weld: float | None,
        top: int | None,
        orientation: bool | None,
    ) -> list[str]:
        """Флаги только для явно заданных параметров: остальное берёт профиль."""
        args: list[str] = []
        if min_wall is not None:
            args += ["--min-wall", str(min_wall)]
        if bed is not None:
            args += ["--bed", "x".join(f"{v:g}" for v in bed)]
        if overhang is not None:
            args += ["--overhang", str(overhang)]
        if samples is not None:
            args += ["--samples", str(samples)]
        if scale is not None:
            args += ["--scale", str(scale)]
        if thin_sample_ratio is not None:
            args += ["--thin-sample-ratio", str(thin_sample_ratio)]
        if weld is not None:
            args += ["--weld", str(weld)]
        if top is not None:
            args += ["--top", str(top)]
        if orientation is False:
            args.append("--no-orientation")
        return args

    def check_batch(
        self,
        manifest: str | Path,
        out_dir: str | Path,
        *,
        min_wall: float | None = None,
        bed: tuple[float, float, float] | None = None,
        overhang: float | None = None,
        samples: int | None = None,
        scale: float | None = None,
        thin_sample_ratio: float | None = None,
        weld: float | None = None,
        top: int | None = None,
        orientation: bool | None = None,
        profile: str | Path | None = None,
        fail_on_error: bool = False,
    ) -> dict[str, Any]:
        """Пакетный отчёт; ошибки отдельных моделей остаются в manifest."""
        manifest = Path(manifest)
        out_dir = Path(out_dir)
        if not manifest.is_file():
            raise GeoError(f"нет манифеста: {manifest}")
        args = [
            "check-batch",
            "--in", str(manifest),
            "--out-dir", str(out_dir),
            "--quiet",
            "--compact",
            *self._check_flags(
                min_wall=min_wall,
                bed=bed,
                overhang=overhang,
                samples=samples,
                scale=scale,
                thin_sample_ratio=thin_sample_ratio,
                weld=weld,
                top=top,
                orientation=orientation,
            ),
        ]
        if profile is not None:
            args += ["--profile", str(profile)]
        if fail_on_error:
            args.append("--fail-on-error")
        proc = self.run(args)
        if proc.returncode != 0 and not (
            proc.returncode == 1 or (fail_on_error and proc.returncode == 3)
        ):
            raise GeoError(f"geo-engine вернул {proc.returncode}: {proc.stderr.strip()}")
        batch_path = out_dir / "batch.json"
        if not batch_path.is_file():
            raise GeoError(f"geo-engine не создал {batch_path}: {proc.stderr.strip()}")
        data = json.loads(batch_path.read_text(encoding="utf-8"))
        if data.get("schema") != BATCH_SCHEMA:
            raise GeoError(
                f"несовместимая схема пакета: {data.get('schema')!r} != {BATCH_SCHEMA!r}"
            )
        return data

    def convert(
        self,
        path: str | Path,
        *,
        out: str | Path | None = None,
        out_dir: str | Path | None = None,
        scale: float = 1.0,
        weld: float | None = None,
    ) -> list[Path]:
        """STL/OBJ/3MF/GLB/glTF → бинарный STL в мм. Возвращает записанные файлы.

        Ровно одно из `out` (один STL со всеми телами) и `out_dir`
        (по одному STL на тело, тела не смешиваются).
        """
        path = Path(path)
        if not path.is_file():
            raise GeoError(f"нет файла: {path}")
        if (out is None) == (out_dir is None):
            raise GeoError("укажите ровно одно: out или out_dir")

        args = ["convert", "--in", str(path)]
        if out is not None:
            args += ["--out", str(out)]
        else:
            args += ["--out-dir", str(out_dir)]
        args += ["--scale", str(scale), "--quiet"]
        if weld is not None:
            args += ["--weld", str(weld)]

        proc = self.run(args)
        if proc.returncode != 0:
            raise GeoError(f"geo-engine вернул {proc.returncode}: {proc.stderr.strip()}")
        written = [Path(line.strip()) for line in proc.stdout.splitlines() if line.strip()]
        if not written:
            raise GeoError("geo-engine не записал ни одного файла")
        missing = [p for p in written if not p.is_file()]
        if missing:
            raise GeoError(f"geo-engine отчитался о файлах, которых нет: {missing}")
        return written

    def export_3mf(
        self,
        paths: str | Path | Sequence[str | Path] | None = None,
        *,
        out: str | Path,
        plates: Sequence[dict[str, Any]] | None = None,
        plate_name: str = "",
        profile: str | Path | None = None,
        scale: float = 1.0,
        weld: float | None = None,
    ) -> Path:
        """Собрать 3MF-пакет для Bambu Studio: геометрия в мм + метаданные пластин.

        `paths` — один файл или список; каждое тело становится объектом одной пластины.
        `plates` — несколько пластин: [{"name": ..., "objects": [{"path": ...,
        "name": ..., "extruder": 1}]}]; ровно одно из `paths` и `plates`.
        `profile` — готовый JSON `Metadata/project_settings.config` из Bambu Studio;
        встраивается без изменений, своих настроек печати клиент не придумывает.
        """
        if (paths is None) == (plates is None):
            raise GeoError("укажите ровно одно: paths или plates")
        if plates is not None and plate_name:
            raise GeoError("plate_name работает только с paths: имена пластин берутся из plates")
        if profile is not None:
            profile = Path(profile)
            if not profile.is_file():
                raise GeoError(f"нет профиля: {profile}")
        out = Path(out)

        jobs: dict[str, Any] | None = None
        files: list[Path] = []
        if plates is not None:
            if not plates:
                raise GeoError("plates пуст")
            spec_plates: list[dict[str, Any]] = []
            for plate_index, plate in enumerate(plates, 1):
                objects = plate.get("objects") if isinstance(plate, dict) else None
                if not objects:
                    raise GeoError(f"пластина {plate_index}: нет объектов")
                spec_objects: list[dict[str, Any]] = []
                for item in objects:
                    path = Path(str(item.get("path", "")))
                    if not path.is_file():
                        raise GeoError(f"нет файла: {path}")
                    raw_extruder = item.get("extruder", 1)
                try:
                    extruder = int(raw_extruder)
                except (TypeError, ValueError) as err:
                    raise GeoError(
                        f"пластина {plate_index}: экструдер должен быть целым числом, "
                        f"получено {raw_extruder!r}"
                    ) from err
                    if not 1 <= extruder <= 16:
                        raise GeoError(
                            f"пластина {plate_index}: экструдер {extruder} вне диапазона 1..=16"
                        )
                    spec_object: dict[str, Any] = {
                        "path": str(path.resolve()),
                        "extruder": extruder,
                    }
                    if item.get("name"):
                        spec_object["name"] = str(item["name"])
                    spec_objects.append(spec_object)
                spec_plate: dict[str, Any] = {"objects": spec_objects}
                if plate.get("name") is not None:
                    spec_plate["name"] = str(plate["name"])
                spec_plates.append(spec_plate)
            jobs = {"plates": spec_plates}
        else:
            files = [paths] if isinstance(paths, (str, Path)) else list(paths)
            if not files:
                raise GeoError("укажите хотя бы один входной файл")
            resolved: list[Path] = []
            for item in files:
                path = Path(item)
                if not path.is_file():
                    raise GeoError(f"нет файла: {path}")
                resolved.append(path)
            files = resolved

        with tempfile.TemporaryDirectory() as td:
            args = ["export-3mf"]
            if jobs is not None:
                jobs_path = Path(td) / "jobs.json"
                jobs_path.write_text(
                    json.dumps(jobs, ensure_ascii=False), encoding="utf-8"
                )
                args += ["--jobs", str(jobs_path)]
            else:
                for path in files:
                    args += ["--in", str(path)]
            args += ["--out", str(out), "--scale", str(scale), "--quiet"]
            if plate_name:
                args += ["--plate-name", plate_name]
            if profile is not None:
                args += ["--profile", str(profile)]
            if weld is not None:
                args += ["--weld", str(weld)]

            proc = self.run(args)

        if proc.returncode != 0:
            raise GeoError(f"geo-engine вернул {proc.returncode}: {proc.stderr.strip()}")
        if not out.is_file():
            raise GeoError(f"geo-engine не записал {out}: {proc.stderr.strip()}")
        return out

    def self_test(self) -> str:
        proc = self.run(["self-test"])
        if proc.returncode != 0:
            raise GeoError(proc.stderr.strip())
        return proc.stdout

    # ---------- удобные обёртки ----------

    @staticmethod
    def is_printable(rep: dict[str, Any]) -> bool:
        return bool(rep["printability"]["ok"])

    @staticmethod
    def errors(rep: dict[str, Any]) -> list[dict[str, Any]]:
        return [i for i in rep["printability"]["issues"] if i["severity"] == "error"]

    @staticmethod
    def codes(rep: dict[str, Any]) -> set[str]:
        return {i["code"] for i in rep["printability"]["issues"]}

    @staticmethod
    def assert_printable(rep: dict[str, Any], allow: Iterable[str] = ()) -> None:
        """Бросает GeoError, если есть ошибки, кроме разрешённых кодов."""
        allow = set(allow)
        bad = [i for i in rep["printability"]["issues"]
               if i["severity"] == "error" and i["code"] not in allow]
        if bad:
            msg = "; ".join(f"{i['code']}: {i['message']}" for i in bad)
            raise GeoError(msg)

    @staticmethod
    def summary(rep: dict[str, Any]) -> str:
        m, t, p = rep["mesh"], rep["topology"], rep["printability"]
        lines = [
            f"{rep['input']['path']}: {m['triangles']} тр., "
            f"{m['size_mm'][0]:.1f}x{m['size_mm'][1]:.1f}x{m['size_mm'][2]:.1f} мм, "
            f"объём {m['volume_mm3']:.1f} мм³",
            f"топология: {'замкнут' if t['closed'] else 'ОТКРЫТ'}, "
            f"оболочек {t['shells']}, non-manifold {t['non_manifold_edges']}",
        ]
        if rep["thickness"].get("min_mm") is not None:
            lines.append(
                f"толщина: min {rep['thickness']['min_mm']:.2f} мм, "
                f"медиана {rep['thickness']['median_mm']:.2f} мм"
            )
        lines.append(
            f"вердикт: {'OK' if p['ok'] else 'НЕ ГОТОВО'} "
            f"({p['errors']} ошибок, {p['warnings']} предупреждений)"
        )
        for i in p["issues"]:
            lines.append(f"  [{i['severity']}] {i['code']}: {i['message']}")
        return "\n".join(lines)


# ---------- сравнение с эталоном (для golden-тестов) ----------

def compare_with_trimesh(path: str | Path, rep: dict[str, Any],
                         tol: float = 1e-3) -> dict[str, float]:
    """Сверяет объём/площадь/габарит с trimesh. Возвращает относительные расхождения.

    Используется как golden-тест при миграции: расхождение > tol — сигнал.
    Габарит — размеры bounding box по осям X/Y/Z; tol задаётся относительно.
    """
    try:
        import trimesh  # type: ignore
    except ImportError as e:  # pragma: no cover
        raise GeoError("нужен trimesh: pip install trimesh") from e

    tm = trimesh.load(str(path), force="mesh")
    ref_vol = abs(float(tm.volume))
    ref_area = float(tm.area)
    ref_size = [float(v) for v in tm.extents]
    got_vol = float(rep["mesh"]["volume_mm3"])
    got_area = float(rep["mesh"]["surface_area_mm2"])
    got_size = [float(v) for v in rep["mesh"]["size_mm"]]
    if len(ref_size) != 3 or len(got_size) != 3:
        raise GeoError(f"некорректный габарит: trimesh={ref_size}, ours={got_size}")
    rel = lambda a, b: abs(a - b) / max(abs(b), 1e-12)
    d = {
        "volume_rel": rel(got_vol, ref_vol),
        "area_rel": rel(got_area, ref_area),
        # Максимум по осям: ошибка масштаба любой стороны должна быть видна.
        "bbox_rel": max(rel(got, ref) for got, ref in zip(got_size, ref_size)),
        "volume_ref": ref_vol,
        "volume_ours": got_vol,
        "area_ref": ref_area,
        "area_ours": got_area,
    }
    if d["volume_rel"] > tol or d["area_rel"] > tol or d["bbox_rel"] > tol:
        raise GeoError(f"расхождение с trimesh больше допуска: {d}")
    return d


if __name__ == "__main__":
    import argparse

    ap = argparse.ArgumentParser(description="Проверка 3D-модели через geo-engine")
    ap.add_argument("file")
    ap.add_argument("--exe", default=os.environ.get("GEO_ENGINE", "geo-engine"))
    ap.add_argument("--min-wall", type=float, default=0.8)
    ap.add_argument("--bed", default="256x256x250")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()

    bx = tuple(float(v) for v in a.bed.replace(",", "x").split("x"))
    eng = GeoEngine(a.exe)
    r = eng.check(a.file, min_wall=a.min_wall, bed=bx)  # type: ignore[arg-type]
    print(json.dumps(r, ensure_ascii=False, indent=2) if a.json else GeoEngine.summary(r))
    raise SystemExit(0 if GeoEngine.is_printable(r) else 1)
