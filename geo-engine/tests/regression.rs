//! Регрессионный корпус: каждый файл из `tests/fixtures/regression` закрепляет
//! поведение ядра на входе, который уже ломал его раньше.
//!
//! Пересоздать корпус: `python tools/make_regression_fixtures.py`.
//! Ожидания (код выхода + фрагмент сообщения) лежат здесь же: если сообщение
//! поменялось намеренно — правится таблица, а не молча пропадает проверка.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("regression")
        .join(name)
}

fn temp_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp")
        .join(format!(
            "geo-engine-regression-{}-{name}",
            std::process::id()
        ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_geo-engine"))
        .args(args)
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_rejected(output: &Output, what: &str, expect: &str) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "{what}: ожидался код 1, stderr: {}",
        stderr(output)
    );
    let text = stderr(output);
    assert!(
        text.contains(expect),
        "{what}: в сообщении нет {expect:?}, получено: {text}"
    );
}

/// Входы, которые обязаны отклоняться с понятным сообщением (check).
const REJECTED_INPUTS: &[(&str, &str)] = &[
    ("empty.stl", "разбор STL"),
    ("zero_tris.stl", "меш не содержит вершин"),
    ("trunc.stl", "разбор STL"),
    ("huge.stl", "разбор STL"),
    ("nan.stl", "NaN/Infinity"),
    ("inf.stl", "NaN/Infinity"),
    ("degenerate.stl", "вырожденных треугольников"),
    ("bad_index.obj", "face vertex index out of bounds"),
    ("no_faces.obj", "меш не содержит вершин"),
    ("not_a_zip.3mf", "не удалось открыть ZIP-архив 3MF"),
    ("no_model.3mf", "3D/3dmodel.model"),
    ("component_dag.3mf", "разворачивает больше"),
    ("truncated.glb", "обрезан заголовок GLB"),
    ("missing_buffer.gltf", "missing.bin"),
    (
        "buffer_traversal.gltf",
        "выходит за пределы каталога модели",
    ),
];

#[test]
fn broken_inputs_are_rejected_with_clear_messages() {
    for (name, expect) in REJECTED_INPUTS {
        let path = fixture(name);
        let output = run(&[
            "check",
            "--in",
            path.to_str().unwrap(),
            "--quiet",
            "--compact",
        ]);
        assert_rejected(&output, name, expect);
    }
}

/// Спецификации SDF, которые обязаны отклоняться до извлечения сетки.
const REJECTED_SDF: &[(&str, &str)] = &[
    ("sdf_unknown_op.json", "неизвестная операция SDF"),
    (
        "sdf_negative_k.json",
        "k операции должен быть неотрицательным",
    ),
    ("sdf_zero_step.json", "шаг поля должен быть больше нуля"),
    (
        "sdf_negative_radius.json",
        "радиус сферы должен быть больше нуля",
    ),
    ("sdf_lo_above_hi.json", "hi должен быть больше lo"),
    ("sdf_no_bounds.json", "missing field `bounds`"),
    ("sdf_no_ops.json", "поле не содержит тела"),
    ("sdf_tube_zero_radius.json", "радиус — больше нуля"),
    ("sdf_tube_huge_segments.json", "segments трубки"),
];

#[test]
fn broken_sdf_specs_are_rejected() {
    let out = temp_dir("sdf");
    let stl = out.join("field.stl");
    for (name, expect) in REJECTED_SDF {
        let path = fixture(name);
        let output = run(&[
            "sdf",
            "--in",
            path.to_str().unwrap(),
            "--out",
            stl.to_str().unwrap(),
            "--quiet",
        ]);
        assert_rejected(&output, name, expect);
    }
    let _ = std::fs::remove_dir_all(&out);
}

/// Профили с опечатками и недопустимыми значениями обязаны падать, а не
/// молча подменять параметры проверки.
const REJECTED_PROFILES: &[(&str, &str)] = &[
    ("profile_unknown_field.json", "unknown field `minwall`"),
    (
        "profile_bad_value.json",
        "samples должен быть в диапазоне 1..=16",
    ),
];

#[test]
fn broken_profiles_are_rejected() {
    let model = fixture("cube_far.stl");
    for (name, expect) in REJECTED_PROFILES {
        let profile = fixture(name);
        let output = run(&[
            "check",
            "--in",
            model.to_str().unwrap(),
            "--profile",
            profile.to_str().unwrap(),
            "--quiet",
            "--compact",
        ]);
        assert_rejected(&output, name, expect);
    }
}

