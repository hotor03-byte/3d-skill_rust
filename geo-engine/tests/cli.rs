use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("geo-engine-test-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_geo-engine"))
        .args(args)
        .output()
        .unwrap()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join(name)
}

#[test]
fn check_3mf_emits_millimetre_report() {
    let output = run(&[
        "check",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema"], "geo-engine/report/v1");
    assert_eq!(report["tool_version"], "0.11.0");
    assert_eq!(report["input"]["format"], "3mf");
    assert_eq!(report["input"]["source_units"], "centimeter");
    assert_eq!(report["input"]["unit_scale_to_mm"], 10.0);
    assert_eq!(
        report["mesh"]["size_mm"],
        serde_json::json!([10.0, 10.0, 10.0])
    );
    assert_eq!(report["printability"]["ok"], true);
}

#[test]
fn check_external_3mf_part_emits_report() {
    let output = run(&[
        "check",
        "--in",
        fixture("external_cube.3mf").to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["mesh"]["triangles"], 12);
    assert_eq!(
        report["mesh"]["size_mm"],
        serde_json::json!([10.0, 10.0, 10.0])
    );
}

#[test]
fn touching_3mf_bodies_remain_topologically_separate() {
    let output = run(&[
        "check",
        "--in",
        fixture("touching_cubes.3mf").to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["mesh"]["bodies"], 2);
    assert_eq!(report["mesh"]["triangles"], 24);
    assert!((report["mesh"]["volume_mm3"].as_f64().unwrap() - 2000.0).abs() < 1e-6);
    assert_eq!(report["topology"]["closed"], true);
    assert_eq!(report["topology"]["non_manifold_edges"], 0);
    assert_eq!(report["topology"]["shells"], 2);
    assert!(report["thickness"]["min_mm"].as_f64().unwrap() > 9.5);
}

#[test]
fn sparse_thin_wall_is_error_by_default() {
    let output = run(&[
        "check",
        "--in",
        fixture("sparse_thin_wall.stl").to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["printability"]["ok"], false);
    assert!(
        report["printability"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "THIN_WALL" && i["severity"] == "error")
    );
}

#[test]
fn sparse_thin_wall_below_ratio_becomes_warning() {
    let output = run(&[
        "check",
        "--in",
        fixture("sparse_thin_wall.stl").to_str().unwrap(),
        "--no-orientation",
        "--thin-sample-ratio",
        "0.001",
        "--quiet",
        "--compact",
    ]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["printability"]["ok"], true);
    assert!(
        report["printability"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "THIN_WALL_SUSPECT" && i["severity"] == "warning")
    );
    assert!(
        !report["printability"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "THIN_WALL")
    );
}

#[test]
fn thin_sample_ratio_is_validated() {
    let output = run(&[
        "check",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--thin-sample-ratio",
        "1.01",
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--thin-sample-ratio"));
}

#[test]
fn strict_mode_returns_three_but_still_emits_report() {
    let output = run(&[
        "check",
        "--in",
        fixture("thin_shell.stl").to_str().unwrap(),
        "--quiet",
        "--compact",
        "--fail-on-error",
    ]);
    assert_eq!(output.status.code(), Some(3));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["printability"]["ok"], false);
    assert!(
        report["printability"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "THIN_WALL")
    );
}

#[test]
fn default_mode_separates_analysis_from_printability_exit() {
    let output = run(&[
        "check",
        "--in",
        fixture("thin_shell.stl").to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["printability"]["ok"], false);
}

#[test]
fn invalid_bed_is_a_cli_error() {
    let output = run(&[
        "check",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--bed",
        "256xNaNx250",
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--bed"));
}

#[test]
fn non_finite_obj_is_rejected_without_panic() {
    let dir = TempDir::new();
    let model = dir.0.join("nan.obj");
    std::fs::write(&model, "v NaN 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
    let output = run(&["check", "--in", model.to_str().unwrap(), "--quiet"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("NaN/Infinity"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn batch_continues_after_processing_error() {
    let dir = TempDir::new();
    let manifest = dir.0.join("models.json");
    let good = fixture("unit_cube.3mf");
    std::fs::write(
        &manifest,
        serde_json::json!({
            "models": [good.to_str().unwrap(), "missing.stl"]
        })
        .to_string(),
    )
    .unwrap();
    let out_dir = dir.0.join("reports");
    let output = run(&[
        "check-batch",
        "--in",
        manifest.to_str().unwrap(),
        "--out-dir",
        out_dir.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let batch: Value =
        serde_json::from_slice(&std::fs::read(out_dir.join("batch.json")).unwrap()).unwrap();
    assert_eq!(batch["schema"], "geo-engine/batch/v1");
    assert_eq!(batch["summary"]["total"], 2);
    assert_eq!(batch["summary"]["analyzed"], 1);
    assert_eq!(batch["summary"]["failed"], 1);
    assert_eq!(batch["models"][0]["status"], "ok");
    assert_eq!(batch["models"][0]["report"]["mesh"]["triangles"], 12);
    assert_eq!(batch["models"][1]["status"], "error");
    assert!(batch["models"][1]["error"].is_string());
    assert!(out_dir.join("report-0.json").is_file());
    assert!(!out_dir.join("report-1.json").exists());
}

#[test]
fn batch_strict_mode_returns_three_for_printability_errors() {
    let dir = TempDir::new();
    let manifest = dir.0.join("models.json");
    std::fs::write(
        &manifest,
        serde_json::json!({
            "models": [fixture("thin_shell.stl").to_str().unwrap()]
        })
        .to_string(),
    )
    .unwrap();
    let out_dir = dir.0.join("reports");
    let output = run(&[
        "check-batch",
        "--in",
        manifest.to_str().unwrap(),
        "--out-dir",
        out_dir.to_str().unwrap(),
        "--no-orientation",
        "--fail-on-error",
        "--quiet",
        "--compact",
    ]);
    assert_eq!(output.status.code(), Some(3));
    let batch: Value =
        serde_json::from_slice(&std::fs::read(out_dir.join("batch.json")).unwrap()).unwrap();
    assert_eq!(batch["summary"]["failed"], 0);
    assert_eq!(batch["summary"]["printability_errors"], 1);
    assert_eq!(batch["models"][0]["status"], "ok");
    assert_eq!(batch["models"][0]["report"]["printability"]["ok"], false);
}

#[test]
fn batch_default_mode_separates_analysis_from_printability_exit() {
    let dir = TempDir::new();
    let manifest = dir.0.join("models.json");
    std::fs::write(
        &manifest,
        serde_json::json!({
            "models": [fixture("thin_shell.stl").to_str().unwrap()]
        })
        .to_string(),
    )
    .unwrap();
    let out_dir = dir.0.join("reports");
    let output = run(&[
        "check-batch",
        "--in",
        manifest.to_str().unwrap(),
        "--out-dir",
        out_dir.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(output.status.success());
    let batch: Value =
        serde_json::from_slice(&std::fs::read(out_dir.join("batch.json")).unwrap()).unwrap();
    assert_eq!(batch["summary"]["printability_errors"], 1);
}

#[test]
fn check_gltf_reports_millimetres() {
    let output = run(&[
        "check",
        "--in",
        fixture("cube.gltf").to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["input"]["format"], "gltf");
    assert_eq!(report["input"]["source_units"], "meter");
    assert_eq!(report["input"]["unit_scale_to_mm"], 1000.0);
    assert_eq!(report["mesh"]["triangles"], 12);
    assert_eq!(
        report["mesh"]["size_mm"],
        serde_json::json!([10.0, 10.0, 10.0])
    );
    assert_eq!(report["topology"]["closed"], true);
    assert_eq!(report["printability"]["ok"], true);
}

#[test]
fn thin_map_keeps_source_triangle_order() {
    let dir = TempDir::new();
    let map_path = dir.0.join("thin.json");
    let output = run(&[
        "check",
        "--in",
        fixture("touching_cubes.3mf").to_str().unwrap(),
        "--no-orientation",
        "--thin-map",
        map_path.to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema"], "geo-engine/report/v1");

    let map: Value = serde_json::from_slice(&std::fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(map["schema"], "geo-engine/thin-map/v1");
    assert_eq!(map["method"], "raycast-inward-bvh");
    assert_eq!(map["threshold_mm"], 0.8);
    assert_eq!(map["input"]["format"], "3mf");
    let bodies = map["bodies"].as_array().unwrap();
    assert_eq!(bodies.len(), 2);
    for (index, body) in bodies.iter().enumerate() {
        assert_eq!(body["body"], index);
        assert_eq!(body["triangles"], 12);
        assert_eq!(body["thin_triangles"], 0);
        for value in body["values_mm"].as_array().unwrap() {
            assert!((value.as_f64().unwrap() - 10.0).abs() < 0.5);
        }
    }
}

#[test]
fn thin_map_marks_thin_triangles() {
    let dir = TempDir::new();
    let map_path = dir.0.join("thin.json");
    let output = run(&[
        "check",
        "--in",
        fixture("sparse_thin_wall.stl").to_str().unwrap(),
        "--no-orientation",
        "--thin-map",
        map_path.to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let map: Value = serde_json::from_slice(&std::fs::read(&map_path).unwrap()).unwrap();
    let body = &map["bodies"][0];
    let values = body["values_mm"].as_array().unwrap();

    // карта покрывает треугольники исходного файла, включая вырожденные
    assert_eq!(
        values.len() as u64,
        report["mesh"]["triangles"].as_u64().unwrap()
    );
    assert!(values.iter().any(|v| v.is_null()));
    assert!(body["thin_triangles"].as_u64().unwrap() > 0);

    let min = values
        .iter()
        .filter_map(|v| v.as_f64())
        .fold(f64::INFINITY, f64::min);
    let report_min = report["thickness"]["min_mm"].as_f64().unwrap();
    assert!((min - report_min).abs() < 1e-3, "{min} vs {report_min}");
}

#[test]
fn convert_3mf_writes_millimetre_stl() {
    let dir = TempDir::new();
    let stl = dir.0.join("cube.stl");
    let output = run(&[
        "convert",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--out",
        stl.to_str().unwrap(),
        "--quiet",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        stl.display().to_string()
    );

    let check = run(&[
        "check",
        "--in",
        stl.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let report: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["input"]["format"], "stl");
    assert_eq!(report["mesh"]["triangles"], 12);
    assert_eq!(report["topology"]["closed"], true);
    for axis in report["mesh"]["size_mm"].as_array().unwrap() {
        assert!((axis.as_f64().unwrap() - 10.0).abs() < 1e-3);
    }
}

#[test]
fn convert_gltf_writes_millimetre_stl() {
    let dir = TempDir::new();
    let stl = dir.0.join("cube.stl");
    let output = run(&[
        "convert",
        "--in",
        fixture("cube.gltf").to_str().unwrap(),
        "--out",
        stl.to_str().unwrap(),
        "--quiet",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let check = run(&[
        "check",
        "--in",
        stl.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    let report: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["topology"]["closed"], true);
    for axis in report["mesh"]["size_mm"].as_array().unwrap() {
        assert!((axis.as_f64().unwrap() - 10.0).abs() < 1e-3);
    }
}

#[test]
fn convert_out_dir_keeps_bodies_separate() {
    let dir = TempDir::new();
    let out_dir = dir.0.join("bodies");
    let output = run(&[
        "convert",
        "--in",
        fixture("touching_cubes.3mf").to_str().unwrap(),
        "--out-dir",
        out_dir.to_str().unwrap(),
        "--quiet",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let paths: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(paths.len(), 2, "{paths:?}");

    for index in 0..2 {
        let path = out_dir.join(format!("body-{index}.stl"));
        assert!(path.is_file(), "нет {path:?}");
        let check = run(&[
            "check",
            "--in",
            path.to_str().unwrap(),
            "--no-orientation",
            "--quiet",
            "--compact",
        ]);
        let report: Value = serde_json::from_slice(&check.stdout).unwrap();
        assert_eq!(report["mesh"]["bodies"], 1);
        assert_eq!(report["mesh"]["triangles"], 12);
        assert_eq!(report["topology"]["closed"], true);
        assert_eq!(report["topology"]["non_manifold_edges"], 0);
        assert_eq!(report["topology"]["duplicate_faces"], 0);
        assert!((report["mesh"]["volume_mm3"].as_f64().unwrap() - 1000.0).abs() < 1e-3);
    }
}

#[test]
fn convert_applies_scale() {
    let dir = TempDir::new();
    let stl = dir.0.join("cube.stl");
    let output = run(&[
        "convert",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--out",
        stl.to_str().unwrap(),
        "--scale",
        "2",
        "--quiet",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let check = run(&[
        "check",
        "--in",
        stl.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    let report: Value = serde_json::from_slice(&check.stdout).unwrap();
    for axis in report["mesh"]["size_mm"].as_array().unwrap() {
        assert!((axis.as_f64().unwrap() - 20.0).abs() < 1e-3);
    }
}

#[test]
fn convert_requires_exactly_one_target() {
    let dir = TempDir::new();
    let stl = dir.0.join("cube.stl");
    let without = run(&[
        "convert",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(without.status.code(), Some(2));

    let both = run(&[
        "convert",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--out",
        stl.to_str().unwrap(),
        "--out-dir",
        dir.0.join("bodies").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(both.status.code(), Some(2));
    assert!(!stl.exists());
}

#[test]
fn convert_rejects_unsupported_format() {
    let dir = TempDir::new();
    let model = dir.0.join("model.step");
    std::fs::write(&model, "ISO-10303-21;").unwrap();
    let output = run(&[
        "convert",
        "--in",
        model.to_str().unwrap(),
        "--out",
        dir.0.join("out.stl").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("неподдерживаемый формат"));
}

#[test]
fn sdf_writes_stl_from_spec() {
    let dir = TempDir::new();
    let stl = dir.0.join("model.stl");
    let output = run(&[
        "sdf",
        "--in",
        fixture("sdf_sphere_cut.json").to_str().unwrap(),
        "--out",
        stl.to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema"], "geo-engine/sdf/v1");
    assert_eq!(report["field"]["grid"], serde_json::json!([57, 57, 57]));
    assert_eq!(report["field"]["applied_operations"], 2);
    assert_eq!(report["field"]["touches_border"], false);

    let triangles = report["mesh"]["triangles"].as_u64().unwrap();
    assert!(triangles > 1000, "треугольников {triangles}");
    let full_sphere = 4.0 / 3.0 * std::f64::consts::PI * 512.0;
    let volume = report["mesh"]["volume_mm3"].as_f64().unwrap();
    assert!(volume < full_sphere, "вырез должен убрать объём");
    assert!(volume > 0.5 * full_sphere, "объём {volume} слишком мал");

    let bytes = std::fs::metadata(&stl).unwrap().len();
    assert_eq!(bytes, 84 + 50 * triangles);
}

#[test]
fn sdf_output_stl_passes_check() {
    let dir = TempDir::new();
    let stl = dir.0.join("model.stl");
    let sdf = run(&[
        "sdf",
        "--in",
        fixture("sdf_sphere_cut.json").to_str().unwrap(),
        "--out",
        stl.to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(sdf.status.success());

    let output = run(&[
        "check",
        "--in",
        stl.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["topology"]["closed"], true);
    assert_eq!(report["topology"]["boundary_edges"], 0);
    assert_eq!(report["topology"]["inverted"], false);
    assert_eq!(report["printability"]["ok"], true);
}

#[test]
fn sdf_field_only_skips_meshing() {
    let output = run(&[
        "sdf",
        "--in",
        fixture("sdf_sphere_cut.json").to_str().unwrap(),
        "--field-only",
        "--quiet",
        "--compact",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["mesh"].is_null());
    assert!(report["output"].is_null());
    assert_eq!(report["timings_ms"]["mesh"], 0.0);
}

#[test]
fn sdf_without_out_or_field_only_is_an_error() {
    let output = run(&[
        "sdf",
        "--in",
        fixture("sdf_sphere_cut.json").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--out"), "{stderr}");
}

#[test]
fn sdf_rejects_body_touching_border() {
    let dir = TempDir::new();
    let spec = dir.0.join("too_big.json");
    std::fs::write(
        &spec,
        serde_json::json!({
            "bounds": {"lo": [-5, -5, -5], "hi": [5, 5, 5]},
            "step": 0.5,
            "ops": [{"op": "add", "k": 0.0, "shape": {"type": "sphere", "c": [0, 0, 0], "r": 6}}]
        })
        .to_string(),
    )
    .unwrap();
    let output = run(&[
        "sdf",
        "--in",
        spec.to_str().unwrap(),
        "--out",
        dir.0.join("out.stl").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("края поля"), "{stderr}");
}

#[test]
fn sdf_rejects_separate_parts() {
    let dir = TempDir::new();
    let spec = dir.0.join("two_parts.json");
    std::fs::write(
        &spec,
        serde_json::json!({
            "bounds": {"lo": [-20, -10, -10], "hi": [20, 10, 10]},
            "step": 0.5,
            "ops": [
                {"op": "add", "k": 0.0, "shape": {"type": "sphere", "c": [-10, 0, 0], "r": 4}},
                {"op": "add", "k": 0.0, "shape": {"type": "sphere", "c": [10, 0, 0], "r": 4}}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let output = run(&[
        "sdf",
        "--in",
        spec.to_str().unwrap(),
        "--out",
        dir.0.join("out.stl").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("кусков"), "{stderr}");
}

#[test]
fn export_3mf_round_trips_through_check() {
    let dir = TempDir::new();
    let package = dir.0.join("plate.3mf");
    let output = run(&[
        "export-3mf",
        "--in",
        fixture("touching_cubes.3mf").to_str().unwrap(),
        "--out",
        package.to_str().unwrap(),
        "--plate-name",
        "Тест & <1>",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        package.display().to_string()
    );

    let check = run(&[
        "check",
        "--in",
        package.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let report: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["input"]["format"], "3mf");
    assert_eq!(report["input"]["source_units"], "millimeter");
    assert_eq!(report["input"]["unit_scale_to_mm"], 1.0);
    assert_eq!(report["mesh"]["bodies"], 2);
    assert_eq!(report["mesh"]["triangles"], 24);
    assert!((report["mesh"]["volume_mm3"].as_f64().unwrap() - 2000.0).abs() < 1e-3);
    assert_eq!(report["topology"]["shells"], 2);

    let file = std::fs::File::open(&package).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut names = Vec::new();
    for index in 0..archive.len() {
        names.push(archive.by_index(index).unwrap().name().unwrap().to_string());
    }
    assert!(names.contains(&"3D/3dmodel.model".to_string()));
    assert!(names.contains(&"Metadata/model_settings.config".to_string()));
    assert!(!names.contains(&"Metadata/project_settings.config".to_string()));

    let mut xml = String::new();
    std::io::Read::read_to_string(
        &mut archive.by_name("Metadata/model_settings.config").unwrap(),
        &mut xml,
    )
    .unwrap();
    assert!(xml.contains("value=\"Тест &amp; &lt;1&gt;\""), "{xml}");
    assert!(xml.contains("<metadata key=\"extruder\" value=\"1\"/>"));
    assert_eq!(xml.matches("<model_instance>").count(), 2);
}

#[test]
fn export_3mf_merges_inputs_and_embeds_profile() {
    let dir = TempDir::new();
    let profile = dir.0.join("project_settings.config");
    std::fs::write(&profile, "{\"printer_model\": \"Bambu Lab A1\"}").unwrap();
    let package = dir.0.join("merged.3mf");
    let output = run(&[
        "export-3mf",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--in",
        fixture("touching_cubes.3mf").to_str().unwrap(),
        "--out",
        package.to_str().unwrap(),
        "--profile",
        profile.to_str().unwrap(),
        "--quiet",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let check = run(&[
        "check",
        "--in",
        package.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(check.status.success());
    let report: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["mesh"]["bodies"], 3);
    assert_eq!(report["mesh"]["triangles"], 36);

    let file = std::fs::File::open(&package).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut settings = String::new();
    std::io::Read::read_to_string(
        &mut archive.by_name("Metadata/project_settings.config").unwrap(),
        &mut settings,
    )
    .unwrap();
    assert_eq!(settings, "{\"printer_model\": \"Bambu Lab A1\"}");
}

#[test]
fn export_3mf_rejects_broken_profile_and_missing_input() {
    let dir = TempDir::new();
    let profile = dir.0.join("broken.config");
    std::fs::write(&profile, "[1, 2, 3]").unwrap();
    let output = run(&[
        "export-3mf",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--out",
        dir.0.join("never.3mf").to_str().unwrap(),
        "--profile",
        profile.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("JSON-объектом"), "{stderr}");
    assert!(!dir.0.join("never.3mf").exists());

    let missing = run(&[
        "export-3mf",
        "--in",
        dir.0.join("нет.stl").to_str().unwrap(),
        "--out",
        dir.0.join("never.3mf").to_str().unwrap(),
    ]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn export_3mf_jobs_writes_two_plates_and_extruders() {
    let dir = TempDir::new();
    for name in ["unit_cube.3mf", "touching_cubes.3mf"] {
        std::fs::copy(fixture(name), dir.0.join(name)).unwrap();
    }
    let jobs = dir.0.join("jobs.json");
    std::fs::write(
        &jobs,
        r#"{
  "plates": [
    {"name": "Пластина А", "objects": [
      {"path": "unit_cube.3mf", "name": "Куб"},
      {"path": "touching_cubes.3mf", "extruder": 2}
    ]},
    {"objects": [{"path": "unit_cube.3mf", "extruder": 3}]}
  ]
}"#,
    )
    .unwrap();
    let package = dir.0.join("plates.3mf");
    let output = run(&[
        "export-3mf",
        "--jobs",
        jobs.to_str().unwrap(),
        "--out",
        package.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("пластин 2"), "{stderr}");
    assert!(stderr.contains("объектов 4"), "{stderr}");
    assert!(stderr.contains("треугольников 48"), "{stderr}");

    let check = run(&[
        "check",
        "--in",
        package.to_str().unwrap(),
        "--no-orientation",
        "--quiet",
        "--compact",
    ]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let report: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["mesh"]["bodies"], 4);
    assert_eq!(report["mesh"]["triangles"], 48);

    let file = std::fs::File::open(&package).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut xml = String::new();
    std::io::Read::read_to_string(
        &mut archive.by_name("Metadata/model_settings.config").unwrap(),
        &mut xml,
    )
    .unwrap();
    assert_eq!(xml.matches("<plate>").count(), 2);
    assert_eq!(xml.matches("<model_instance>").count(), 4);
    assert!(
        xml.contains("<metadata key=\"plater_id\" value=\"2\"/>"),
        "{xml}"
    );
    assert!(xml.contains("value=\"Пластина А\""), "{xml}");
    // Явное имя сохраняется, многотелый файл даёт _1/_2.
    assert!(xml.contains("value=\"Куб\""), "{xml}");
    assert!(xml.contains("value=\"touching_cubes_1\""), "{xml}");
    assert!(xml.contains("value=\"touching_cubes_2\""), "{xml}");
    for extruder in ["1", "2", "3"] {
        assert!(
            xml.contains(&format!(
                "<metadata key=\"extruder\" value=\"{extruder}\"/>"
            )),
            "нет экструдера {extruder}: {xml}"
        );
    }
}

#[test]
fn export_3mf_rejects_bad_jobs_and_two_sources() {
    let dir = TempDir::new();
    let package = dir.0.join("never.3mf");
    let out = package.to_str().unwrap();

    let both = run(&[
        "export-3mf",
        "--in",
        fixture("unit_cube.3mf").to_str().unwrap(),
        "--jobs",
        dir.0.join("jobs.json").to_str().unwrap(),
        "--out",
        out,
    ]);
    assert_eq!(both.status.code(), Some(2));

    let jobs = dir.0.join("jobs.json");
    std::fs::write(
        &jobs,
        r#"{"plates":[{"objects":[{"path":"x.stl","extruder":0}]}]}"#,
    )
    .unwrap();
    let bad_extruder = run(&["export-3mf", "--jobs", jobs.to_str().unwrap(), "--out", out]);
    assert_eq!(bad_extruder.status.code(), Some(1));
    assert!(!package.exists());

    std::fs::write(
        &jobs,
        r#"{"plates":[{"objects":[{"path":"x.stl"}],"extra":1}]}"#,
    )
    .unwrap();
    let unknown_field = run(&["export-3mf", "--jobs", jobs.to_str().unwrap(), "--out", out]);
    assert_eq!(unknown_field.status.code(), Some(1));

    std::fs::write(
        &jobs,
        format!(
            r#"{{"plates":[{{"objects":[{{"path":{}}}]}}]}}"#,
            serde_json::to_string(fixture("unit_cube.3mf").to_str().unwrap()).unwrap()
        ),
    )
    .unwrap();
    let plate_name = run(&[
        "export-3mf",
        "--jobs",
        jobs.to_str().unwrap(),
        "--out",
        out,
        "--plate-name",
        "лишнее",
    ]);
    assert_eq!(plate_name.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&plate_name.stderr).contains("--plate-name"),
        "{}",
        String::from_utf8_lossy(&plate_name.stderr)
    );
    assert!(!package.exists());
}
