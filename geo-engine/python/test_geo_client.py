"""Тесты golden-сравнения с trimesh без установки самого trimesh."""

from __future__ import annotations

import sys
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

from geo_client import GeoError, compare_with_trimesh


class CompareWithTrimeshTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tm = SimpleNamespace(volume=1000.0, area=600.0, extents=(10.0, 10.0, 10.0))
        self.trimesh = SimpleNamespace(load=Mock(return_value=self.tm))
        self.modules = patch.dict(sys.modules, {"trimesh": self.trimesh})
        self.modules.start()
        self.addCleanup(self.modules.stop)
        self.rep = {
            "mesh": {
                "volume_mm3": 1000.0,
                "surface_area_mm2": 600.0,
                "size_mm": [10.0, 10.0, 10.0],
            }
        }

    def test_scale_error_is_detected_even_when_volume_and_area_match(self) -> None:
        self.rep["mesh"]["size_mm"] = [20.0, 20.0, 20.0]

        with self.assertRaisesRegex(GeoError, "bbox_rel") as caught:
            compare_with_trimesh("model.stl", self.rep)

        self.assertIn("'bbox_rel': 1.0", caught.exception.args[0])
        self.trimesh.load.assert_called_once_with("model.stl", force="mesh")

    def test_single_axis_extent_error_is_detected(self) -> None:
        self.rep["mesh"]["size_mm"] = [10.0, 10.5, 10.0]

        with self.assertRaisesRegex(GeoError, "bbox_rel"):
            compare_with_trimesh("model.stl", self.rep, tol=1e-3)

    def test_f32_rounding_within_tolerance_is_accepted(self) -> None:
        self.rep["mesh"]["size_mm"] = [10.000001, 9.999999, 10.0000005]

        result = compare_with_trimesh("model.stl", self.rep)

        self.assertLess(result["bbox_rel"], 1e-3)
        self.assertEqual(result["volume_rel"], 0.0)
        self.assertEqual(result["area_rel"], 0.0)

    def test_missing_trimesh_still_raises_optional_dependency_error(self) -> None:
        with patch.dict(sys.modules, {"trimesh": None}):
            with self.assertRaisesRegex(GeoError, "нужен trimesh"):
                compare_with_trimesh("model.stl", self.rep)


if __name__ == "__main__":
    unittest.main()
