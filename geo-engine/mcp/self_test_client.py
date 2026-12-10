#!/usr/bin/env python3
"""Клиент самопроверки MCP-сервера geo-engine.

Запускает сервер как подпроцесс, проходит initialize → tools/list → tools/call
и печатает результат. Никаких зависимостей, кроме стандартной библиотеки.

    python mcp/self_test_client.py
"""

from __future__ import annotations

import json
import subprocess
import sys
import zipfile
from copy import deepcopy
from pathlib import Path
from unittest.mock import patch

import geo_engine_mcp as mcp_server

SERVER = Path(__file__).resolve().parent / "geo_engine_mcp.py"


class Client:
    def __init__(self) -> None:
        self.proc = subprocess.Popen(
            [sys.executable, str(SERVER)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )
        self.next_id = 0

    def request(self, method: str, params: dict | None = None) -> dict:
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        assert self.proc.stdin and self.proc.stdout
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            stderr = self.proc.stderr.read() if self.proc.stderr else ""
            raise RuntimeError(f"сервер закрыл stdout. stderr: {stderr}")
        return json.loads(line)

    def notify(self, method: str, params: dict | None = None) -> None:
        message = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        assert self.proc.stdin
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()

    def close(self) -> None:
        assert self.proc.stdin
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def main() -> int:
    client = Client()
    failures: list[str] = []
    try:
        init = client.request("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}})
        if init.get("result", {}).get("serverInfo", {}).get("name") != "geo-engine":
            failures.append(f"initialize: {init}")
        client.notify("notifications/initialized")

        tools = client.request("tools/list")["result"]["tools"]
        names = {tool["name"] for tool in tools}
        expected = {
            "geo_check",
            "geo_check_batch",
            "geo_convert",
            "geo_export_3mf",
            "geo_sdf",
            "geo_self_test",
        }
        if names != expected:
            failures.append(f"tools/list: {sorted(names)} вместо {sorted(expected)}")

        self_test = client.request("tools/call", {"name": "geo_self_test", "arguments": {}})
        text = self_test["result"]["content"][0]["text"]
        if self_test["result"]["isError"] or "self-test: OK" not in text:
            failures.append(f"geo_self_test: {text.strip()}")

        check = client.request(
            "tools/call",
            {
                "name": "geo_check",
                "arguments": {
                    "path": str(Path(__file__).resolve().parent.parent / "examples" / "cube.gltf"),
                    "no_orientation": True,
                },
            },
        )
        payload = json.loads(check["result"]["content"][0]["text"])
        if check["result"]["isError"] or payload["schema"] != "geo-engine/report/v1":
            failures.append(f"geo_check: {payload}")
        elif payload["mesh"]["size_mm"] != [10.0, 10.0, 10.0]:
            failures.append(f"geo_check размер: {payload['mesh']['size_mm']}")

        examples = Path(__file__).resolve().parent.parent / "examples"
        out_dir = Path(__file__).resolve().parent.parent / "target" / "mcp-self-test"
        out_dir.mkdir(parents=True, exist_ok=True)

        sdf_spec = examples / "sdf_sphere_cut.json"
        sdf_out = out_dir / "sphere-cut.stl"
        sdf = client.request(
            "tools/call",
            {
                "name": "geo_sdf",
                "arguments": {"spec": str(sdf_spec), "out": str(sdf_out)},
            },
        )
        sdf_payload: dict | None = None
        if sdf["result"]["isError"]:
            failures.append(f"geo_sdf: {sdf['result']['content'][0]['text']}")
        else:
            try:
                sdf_payload = json.loads(sdf["result"]["content"][0]["text"])
            except json.JSONDecodeError as err:
                failures.append(f"geo_sdf: ответ не JSON: {err}")
            else:
                if sdf_payload.get("schema") != "geo-engine/sdf/v1":
                    failures.append(f"geo_sdf: схема {sdf_payload.get('schema')!r}")
                elif not sdf_out.is_file() or sdf_payload["mesh"]["triangles"] <= 0:
                    failures.append(f"geo_sdf: нет STL или непустой сетки: {sdf_payload}")

        if sdf_payload is not None:
            bad_points = deepcopy(sdf_payload)
            bad_points["field"]["points"] += 1
            foreign_schema = deepcopy(sdf_payload)
            foreign_schema["schema"] = "geo-engine/report/v1"
            for label, bad_payload, expected_error in (
                ("field.points", bad_points, "field.points"),
                ("schema", foreign_schema, "ожидалась схема geo-engine/sdf/v1"),
            ):
                with patch.object(
                    mcp_server,
                    "run_engine",
                    return_value=json.dumps(bad_payload, ensure_ascii=False),
                ):
                    rejected = mcp_server.handle(
                        {
                            "jsonrpc": "2.0",
                            "id": "bad-sdf",
                            "method": "tools/call",
                            "params": {
                                "name": "geo_sdf",
                                "arguments": {"spec": str(sdf_spec), "out": str(sdf_out)},
                            },
                        }
                    )
                result = rejected
                error_text = result.get("content", [{}])[0].get("text", "")
                if not result.get("isError") or expected_error not in error_text:
                    failures.append(f"geo_sdf: некорректный ответ ({label}) принят: {rejected}")

        thin_map = out_dir / "thin.json"
        with_map = client.request(
            "tools/call",
            {
                "name": "geo_check",
                "arguments": {
                    "path": str(examples / "cube.gltf"),
                    "no_orientation": True,
                    "thin_map": str(thin_map),
                },
            },
        )
        if with_map["result"]["isError"] or not thin_map.is_file():
            failures.append(f"geo_check thin_map: {with_map['result']['content'][0]['text']}")
        else:
            map_payload = json.loads(thin_map.read_text(encoding="utf-8"))
            body = map_payload["bodies"][0]
            if (
                map_payload["schema"] != "geo-engine/thin-map/v1"
                or body["triangles"] != 12
                or len(body["values_mm"]) != 12
            ):
                failures.append(f"geo_check thin_map: {map_payload}")

        convert = client.request(
            "tools/call",
            {
                "name": "geo_convert",
                "arguments": {
                    "path": str(examples / "touching_cubes.3mf"),
                    "out_dir": str(out_dir),
                },
            },
        )
        text = convert["result"]["content"][0]["text"]
        written = [line.strip() for line in text.splitlines() if line.strip()]
        if (
            convert["result"]["isError"]
            or len(written) != 2
            or not all(Path(p).is_file() for p in written)
        ):
            failures.append(f"geo_convert: {text.strip()}")

        ambiguous = client.request(
            "tools/call",
            {
                "name": "geo_convert",
                "arguments": {
                    "path": str(examples / "unit_cube.3mf"),
                    "out": str(out_dir / "cube.stl"),
                    "out_dir": str(out_dir),
                },
            },
        )
        if not ambiguous["result"]["isError"]:
            failures.append("geo_convert: out и out_dir вместе должны давать isError")

        package = out_dir / "plate.3mf"
        package.unlink(missing_ok=True)
        exported = client.request(
            "tools/call",
            {
                "name": "geo_export_3mf",
                "arguments": {
                    "paths": [
                        str(examples / "unit_cube.3mf"),
                        str(examples / "touching_cubes.3mf"),
                    ],
                    "out": str(package),
                    "plate_name": "MCP",
                },
            },
        )
        if exported["result"]["isError"] or not package.is_file():
            failures.append(f"geo_export_3mf: {exported['result']['content'][0]['text']}")
        else:
            with zipfile.ZipFile(package) as archive:
                names = set(archive.namelist())
                settings = archive.read("Metadata/model_settings.config").decode("utf-8")
            if not {"3D/3dmodel.model", "Metadata/model_settings.config"} <= names:
                failures.append(f"geo_export_3mf: состав пакета {sorted(names)}")
            elif settings.count("<object id=") != 3:
                failures.append(f"geo_export_3mf: объектов {settings.count('<object id=')} вместо 3")

        bad_export = client.request(
            "tools/call",
            {"name": "geo_export_3mf", "arguments": {"paths": [], "out": str(package)}},
        )
        if not bad_export["result"]["isError"]:
            failures.append("geo_export_3mf: пустой paths должен давать isError")

        plates_package = out_dir / "plates.3mf"
        plates_package.unlink(missing_ok=True)
        plates_export = client.request(
            "tools/call",
            {
                "name": "geo_export_3mf",
                "arguments": {
                    "plates": [
                        {
                            "name": "Первая",
                            "objects": [
                                {"path": str(examples / "unit_cube.3mf"), "name": "Куб"},
                                {"path": str(examples / "touching_cubes.3mf"), "extruder": 2},
                            ],
                        },
                        {"objects": [{"path": str(examples / "unit_cube.3mf"), "extruder": 3}]},
                    ],
                    "out": str(plates_package),
                },
            },
        )
        if plates_export["result"]["isError"] or not plates_package.is_file():
            failures.append(f"geo_export_3mf plates: {plates_export['result']['content'][0]['text']}")
        else:
            with zipfile.ZipFile(plates_package) as archive:
                plates_settings = archive.read("Metadata/model_settings.config").decode("utf-8")
            if plates_settings.count("<plate>") != 2:
                failures.append(
                    f"geo_export_3mf plates: пластин {plates_settings.count('<plate>')} вместо 2"
                )
            if plates_settings.count("<object id=") != 4:
                failures.append(
                    f"geo_export_3mf plates: объектов {plates_settings.count('<object id=')} вместо 4"
                )
            if plates_settings.count("<model_instance>") != 4:
                failures.append(
                    "geo_export_3mf plates: instance "
                    f"{plates_settings.count('<model_instance>')} вместо 4"
                )
            for extruder in ("2", "3"):
                needle = f'<metadata key="extruder" value="{extruder}"/>'
                if needle not in plates_settings:
                    failures.append(f"geo_export_3mf plates: нет экструдера {extruder}")

        both_sources = client.request(
            "tools/call",
            {
                "name": "geo_export_3mf",
                "arguments": {"paths": [str(examples / "unit_cube.3mf")], "plates": [],
                              "out": str(package)},
            },
        )
        if not both_sources["result"]["isError"]:
            failures.append("geo_export_3mf: paths и plates вместе должны давать isError")

        missing = client.request(
            "tools/call", {"name": "geo_check", "arguments": {"path": "нет-такого-файла.stl"}}
        )
        if not missing["result"]["isError"]:
            failures.append("отсутствующий файл должен давать isError")

        unknown = client.request("tools/call", {"name": "нет_такого", "arguments": {}})
        if not unknown["result"]["isError"]:
            failures.append("неизвестный инструмент должен давать isError")

        unknown_method = client.request("нет/такого/метода")
        if unknown_method.get("error", {}).get("code") != -32601:
            failures.append(f"method not found: {unknown_method}")
    finally:
        client.close()

    if failures:
        print("САМОПРОВЕРКА MCP: ОШИБКИ")
        for failure in failures:
            print("  -", failure)
        return 1
    print(
        "САМОПРОВЕРКА MCP: OK (initialize, tools/list, geo_self_test, geo_check, "
        "geo_sdf (включая отклонение некорректного ответа), geo_convert, "
        "geo_export_3mf (paths и plates), ошибки)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
