#!/usr/bin/env python3
"""Единая проверка geo-engine: одна команда вместо списка из кодемапа.

    python tools/verify_all.py            # полный прогон
    python tools/verify_all.py --quick    # без release-сборки, реальных 3MF и Blender
    python tools/verify_all.py --coverage # дополнительно покрытие (cargo llvm-cov)

Что делает:
  * запускает fmt, clippy, тесты, release-сборку, self-test, py_compile,
    MCP self-test, сверку с реальными 3MF и headless-тест аддона Blender;
  * пишет машинночитаемый отчёт verify/latest.json и человекочитаемый
    verify/latest.md, а также строку в verify/history.jsonl — по истории
    видно, когда и что сломалось, без чтения диффов;
  * помечает необязательные проверки (Blender, реальные модели, внешние
    инструменты) как skipped, а не как успех.

Внешние инструменты (nextest, deny, audit, llvm-cov) не устанавливаются:
если их нет, соответствующая проверка пропускается с явной пометкой.

Только стандартная библиотека. Код выхода: 0 — всё обязательное прошло.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import locale
import os
import platform
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VERIFY_DIR = ROOT / "verify"
SCHEMA = "geo-engine/verify/v1"
DEFAULT_TIMEOUT = 1800.0


@dataclass
class Check:
    name: str
    cmd: list[str]
    required: bool = True
    timeout: float = DEFAULT_TIMEOUT
    skip_if: str | None = None
    status: str = "pending"
    code: int | None = None
    seconds: float = 0.0
    detail: str = ""
    output_tail: str = ""


def which(tool: str) -> str | None:
    return shutil.which(tool)


def cargo_subcommand(name: str) -> bool:
    proc = subprocess.run(
        ["cargo", name, "--version"], capture_output=True, text=True, check=False
    )
    return proc.returncode == 0


def find_blender() -> str | None:
    env = os.environ.get("GEO_BLENDER")
    if env and Path(env).is_file():
        return env
    found = which("blender")
    if found:
        return found
    patterns = [
        r"C:\Program Files\Blender Foundation\Blender*\blender.exe",
        r"C:\Program Files (x86)\Blender Foundation\Blender*\blender.exe",
        "/usr/bin/blender",
        "/Applications/Blender.app/Contents/MacOS/Blender",
    ]
    for pattern in patterns:
        for candidate in sorted(Path(pattern).parent.glob(Path(pattern).name)):
            if candidate.is_file():
                return str(candidate)
    return None


def version(cmd: list[str]) -> str:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        return "недоступно"
    first = (proc.stdout or proc.stderr).strip().splitlines()
    return first[0].strip() if first else "недоступно"


def git_state() -> dict[str, str]:
    def git(*args: str) -> str:
        try:
            proc = subprocess.run(
                ["git", *args], cwd=ROOT, capture_output=True, text=True, check=False, timeout=60
            )
        except (OSError, subprocess.TimeoutExpired):
            return ""
        return (proc.stdout or "").strip() if proc.returncode == 0 else ""

    if not git("rev-parse", "--is-inside-work-tree"):
        return {"repository": "нет"}
    dirty = git("status", "--porcelain")
    return {
        "repository": "да",
        "commit": git("rev-parse", "--short", "HEAD") or "нет коммитов",
        "branch": git("rev-parse", "--abbrev-ref", "HEAD"),
        "dirty": "да" if dirty else "нет",
        "changed_files": str(len(dirty.splitlines())) if dirty else "0",
    }


def tail(text: str, lines: int = 25) -> str:
    rows = [row for row in text.strip().splitlines() if row.strip()]
    return "\n".join(rows[-lines:])


def decode(raw: bytes) -> str:
    """Вывод инструментов не всегда UTF-8 (Blender на русской Windows пишет в cp1251)."""
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return raw.decode(locale.getpreferredencoding(False), errors="replace")


def run_check(check: Check) -> Check:
    if check.skip_if:
        check.status = "skipped"
        check.detail = check.skip_if
        return check
    started = time.perf_counter()
    try:
        proc = subprocess.run(
            check.cmd,
            cwd=ROOT,
            capture_output=True,
            text=False,
            timeout=check.timeout,
            check=False,
        )
    except subprocess.TimeoutExpired:
        check.status = "failed"
        check.detail = f"не ответил за {check.timeout:g} с"
        check.seconds = time.perf_counter() - started
        return check
    except OSError as err:
        check.status = "failed"
        check.detail = f"не удалось запустить: {err}"
        check.seconds = time.perf_counter() - started
        return check
    check.seconds = time.perf_counter() - started
    check.code = proc.returncode
    combined = f"{decode(proc.stdout or b'')}\n{decode(proc.stderr or b'')}"
    check.output_tail = tail(combined)
    if proc.returncode == 0:
        if "SKIP:" in combined and not check.required:
            check.status = "skipped"
            check.detail = tail(combined, 3)
        else:
            check.status = "ok"
    else:
        check.status = "failed"
        check.detail = f"код {proc.returncode}"
    return check


def python_files() -> list[str]:
    return sorted(
        str(path.relative_to(ROOT)).replace("\\", "/")
        for path in ROOT.rglob("*.py")
        if "target" not in path.parts and "__pycache__" not in path.parts
    )


def build_checks(args: argparse.Namespace) -> list[Check]:
    checks: list[Check] = []
    py = sys.executable

    checks.append(Check("cargo fmt", ["cargo", "fmt", "--all", "--", "--check"]))
    checks.append(
        Check("cargo clippy", ["cargo", "clippy", "--all-targets", "--locked", "--", "-D", "warnings"])
    )
    if cargo_subcommand("nextest"):
        checks.append(Check("cargo nextest", ["cargo", "nextest", "run", "--locked"]))
    else:
        checks.append(
            Check(
                "cargo test",
                ["cargo", "test", "--locked"],
                skip_if=None,
            )
        )
        checks[-1].detail = "nextest не установлен — используется cargo test"

    if not args.quick:
        checks.append(Check("cargo build --release", ["cargo", "build", "--release", "--locked"]))

    release = ROOT / "target" / "release" / ("geo-engine.exe" if os.name == "nt" else "geo-engine")
    debug = ROOT / "target" / "debug" / ("geo-engine.exe" if os.name == "nt" else "geo-engine")
    engine = release if release.is_file() else debug
    if engine.is_file():
        checks.append(Check("geo-engine self-test", [str(engine), "self-test"]))
    else:
        checks.append(Check("geo-engine self-test", [], skip_if="бинарник не собран"))

    files = python_files()
    checks.append(Check("python -m py_compile", [py, "-m", "py_compile", *files]))
    checks.append(Check("python unittest", [
        py, "-m", "unittest", "discover", "-s", str(ROOT / "python"),
        "-p", "test_*.py", "-v",
    ]))
    checks.append(Check("MCP self-test", [py, str(ROOT / "mcp" / "self_test_client.py")]))

    if args.quick:
        checks.append(Check("реальные 3MF", [], required=False, skip_if="--quick"))
    else:
        checks.append(
            Check(
                "реальные 3MF",
                [py, str(ROOT / "tools" / "verify_real_3mf.py"), "--exe", str(engine)],
                required=False,
                timeout=3600.0,
            )
        )

    blender = find_blender()
    if args.quick:
        checks.append(Check("Blender headless", [], required=False, skip_if="--quick"))
    elif blender is None:
        checks.append(
            Check(
                "Blender headless",
                [],
                required=False,
                skip_if="blender не найден (задайте GEO_BLENDER или положите в PATH)",
            )
        )
    else:
        checks.append(
            Check(
                "Blender headless",
                [
                    blender,
                    "-b",
                    "--factory-startup",
                    "--python-exit-code",
                    "2",
                    "--python",
                    str(ROOT / "blender" / "test_addon_headless.py"),
                ],
                required=False,
            )
        )

    # внешние инструменты: только если уже установлены
    if cargo_subcommand("deny"):
        checks.append(Check("cargo deny", ["cargo", "deny", "check"], required=False))
    else:
        checks.append(Check("cargo deny", [], required=False, skip_if="cargo-deny не установлен"))
    if cargo_subcommand("audit"):
        checks.append(Check("cargo audit", ["cargo", "audit", "--deny", "warnings"], required=False))
    else:
        checks.append(Check("cargo audit", [], required=False, skip_if="cargo-audit не установлен"))
    if args.coverage:
        if cargo_subcommand("llvm-cov"):
            checks.append(
                Check(
                    "cargo llvm-cov",
                    ["cargo", "llvm-cov", "--locked", "--summary-only"],
                    required=False,
                    timeout=3600.0,
                )
            )
        else:
            checks.append(
                Check("cargo llvm-cov", [], required=False, skip_if="cargo-llvm-cov не установлен")
            )
    return checks


def render_markdown(report: dict) -> str:
    lines = [
        "# Отчёт проверки geo-engine",
        "",
        f"- Сгенерирован: {report['generated_at']}",
        f"- Итог: {'ПРОШЛО' if report['summary']['failed'] == 0 else 'ЕСТЬ ОШИБКИ'} "
        f"(ok {report['summary']['ok']}, failed {report['summary']['failed']}, "
        f"skipped {report['summary']['skipped']})",
        f"- Git: {report['git'].get('repository')}, коммит {report['git'].get('commit', '-')}, "
        f"изменённых файлов {report['git'].get('changed_files', '-')}",
        "",
        "| Проверка | Статус | Код | Время, с | Примечание |",
        "| --- | --- | --- | --- | --- |",
    ]
    for check in report["checks"]:
        note = check["detail"].replace("|", "/").replace("\n", " ")[:160]
        lines.append(
            f"| {check['name']} | {check['status']} | "
            f"{'' if check['code'] is None else check['code']} | "
            f"{check['seconds']:.1f} | {note} |"
        )
    failed = [c for c in report["checks"] if c["status"] == "failed"]
    if failed:
        lines += ["", "## Упавшие проверки", ""]
        for check in failed:
            lines += [f"### {check['name']}", "", "```", check["output_tail"], "```", ""]
    lines += ["", "## Версии инструментов", ""]
    for key, value in report["tool_versions"].items():
        lines.append(f"- {key}: {value}")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description="Единая проверка geo-engine")
    parser.add_argument("--quick", action="store_true", help="без release, реальных 3MF и Blender")
    parser.add_argument("--coverage", action="store_true", help="добавить cargo llvm-cov")
    parser.add_argument("--json", action="store_true", help="печатать только JSON-отчёт")
    args = parser.parse_args()

    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")

    started = time.perf_counter()
    checks = [run_check(check) for check in build_checks(args)]
    total = time.perf_counter() - started

    summary = {
        "ok": sum(1 for c in checks if c.status == "ok"),
        "failed": sum(1 for c in checks if c.status == "failed"),
        "skipped": sum(1 for c in checks if c.status == "skipped"),
        "seconds": round(total, 2),
    }
    report = {
        "schema": SCHEMA,
        "generated_at": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "host": {"platform": platform.platform(), "python": platform.python_version()},
        "git": git_state(),
        "tool_versions": {
            "cargo": version(["cargo", "--version"]),
            "rustc": version(["rustc", "--version"]),
            "python": version([sys.executable, "--version"]),
            "git": version(["git", "--version"]),
            "nextest": version(["cargo", "nextest", "--version"]),
            "deny": version(["cargo", "deny", "--version"]),
            "audit": version(["cargo", "audit", "--version"]),
            "llvm-cov": version(["cargo", "llvm-cov", "--version"]),
            "blender": version([find_blender(), "--version"]) if find_blender() else "не найден",
        },
        "summary": summary,
        "checks": [
            {
                "name": c.name,
                "status": c.status,
                "required": c.required,
                "code": c.code,
                "seconds": round(c.seconds, 2),
                "detail": c.detail,
                "output_tail": c.output_tail,
            }
            for c in checks
        ],
    }

    VERIFY_DIR.mkdir(parents=True, exist_ok=True)
    (VERIFY_DIR / "latest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    (VERIFY_DIR / "latest.md").write_text(render_markdown(report), encoding="utf-8")
    history = {
        "generated_at": report["generated_at"],
        "git": report["git"],
        "summary": summary,
        "failed": [c.name for c in checks if c.status == "failed"],
    }
    with (VERIFY_DIR / "history.jsonl").open("a", encoding="utf-8") as f:
        f.write(json.dumps(history, ensure_ascii=False) + "\n")

    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        for c in checks:
            mark = {"ok": "OK  ", "failed": "FAIL", "skipped": "SKIP"}[c.status]
            note = f" — {c.detail}" if c.detail else ""
            print(f"{mark} {c.name:24} {c.seconds:7.1f} с{note}")
            if c.status == "failed" and c.output_tail:
                print("      " + c.output_tail.replace("\n", "\n      "))
        print(
            f"\nИтог: ok {summary['ok']}, failed {summary['failed']}, skipped {summary['skipped']} "
            f"за {summary['seconds']} с → {VERIFY_DIR / 'latest.md'}"
        )

    return 1 if any(c.status == "failed" and c.required for c in checks) else 0


if __name__ == "__main__":
    raise SystemExit(main())