fn check_report(extra: &[&str]) -> Value {
    let model = fixture("cube_far.stl");
    let mut args = vec![
        "check",
        "--in",
        model.to_str().unwrap(),
        "--quiet",
        "--compact",
    ];
    args.extend_from_slice(extra);
    let output = run(&args);
    assert!(output.status.success(), "check упал: {}", stderr(&output));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn profile_applies_defaults_and_cli_overrides_them() {
    let profile = fixture("profile_ok.json");
    let from_profile = check_report(&["--profile", profile.to_str().unwrap()]);
    assert_eq!(from_profile["thickness"]["threshold_mm"], 1.5);

    // явный флаг важнее профиля, даже если профиль задаёт другое значение
    let overridden = check_report(&["--profile", profile.to_str().unwrap(), "--min-wall", "2.0"]);
    assert_eq!(overridden["thickness"]["threshold_mm"], 2.0);
}

#[test]
fn far_from_origin_cube_reports_real_thickness() {
    let report = check_report(&[]);
    let min = report["thickness"]["min_mm"].as_f64().unwrap();
    assert!((min - 10.0).abs() < 0.5, "min thickness {min}");
    assert_eq!(report["printability"]["ok"], true);
}

#[test]
fn inverted_cube_is_measured_and_flagged() {
    let model = fixture("cube_inverted.stl");
    let output = run(&[
        "check",
        "--in",
        model.to_str().unwrap(),
        "--quiet",
        "--compact",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["thickness"]["misses"], 0);
    let min = report["thickness"]["min_mm"].as_f64().unwrap();
    assert!((min - 10.0).abs() < 0.5, "min thickness {min}");
    let codes: Vec<&str> = report["printability"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"INVERTED_NORMALS"), "коды: {codes:?}");
}

/// Задания на экспорт 3MF: пути в них машинно-зависимы, поэтому JSON пишется
/// на лету. Проверяем, что ошибки задания не молчат.
#[test]
fn broken_export_jobs_are_rejected() {
    let dir = temp_dir("jobs");
    let model = fixture("cube_inverted.stl");
    let model = model.to_str().unwrap();
    let object = |extruder: serde_json::Value| json!({"plates": [{"objects": [{"path": model, "extruder": extruder}]}]});
    let cases: Vec<(&str, Value, &str)> = vec![
        ("extruder0", object(json!(0)), "экструдер 0 вне диапазона"),
        (
            "extruder17",
            object(json!(17)),
            "экструдер 17 вне диапазона",
        ),
        (
            "extruder_float",
            object(json!(1.5)),
            "invalid type: floating point",
        ),
        (
            "missing_path",
            json!({"plates": [{"objects": [{"path": "nope.stl", "extruder": 1}]}]}),
            "nope.stl",
        ),
        (
            "no_objects",
            json!({"plates": [{"name": "p"}]}),
            "missing field `objects`",
        ),
        (
            "empty_name",
            json!({"plates": [{"objects": [{"path": model, "name": "", "extruder": 1}]}]}),
            "пустое имя",
        ),
        (
            "unknown_field",
            json!({"plates": [{"objects": [{"path": model, "extruder": 1, "colour": "red"}]}]}),
            "unknown field `colour`",
        ),
    ];

    for (name, spec, expect) in cases {
        let jobs = dir.join(format!("{name}.json"));
        std::fs::write(&jobs, spec.to_string()).unwrap();
        let output = run(&[
            "export-3mf",
            "--jobs",
            jobs.to_str().unwrap(),
            "--out",
            dir.join("package.3mf").to_str().unwrap(),
            "--quiet",
        ]);
        assert_rejected(&output, name, expect);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn duplicate_export_names_are_rejected_without_replacing_output() {
    let dir = temp_dir("duplicate-names");
    let model = fixture("cube_inverted.stl");
    let jobs = dir.join("jobs.json");
    std::fs::write(
        &jobs,
        json!({"plates": [{"objects": [
            {"path": model, "name": "Same"},
            {"path": model, "name": "same"}
        ]}]})
        .to_string(),
    )
    .unwrap();
    let output = dir.join("package.3mf");
    std::fs::write(&output, b"previous package").unwrap();
    let result = run(&[
        "export-3mf",
        "--jobs",
        jobs.to_str().unwrap(),
        "--out",
        output.to_str().unwrap(),
        "--quiet",
    ]);
    assert_rejected(&result, "duplicate-names", "дублирующееся имя объекта");
    assert_eq!(std::fs::read(&output).unwrap(), b"previous package");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
