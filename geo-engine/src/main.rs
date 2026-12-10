//! geo-engine — быстрое геометрическое ядро для 3D-пайплайна.
//!
//! Подкоманды:
//!   check <file>   полный отчёт (топология + толщина + ориентация) в JSON
//!   convert        STL/OBJ/3MF/GLB/glTF → бинарный STL в мм
//!   check-batch    пакетная проверка по JSON-манифесту
//!   export-3mf     STL/OBJ/3MF/GLB/glTF → 3MF-пакет с метаданными Bambu Studio
//!   sdf <spec>     поле расстояний → сетка → STL
//!   bench <file>   замер времени по этапам
//!   self-test      проверка на встроенном кубе
//!
//! Контракт JSON: см. src/report.rs, схемы "geo-engine/report/v1" и "geo-engine/sdf/v1".

mod glb;
mod mesh;
mod orient;
mod report;
mod sdf;
mod thickness;
mod three_mf;
mod topology;

use anyhow::{Context, Result, bail, ensure};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use mesh::Mesh;
use report::{
    BatchItem, BatchManifest, BatchSummary, Input, Issue, MeshInfo, Printability, Report, SCHEMA,
    SDF_SCHEMA, SdfFieldInfo, SdfMeshInfo, SdfReport, SdfSpecInfo, SdfTimings, THIN_MAP_SCHEMA,
    ThinMap, ThinMapBody, Timings,
};
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(
    name = "geo-engine",
    version,
    about = "Геометрические проверки мешей для 3D-печати и пайплайнов",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Полный отчёт по модели: топология, толщина стенок, ориентация
    Check(CheckArgs),
    /// Конвертация STL/OBJ/3MF/GLB/glTF в бинарный STL (мм)
    Convert(ConvertArgs),
    /// Пакетная проверка моделей из JSON-манифеста
    CheckBatch(BatchArgs),
    /// Экспорт в 3MF-пакет с метаданными Bambu Studio
    #[command(name = "export-3mf")]
    Export3mf(ExportArgs),
    /// Поле расстояний по JSON-спецификации → сетка → STL
    Sdf(SdfArgs),
    /// Замер времени по этапам (для сравнения с Python-реализацией)
    Bench(BenchArgs),
    /// Самопроверка на встроенном кубе 10x10x10 мм
    SelfTest,
}

#[derive(clap::Args, Clone, Debug)]
struct CheckArgs {
    /// Входной файл: .stl, .obj или .3mf
    #[arg(long = "in", short = 'i', value_name = "FILE")]
    input: PathBuf,

    /// Куда записать JSON (по умолчанию в stdout)
    #[arg(long = "out", short = 'o', value_name = "FILE")]
    output: Option<PathBuf>,

    /// Дополнительно записать карту толщин по треугольникам исходного файла
    #[arg(long, value_name = "FILE")]
    thin_map: Option<PathBuf>,

    #[command(flatten)]
    options: CheckOptions,
}

#[derive(clap::Args, Clone, Debug)]
struct CheckOptions {
    /// Минимальная допустимая толщина стенки, мм
    #[arg(long, default_value_t = 0.8, value_parser = parse_positive_f32)]
    min_wall: f32,

    /// Доля тонких замеров, при которой THIN_WALL считается ошибкой (0 — любой тонкий замер)
    #[arg(long, default_value_t = 0.0, value_parser = parse_ratio)]
    thin_sample_ratio: f32,

    /// Стол печати: 256x256x250
    #[arg(long, default_value = "256x256x250", value_parser = parse_bed_arg)]
    bed: String,

    /// Порог нависаний, градусы от вертикали (0..=90)
    #[arg(long, default_value_t = 45.0, value_parser = parse_overhang)]
    overhang: f32,

    /// Лучей на треугольник при замере толщины (1..=16)
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=16))]
    samples: u32,

    /// Масштаб координат после перевода исходных единиц в мм
    #[arg(long, default_value_t = 1.0, value_parser = parse_positive_f32)]
    scale: f32,

    /// Допуск сварки вершин, мм (0 — отключить; по умолчанию авто)
    #[arg(long, value_parser = parse_nonnegative_f32)]
    weld: Option<f32>,

    /// Сколько альтернативных ориентаций вернуть (1..=24)
    #[arg(long, default_value_t = 3, value_parser = parse_top)]
    top: usize,

    /// Не считать ориентацию (быстрее)
    #[arg(long)]
    no_orientation: bool,

    /// Компактный JSON в одну строку
    #[arg(long)]
    compact: bool,

    /// Не печатать человекочитаемую сводку в stderr
    #[arg(long, short = 'q')]
    quiet: bool,

    /// Вернуть код 3, если в отчёте есть ошибки печатаемости
    #[arg(long)]
    fail_on_error: bool,

    /// JSON-профиль проверки: значения по умолчанию для флагов; явные флаги важнее профиля
    #[arg(long, value_name = "FILE")]
    profile: Option<PathBuf>,
}

/// Профиль проверки: те же параметры, что и флаги CLI, но в JSON.
/// Нужен, чтобы не таскать длинные команды между запусками и пайплайнами.
#[derive(Deserialize, Default, Debug)]
#[serde(deny_unknown_fields)]
struct CheckProfile {
    min_wall: Option<f32>,
    thin_sample_ratio: Option<f32>,
    bed: Option<String>,
    overhang: Option<f32>,
    samples: Option<u32>,
    scale: Option<f32>,
    weld: Option<f32>,
    top: Option<usize>,
    /// false — не считать ориентацию (то же, что --no-orientation)
    orientation: Option<bool>,
}

#[derive(clap::Args, Debug)]
#[command(group(
    clap::ArgGroup::new("convert_target")
        .required(true)
        .args(["output", "out_dir"])
))]
struct ConvertArgs {
    /// Входной файл: .stl, .obj, .3mf, .glb или .gltf
    #[arg(long = "in", short = 'i', value_name = "FILE")]
    input: PathBuf,

    /// Один STL со всеми телами (касающиеся тела сварятся при чтении)
    #[arg(long = "out", short = 'o', value_name = "FILE")]
    output: Option<PathBuf>,

    /// Каталог: по одному STL на тело, body-N.stl, тела не смешиваются
    #[arg(long, value_name = "DIR")]
    out_dir: Option<PathBuf>,

    /// Масштаб координат после перевода исходных единиц в мм
    #[arg(long, default_value_t = 1.0, value_parser = parse_positive_f32)]
    scale: f32,

    /// Допуск сварки вершин, мм (0 — отключить; по умолчанию авто)
    #[arg(long, value_parser = parse_nonnegative_f32)]
    weld: Option<f32>,

    /// Не печатать сводку в stderr
    #[arg(long, short = 'q')]
    quiet: bool,
}

#[derive(clap::Args, Debug)]
#[command(group(
    clap::ArgGroup::new("source")
        .required(true)
        .multiple(false)
        .args(["inputs", "jobs"])
))]
struct ExportArgs {
    /// Входной файл: .stl, .obj, .3mf, .glb или .gltf (можно повторять — каждый файл добавляет объекты)
    #[arg(long = "in", short = 'i', value_name = "FILE")]
    inputs: Vec<PathBuf>,

    /// JSON-задание на несколько пластин: {"plates": [{"name": ..., "objects": [{"path": ..., "extruder": 1}]}]}
    #[arg(long, value_name = "FILE")]
    jobs: Option<PathBuf>,

    /// Куда записать 3MF-пакет
    #[arg(long = "out", short = 'o', value_name = "FILE")]
    output: PathBuf,

    /// Имя пластины для режима --in (с --jobs имена берутся из задания)
    #[arg(long, default_value = "", value_name = "NAME")]
    plate_name: String,

    /// Готовый профиль печати Bambu (JSON из Metadata/project_settings.config) — встраивается без изменений
    #[arg(long, value_name = "FILE")]
    profile: Option<PathBuf>,

    /// Масштаб координат после перевода исходных единиц в мм
    #[arg(long, default_value_t = 1.0, value_parser = parse_positive_f32)]
    scale: f32,

    /// Допуск сварки вершин, мм (0 — отключить; по умолчанию авто)
    #[arg(long, value_parser = parse_nonnegative_f32)]
    weld: Option<f32>,

    /// Не печатать сводку в stderr
    #[arg(long, short = 'q')]
    quiet: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportJobs {
    plates: Vec<ExportJobsPlate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportJobsPlate {
    #[serde(default)]
    name: Option<String>,
    objects: Vec<ExportJobsObject>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportJobsObject {
    path: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    extruder: Option<u8>,
}

#[derive(clap::Args, Debug)]
struct BatchArgs {
    /// JSON-манифест: {"models": ["model1.3mf", "model2.stl"]}
    #[arg(long = "in", short = 'i', value_name = "FILE")]
    manifest: PathBuf,

    /// Каталог для отчётов и итогового batch.json
    #[arg(long, value_name = "DIR")]
    out_dir: PathBuf,

    #[command(flatten)]
    options: CheckOptions,
}

#[derive(Deserialize)]
struct BatchInput {
    models: Vec<String>,
}

#[derive(clap::Args, Debug)]
struct BenchArgs {
    #[arg(long = "in", short = 'i', value_name = "FILE")]
    input: PathBuf,
    /// Сколько прогонов (1..=1000)
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=1000))]
    iters: u32,
    #[arg(long, default_value_t = 0.8, value_parser = parse_positive_f32)]
    min_wall: f32,
}

#[derive(clap::Args, Debug)]
struct SdfArgs {
    /// JSON-спецификация поля: bounds, step, ops
    #[arg(long = "in", short = 'i', value_name = "FILE")]
    input: PathBuf,

    /// Куда записать STL (обязателен, если не указан --field-only)
    #[arg(long = "out", short = 'o', value_name = "FILE")]
    output: Option<PathBuf>,

    /// Куда записать JSON-отчёт (по умолчанию в stdout)
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,

    /// Только посчитать поле, без извлечения сетки и записи STL
    #[arg(long)]
    field_only: bool,

    /// Объём куска, ниже которого он считается шумом, мм³
    #[arg(long, default_value_t = 1.0, value_parser = parse_positive_f32)]
    min_volume: f32,

    /// Компактный JSON в одну строку
    #[arg(long)]
    compact: bool,

    /// Не печатать человекочитаемую сводку в stderr
    #[arg(long, short = 'q')]
    quiet: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("ошибка: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    // ArgMatches нужны, чтобы отличить явный флаг от значения по умолчанию:
    // профиль должен подставлять только то, что пользователь не задал руками.
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches).context("разбор аргументов")?;
    match cli.cmd {
        Cmd::Check(mut a) => {
            apply_profile(&mut a.options, matches.subcommand_matches("check"))?;
            run_check(a)
        }
        Cmd::Convert(a) => run_convert(a),
        Cmd::Export3mf(a) => run_export_3mf(a),
        Cmd::CheckBatch(mut a) => {
            apply_profile(&mut a.options, matches.subcommand_matches("check-batch"))?;
            run_batch(a)
        }
        Cmd::Sdf(a) => run_sdf(a),
        Cmd::Bench(a) => run_bench(a),
        Cmd::SelfTest => self_test(),
    }
}

/// Накладывает профиль на опции: значения профиля применяются только там, где
/// флаг не был задан в командной строке. Некорректный профиль — ошибка, даже
/// если поле перекрыто флагом: иначе опечатка всплывёт в другом запуске.
fn apply_profile(options: &mut CheckOptions, matches: Option<&clap::ArgMatches>) -> Result<()> {
    let Some(path) = options.profile.clone() else {
        return Ok(());
    };
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("чтение профиля {path:?}"))?;
    let profile: CheckProfile =
        serde_json::from_str(&text).with_context(|| format!("разбор профиля {path:?}"))?;
    let explicit = |id: &str| {
        matches
            .and_then(|m| m.value_source(id))
            .is_some_and(|source| source == clap::parser::ValueSource::CommandLine)
    };

    if let Some(value) = profile.min_wall {
        ensure!(
            value.is_finite() && value > 0.0,
            "профиль: min_wall должен быть конечным и больше нуля"
        );
        if !explicit("min_wall") {
            options.min_wall = value;
        }
    }
    if let Some(value) = profile.thin_sample_ratio {
        ensure!(
            value.is_finite() && (0.0..=1.0).contains(&value),
            "профиль: thin_sample_ratio должен быть в диапазоне 0..=1"
        );
        if !explicit("thin_sample_ratio") {
            options.thin_sample_ratio = value;
        }
    }
    if let Some(value) = &profile.bed {
        parse_bed(value).context("профиль: bed")?;
        if !explicit("bed") {
            options.bed = value.clone();
        }
    }
    if let Some(value) = profile.overhang {
        ensure!(
            value.is_finite() && (0.0..=90.0).contains(&value),
            "профиль: overhang должен быть в диапазоне 0..=90"
        );
        if !explicit("overhang") {
            options.overhang = value;
        }
    }
    if let Some(value) = profile.samples {
        ensure!(
            (1..=16).contains(&value),
            "профиль: samples должен быть в диапазоне 1..=16"
        );
        if !explicit("samples") {
            options.samples = value;
        }
    }
    if let Some(value) = profile.scale {
        ensure!(
            value.is_finite() && value > 0.0,
            "профиль: scale должен быть конечным и больше нуля"
        );
        if !explicit("scale") {
            options.scale = value;
        }
    }
    if let Some(value) = profile.weld {
        ensure!(
            value.is_finite() && value >= 0.0,
            "профиль: weld должен быть конечным и не отрицательным"
        );
        if !explicit("weld") {
            options.weld = Some(value);
        }
    }
    if let Some(value) = profile.top {
        ensure!(
            (1..=24).contains(&value),
            "профиль: top должен быть в диапазоне 1..=24"
        );
        if !explicit("top") {
            options.top = value;
        }
    }
    if let Some(value) = profile.orientation
        && !explicit("no_orientation")
    {
        options.no_orientation = !value;
    }
    Ok(())
}

fn parse_positive_f32(value: &str) -> std::result::Result<f32, String> {
    let parsed = value
        .parse::<f32>()
        .map_err(|_| format!("ожидалось число, получено {value:?}"))?;
    if parsed.is_finite() && parsed > 0.0 {
        Ok(parsed)
    } else {
        Err("значение должно быть конечным и больше нуля".into())
    }
}

fn parse_nonnegative_f32(value: &str) -> std::result::Result<f32, String> {
    let parsed = value
        .parse::<f32>()
        .map_err(|_| format!("ожидалось число, получено {value:?}"))?;
    if parsed.is_finite() && parsed >= 0.0 {
        Ok(parsed)
    } else {
        Err("значение должно быть конечным и не отрицательным".into())
    }
}

fn parse_ratio(value: &str) -> std::result::Result<f32, String> {
    let parsed = value
        .parse::<f32>()
        .map_err(|_| format!("ожидалось число, получено {value:?}"))?;
    if parsed.is_finite() && (0.0..=1.0).contains(&parsed) {
        Ok(parsed)
    } else {
        Err("значение должно быть в диапазоне 0..=1".into())
    }
}

fn parse_overhang(value: &str) -> std::result::Result<f32, String> {
    let parsed = value
        .parse::<f32>()
        .map_err(|_| format!("ожидалось число, получено {value:?}"))?;
    if parsed.is_finite() && (0.0..=90.0).contains(&parsed) {
        Ok(parsed)
    } else {
        Err("значение должно быть в диапазоне 0..=90".into())
    }
}

fn parse_top(value: &str) -> std::result::Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("ожидалось целое число, получено {value:?}"))?;
    if (1..=24).contains(&parsed) {
        Ok(parsed)
    } else {
        Err("значение должно быть в диапазоне 1..=24".into())
    }
}

fn parse_bed_arg(value: &str) -> std::result::Result<String, String> {
    parse_bed(value)
        .map(|_| value.to_string())
        .map_err(|err| err.to_string())
}

fn parse_bed(s: &str) -> Result<[f32; 3]> {
    let parts: Vec<&str> = s.split(['x', 'X', ',', '*']).collect();
    if parts.len() != 3 {
        bail!("--bed должен быть вида 256x256x250, получено {s:?}");
    }
    let values = parts
        .iter()
        .map(|p| parse_positive_f32(p.trim()).map_err(anyhow::Error::msg))
        .collect::<Result<Vec<_>>>()?;
    Ok([values[0], values[1], values[2]])
}

fn write_atomic(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("временный файл рядом с {:?}", path))?;
    temp.write_all(bytes.as_ref())
        .and_then(|_| temp.as_file().sync_all())
        .with_context(|| format!("запись {:?}", path))?;
    let file = temp
        .persist(path)
        .map_err(|err| err.error)
        .with_context(|| format!("замена {:?}", path))?;
    file.sync_all()
        .with_context(|| format!("sync {:?}", path))?;
    Ok(())
}

fn run_check(a: CheckArgs) -> Result<ExitCode> {
    let mut thin_map = a.thin_map.as_ref().map(|_| ThinMap {
        schema: THIN_MAP_SCHEMA.into(),
        tool_version: env!("CARGO_PKG_VERSION").into(),
        input: Input::default(),
        method: "raycast-inward-bvh".into(),
        threshold_mm: a.options.min_wall,
        samples_per_tri: a.options.samples,
        bodies: Vec::new(),
    });
    let rep = analyse_check(&a, thin_map.as_mut())?;
    if let (Some(path), Some(map)) = (&a.thin_map, thin_map.as_ref()) {
        let json = serialize_report(map, a.options.compact)?;
        write_atomic(path, &json).with_context(|| format!("запись {path:?}"))?;
    }
    let json = serialize_report(&rep, a.options.compact)?;
    match &a.output {
        Some(p) => {
            write_atomic(p, &json).with_context(|| format!("запись {p:?}"))?;
        }
        None => println!("{json}"),
    }
    if !a.options.quiet {
        print_summary(&rep);
    }
    if a.options.fail_on_error && !rep.printability.ok {
        Ok(ExitCode::from(3))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn analyse_check(a: &CheckArgs, mut thin_map: Option<&mut ThinMap>) -> Result<Report> {
    let t_all = Instant::now();
    let bed = parse_bed(&a.options.bed)?;

    let meta = std::fs::metadata(&a.input).with_context(|| format!("нет файла {:?}", a.input))?;
    let format = a
        .input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("?")
        .to_ascii_lowercase();

    // --- загрузка ---
    let t = Instant::now();
    let loaded = mesh::load(&a.input)?;
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mut bodies = loaded.bodies;

    // --- подготовка каждого тела отдельно ---
    let t = Instant::now();
    let raw_vertices = bodies.iter().map(|m| m.verts.len()).sum();
    let raw_triangles = bodies.iter().map(|m| m.tris.len()).sum();
    for m in &mut bodies {
        if (a.options.scale - 1.0).abs() > f32::EPSILON {
            for v in &mut m.verts {
                *v *= a.options.scale;
            }
            m.validate()
                .context("неверные координаты после масштабирования")?;
        }
        let weld_tol = a
            .options
            .weld
            .unwrap_or_else(|| (m.diag() * 1e-6).clamp(1e-6, 1e-3));
        if weld_tol > 0.0 {
            m.weld(weld_tol);
        }
    }
    // Карта толщин считается до удаления вырожденных треугольников:
    // только так её индексы совпадают с треугольниками исходного файла.
    if thin_map.is_some() {
        let params = thickness::Params {
            min_wall: a.options.min_wall,
            samples_per_tri: a.options.samples,
        };
        // Вывернутость нужна и здесь: у вывернутого тела луч должен идти по нормали.
        let (_, inverted) = topology::analyse_bodies_flags(&bodies);
        let mut map_bodies = Vec::with_capacity(bodies.len());
        for (index, m) in bodies.iter().enumerate() {
            let values = if m.tris.is_empty() {
                Vec::new()
            } else {
                let bvh = thickness::build_bvh(m)?;
                thickness::per_triangle(
                    m,
                    &bvh,
                    &params,
                    inverted.get(index).copied().unwrap_or(false),
                )
            };
            let thin_triangles = values
                .iter()
                .filter(|v| v.is_some_and(|mm| mm < params.min_wall))
                .count();
            map_bodies.push(ThinMapBody {
                body: index,
                triangles: values.len(),
                thin_triangles,
                values_mm: values,
            });
        }
        if let Some(map) = thin_map.as_mut() {
            map.bodies = map_bodies;
        }
    }
    for m in &mut bodies {
        m.drop_degenerate(1e-12);
        m.compact();
    }
    // Иначе отчёт описывает пустоту: «не замкнут, 0 рёбер» и габарит 0x0x0.
    ensure!(
        bodies.iter().any(|m| !m.tris.is_empty()),
        "после удаления вырожденных треугольников не осталось геометрии"
    );
    let prepared_ms = t.elapsed().as_secs_f64() * 1000.0;

    // --- топология и толщина не смешивают отдельные объекты ---
    let t = Instant::now();
    let (topo, inverted) = topology::analyse_bodies_flags(&bodies);
    let topo_ms = t.elapsed().as_secs_f64() * 1000.0;

    let t = Instant::now();
    let thick = thickness::analyse_bodies(
        &bodies,
        &inverted,
        &thickness::Params {
            min_wall: a.options.min_wall,
            samples_per_tri: a.options.samples,
        },
    )?;
    let thick_ms = t.elapsed().as_secs_f64() * 1000.0;

    let body_count = bodies.len();
    let m = mesh::Mesh::combine(&bodies);
    drop(bodies);

    // --- ориентация всей сборки ---
    let t = Instant::now();
    let orientation = if a.options.no_orientation {
        None
    } else {
        Some(orient::analyse(
            &m,
            &orient::Params {
                overhang_deg: a.options.overhang,
                bed,
                top_n: a.options.top.max(1),
            },
        ))
    };
    let orient_ms = t.elapsed().as_secs_f64() * 1000.0;

    let bbox = m.bbox();
    let mut issues: Vec<Issue> = Vec::new();

    if !topo.closed {
        issues.push(Issue {
            code: "NOT_CLOSED".into(),
            severity: "error".into(),
            message: format!(
                "меш не замкнут: {} граничных рёбер, {} non-manifold рёбер",
                topo.boundary_edges, topo.non_manifold_edges
            ),
            hint: "заполните дырки и уберите рёбра с 3+ гранями; слайсер такой меш может залить неверно".into(),
        });
    }
    if topo.non_manifold_edges > 0 {
        issues.push(Issue {
            code: "NON_MANIFOLD".into(),
            severity: "error".into(),
            message: format!(
                "{} рёбер с более чем двумя гранями",
                topo.non_manifold_edges
            ),
            hint: "обычно следствие булевых операций; разрежьте/сварите геометрию".into(),
        });
    }
    if topo.inverted {
        issues.push(Issue {
            code: "INVERTED_NORMALS".into(),
            severity: "warning".into(),
            message: "знаковый объём отрицателен — нормали смотрят внутрь".into(),
            hint: "пересчитайте нормали наружу (в Blender: Shift+N)".into(),
        });
    }
    if topo.inconsistent_faces > 0 {
        issues.push(Issue {
            code: "INCONSISTENT_WINDING".into(),
            severity: "warning".into(),
            message: format!(
                "{} рёбер обходятся в одну сторону у соседних граней",
                topo.inconsistent_faces
            ),
            hint: "часть граней вывернута; сделайте recalculate normals".into(),
        });
    }
    if topo.duplicate_faces > 0 {
        issues.push(Issue {
            code: "DUPLICATE_FACES".into(),
            severity: "warning".into(),
            message: format!("{} дублирующихся треугольников", topo.duplicate_faces),
            hint: "удалите дубли: они дают артефакты при слайсинге".into(),
        });
    }
    if topo.shells > 1 {
        issues.push(Issue {
            code: "MULTIPLE_SHELLS".into(),
            severity: "info".into(),
            message: format!(
                "{} несвязных оболочек (для полых моделей это норма)",
                topo.shells
            ),
            hint: "проверьте, что все детали — отдельные объекты, а не мусор внутри модели".into(),
        });
    }
    if thick.hits == 0 {
        issues.push(Issue {
            code: "THICKNESS_UNKNOWN".into(),
            severity: "warning".into(),
            message: "не удалось замерить толщину (все лучи ушли наружу)".into(),
            hint: "меш открыт или вывернут; сначала почините топологию".into(),
        });
    } else if let Some(min) = thick.min_mm
        && min < a.options.min_wall
    {
        let thin_message = format!(
            "минимальная толщина {min:.2} мм < {:.2} мм (тоньше в {:.2}% замеров)",
            a.options.min_wall,
            thick.thin_ratio * 100.0
        );
        if thick.thin_ratio >= a.options.thin_sample_ratio {
            issues.push(Issue {
                code: "THIN_WALL".into(),
                severity: "error".into(),
                message: thin_message,
                hint: format!(
                    "утолщите до {:.1} мм или уменьшите модель; для FDM стенка обычно >= 0.8 мм (2 периметра по 0.4 мм)",
                    a.options.min_wall
                ),
            });
        } else {
            issues.push(Issue {
                code: "THIN_WALL_SUSPECT".into(),
                severity: "warning".into(),
                message: thin_message,
                hint: format!(
                    "тонких замеров {:.2}% меньше порога {:.2}%; проверьте участок в слайсере",
                    thick.thin_ratio * 100.0,
                    a.options.thin_sample_ratio * 100.0
                ),
            });
        }
    }
    let max_dim = bbox.size.iter().cloned().fold(0.0f32, f32::max);
    if max_dim > 0.0 && max_dim < 1.0 {
        issues.push(Issue {
            code: "UNITS_SUSPECT".into(),
            severity: "warning".into(),
            message: format!("габарит {max_dim:.3} — похоже на метры, а не миллиметры"),
            hint: "передайте --scale 1000 или проверьте единицы в CAD".into(),
        });
    }
    if let Some(o) = &orientation {
        if !o.best.as_ref().map(|b| b.fits_bed).unwrap_or(false) {
            issues.push(Issue {
                code: "BED_TOO_SMALL".into(),
                severity: "error".into(),
                message: format!(
                    "модель {:.1}x{:.1}x{:.1} мм не влезает в стол {:.0}x{:.0}x{:.0}",
                    bbox.size[0], bbox.size[1], bbox.size[2], bed[0], bed[1], bed[2]
                ),
                hint: "уменьшите масштаб, разрежьте на части или выберите другой принтер".into(),
            });
        }
        if o.current_overhang_ratio > 0.25 {
            issues.push(Issue {
                code: "OVERHANG".into(),
                severity: "info".into(),
                message: format!(
                    "{:.0}% площади нависает круче {:.0}°",
                    o.current_overhang_ratio * 100.0,
                    a.options.overhang
                ),
                hint: o
                    .best
                    .as_ref()
                    .map(|b| {
                        format!(
                            "лучшая ориентация: {}, нависаний {:.0}%",
                            b.up_axis,
                            b.overhang_ratio * 100.0
                        )
                    })
                    .unwrap_or_else(|| "поверните модель".into()),
            });
        }
    }

    let printability = Printability::new(issues);
    let total_ms = t_all.elapsed().as_secs_f64() * 1000.0;

    let rep = Report {
        schema: SCHEMA.to_string(),
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        input: Input {
            path: a.input.display().to_string(),
            bytes: meta.len(),
            format,
            units: "mm".into(),
            source_units: loaded.source_units,
            unit_scale_to_mm: loaded.unit_scale_to_mm,
            scale_applied: a.options.scale,
        },
        mesh: MeshInfo {
            bodies: body_count,
            vertices: raw_vertices,
            triangles: raw_triangles,
            vertices_after_weld: m.verts.len(),
            bbox,
            size_mm: bbox.size,
            volume_mm3: m.signed_volume().abs(),
            surface_area_mm2: m.surface_area(),
            center_of_mass: m.center_of_mass().to_array(),
        },
        topology: topo,
        thickness: thick,
        orientation,
        printability,
        timings_ms: Timings {
            load: load_ms,
            prepare: prepared_ms,
            topology: topo_ms,
            thickness: thick_ms,
            orientation: orient_ms,
            total: total_ms,
        },
    };

    if let Some(map) = thin_map.as_mut() {
        map.input = rep.input.clone();
    }

    Ok(rep)
}

fn serialize_report<T: serde::Serialize>(value: &T, compact: bool) -> Result<String> {
    if compact {
        Ok(serde_json::to_string(value)?)
    } else {
        Ok(serde_json::to_string_pretty(value)?)
    }
}

fn run_convert(a: ConvertArgs) -> Result<ExitCode> {
    let mesh::LoadedMesh {
        mut bodies,
        source_units,
        unit_scale_to_mm,
    } = mesh::load(&a.input)?;
    for m in &mut bodies {
        if (a.scale - 1.0).abs() > f32::EPSILON {
            for v in &mut m.verts {
                *v *= a.scale;
            }
            m.validate()
                .context("неверные координаты после масштабирования")?;
        }
        let weld_tol = a
            .weld
            .unwrap_or_else(|| (m.diag() * 1e-6).clamp(1e-6, 1e-3));
        if weld_tol > 0.0 {
            m.weld(weld_tol);
        }
        m.drop_degenerate(1e-12);
        m.compact();
    }

    let body_count = bodies.len();
    let triangles: usize = bodies.iter().map(|m| m.tris.len()).sum();

    let mut written: Vec<(PathBuf, usize, [f32; 3])> = Vec::new();
    match (&a.output, &a.out_dir) {
        (Some(out), None) => {
            let combined = Mesh::combine(&bodies);
            // Пустой результат — ошибка, а не 84-байтный STL: иначе конвертация
            // молча теряет модель (например, при схлопнувшей сварке).
            if !combined.tris.is_empty() {
                mesh::write_stl(out, &combined)?;
                written.push((out.clone(), combined.tris.len(), combined.bbox().size));
            }
        }
        (None, Some(dir)) => {
            std::fs::create_dir_all(dir).with_context(|| format!("создание каталога {dir:?}"))?;
            for body in bodies.iter().filter(|m| !m.tris.is_empty()) {
                let path = dir.join(format!("body-{}.stl", written.len()));
                mesh::write_stl(&path, body)?;
                written.push((path, body.tris.len(), body.bbox().size));
            }
        }
        _ => bail!("укажите --out <FILE> или --out-dir <DIR>"),
    }
    if written.is_empty() {
        bail!("во входе нет треугольников: {body_count} тел(а)");
    }

    for (path, _, _) in &written {
        println!("{}", path.display());
    }
    if !a.quiet {
        eprintln!(
            "convert: {body_count} тел(а), {triangles} треугольников, {source_units} → мм ×{unit_scale_to_mm}"
        );
        for (path, tris, size) in &written {
            eprintln!(
                "  {}: {tris} тр., {:.1}x{:.1}x{:.1} мм",
                path.display(),
                size[0],
                size[1],
                size[2]
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Предел числа пластин в одном пакете: защита от случайного манифеста.
const MAX_EXPORT_PLATES: usize = 64;

/// Объект пакета до записи: имя, слот экструдера и уже подготовленная геометрия.
struct PreparedObject {
    name: String,
    extruder: u8,
    mesh: Mesh,
}

struct PreparedPlate {
    name: String,
    objects: Vec<PreparedObject>,
}

/// Масштаб, сварка, чистка одного тела. `false` — тело выродилось и пропускается.
fn prepare_body(body: &mut Mesh, scale: f32, weld: Option<f32>) -> Result<bool> {
    if (scale - 1.0).abs() > f32::EPSILON {
        for v in &mut body.verts {
            *v *= scale;
        }
        body.validate()
            .context("неверные координаты после масштабирования")?;
    }
    let weld_tol = weld.unwrap_or_else(|| (body.diag() * 1e-6).clamp(1e-6, 1e-3));
    if weld_tol > 0.0 {
        body.weld(weld_tol);
    }
    body.drop_degenerate(1e-12);
    body.compact();
    Ok(!body.tris.is_empty())
}

/// Загрузка файла в объекты пакета. Имя: явное `base_name` или имя файла;
/// многотелый файл получает `_N` на каждое тело.
fn load_export_objects(
    path: &Path,
    base_name: Option<&str>,
    extruder: u8,
    scale: f32,
    weld: Option<f32>,
) -> Result<Vec<PreparedObject>> {
    let mesh::LoadedMesh { mut bodies, .. } = mesh::load(path)?;
    let stem = base_name
        .map(str::to_owned)
        .or_else(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned))
        .unwrap_or_else(|| "object".to_string());
    let total = bodies.len();
    let mut objects = Vec::with_capacity(total);
    for (index, body) in bodies.iter_mut().enumerate() {
        if !prepare_body(body, scale, weld)? {
            continue;
        }
        let name = if total == 1 {
            stem.clone()
        } else {
            format!("{stem}_{}", index + 1)
        };
        objects.push(PreparedObject {
            name,
            extruder,
            mesh: std::mem::take(body),
        });
    }
    Ok(objects)
}

fn resolve_job_path(base: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn run_export_3mf(a: ExportArgs) -> Result<ExitCode> {
    let project_settings = match &a.profile {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("чтение профиля {path:?}"))?;
            let value: serde_json::Value = serde_json::from_str(&text)
                .with_context(|| format!("профиль {path:?} не является JSON"))?;
            ensure!(
                value.is_object(),
                "профиль {path:?} должен быть JSON-объектом настроек"
            );
            Some(text.into_bytes())
        }
        None => None,
    };

    let mut plates: Vec<PreparedPlate> = Vec::new();
    if let Some(jobs_path) = &a.jobs {
        ensure!(
            a.plate_name.is_empty(),
            "--plate-name работает только вместе с --in: имена пластин берутся из задания"
        );
        let text = std::fs::read_to_string(jobs_path)
            .with_context(|| format!("чтение задания {jobs_path:?}"))?;
        let jobs: ExportJobs = serde_json::from_str(&text)
            .with_context(|| format!("неверный JSON задания {jobs_path:?}"))?;
        ensure!(!jobs.plates.is_empty(), "в задании нет пластин");
        ensure!(
            jobs.plates.len() <= MAX_EXPORT_PLATES,
            "в задании {} пластин, предел {MAX_EXPORT_PLATES}",
            jobs.plates.len()
        );
        let base = jobs_path.parent().unwrap_or_else(|| Path::new("."));
        for (index, plate) in jobs.plates.iter().enumerate() {
            ensure!(
                !plate.objects.is_empty(),
                "пластина {} не содержит объектов",
                index + 1
            );
            let name = plate.name.clone().unwrap_or_default();
            let mut prepared = PreparedPlate {
                name: name.clone(),
                objects: Vec::new(),
            };
            for object in &plate.objects {
                let extruder = object.extruder.unwrap_or(1);
                ensure!(
                    (1..=16).contains(&extruder),
                    "пластина {} ({name:?}): экструдер {extruder} вне диапазона 1..=16",
                    index + 1
                );
                let path = resolve_job_path(base, &object.path);
                let mut loaded =
                    load_export_objects(&path, object.name.as_deref(), extruder, a.scale, a.weld)
                        .with_context(|| {
                        format!("пластина {} ({name:?}), файл {:?}", index + 1, object.path)
                    })?;
                prepared.objects.append(&mut loaded);
            }
            ensure!(
                !prepared.objects.is_empty(),
                "пластина {} ({name:?}) пуста: все тела выродились",
                index + 1
            );
            plates.push(prepared);
        }
    } else {
        let mut prepared = PreparedPlate {
            name: a.plate_name.clone(),
            objects: Vec::new(),
        };
        for input in &a.inputs {
            let mut objects = load_export_objects(input, None, 1, a.scale, a.weld)?;
            prepared.objects.append(&mut objects);
        }
        ensure!(!prepared.objects.is_empty(), "во входе нет треугольников");
        plates.push(prepared);
    }

    let mut object_names = std::collections::HashSet::new();
    for plate in &plates {
        for object in &plate.objects {
            ensure!(
                object_names.insert(object.name.to_lowercase()),
                "дублирующееся имя объекта {:?}: Bambu Studio может склеить такие объекты",
                object.name
            );
        }
    }

    let export_plates: Vec<three_mf::ExportPlate<'_>> = plates
        .iter()
        .map(|plate| {
            let mut export_plate = three_mf::ExportPlate::new(plate.name.clone());
            for object in &plate.objects {
                export_plate.push(object.name.clone(), &object.mesh, object.extruder);
            }
            export_plate
        })
        .collect();
    three_mf::write_package(&a.output, &export_plates, project_settings.as_deref())?;

    println!("{}", a.output.display());
    if !a.quiet {
        let objects: usize = plates.iter().map(|plate| plate.objects.len()).sum();
        let triangles: usize = plates
            .iter()
            .flat_map(|plate| &plate.objects)
            .map(|object| object.mesh.tris.len())
            .sum();
        eprintln!(
            "export-3mf: пластин {}, объектов {}, треугольников {}, мм, профиль печати: {}",
            plates.len(),
            objects,
            triangles,
            if project_settings.is_some() {
                "встроен"
            } else {
                "нет (откроется с текущими настройками слайсера)"
            }
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Убирает Windows-префикс `\\?\`, который `canonicalize` добавляет к абсолютным
/// путям: в JSON-контракте и сообщениях об ошибках он только мешает клиентам.
fn plain_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

fn run_batch(a: BatchArgs) -> Result<ExitCode> {
    let manifest_path = plain_path(
        &a.manifest
            .canonicalize()
            .with_context(|| format!("нет манифеста {:?}", a.manifest))?,
    );
    let text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("чтение манифеста {manifest_path:?}"))?;
    let input: BatchInput = serde_json::from_str(&text)
        .with_context(|| format!("неверный JSON манифеста {manifest_path:?}"))?;
    if input.models.is_empty() {
        bail!("манифест не содержит моделей");
    }
    let base = manifest_path.parent().context("у манифеста нет каталога")?;
    std::fs::create_dir_all(&a.out_dir)
        .with_context(|| format!("создание каталога {:?}", a.out_dir))?;

    let mut items = Vec::with_capacity(input.models.len());
    let mut failed = 0usize;
    let mut printability_errors = 0usize;
    for (index, model) in input.models.iter().enumerate() {
        let path = {
            let p = Path::new(model);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                base.join(p)
            }
        };
        let args = CheckArgs {
            input: path.clone(),
            output: None,
            thin_map: None,
            options: a.options.clone(),
        };
        match analyse_check(&args, None) {
            Ok(report) => {
                let report_path = a.out_dir.join(format!("report-{index}.json"));
                let json = serialize_report(&report, a.options.compact)?;
                write_atomic(&report_path, json)
                    .with_context(|| format!("запись {:?}", report_path))?;
                if !report.printability.ok {
                    printability_errors += 1;
                }
                if !a.options.quiet {
                    eprintln!(
                        "[{}/{}] {} — {}",
                        index + 1,
                        input.models.len(),
                        path.display(),
                        if report.printability.ok {
                            "OK"
                        } else {
                            "НЕ ГОТОВО"
                        }
                    );
                }
                items.push(BatchItem {
                    index,
                    path: path.display().to_string(),
                    status: "ok".into(),
                    report_path: Some(report_path.display().to_string()),
                    error: None,
                    report: Some(report),
                });
            }
            Err(err) => {
                failed += 1;
                if !a.options.quiet {
                    eprintln!(
                        "[{}/{}] {} — ошибка: {err:#}",
                        index + 1,
                        input.models.len(),
                        path.display()
                    );
                }
                items.push(BatchItem {
                    index,
                    path: path.display().to_string(),
                    status: "error".into(),
                    report_path: None,
                    error: Some(format!("{err:#}")),
                    report: None,
                });
            }
        }
    }

    let manifest = BatchManifest {
        schema: "geo-engine/batch/v1".into(),
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        summary: BatchSummary {
            total: items.len(),
            analyzed: items.len() - failed,
            failed,
            printability_errors,
        },
        models: items,
    };
    let batch_path = a.out_dir.join("batch.json");
    let json = serialize_report(&manifest, a.options.compact)?;
    write_atomic(&batch_path, json).with_context(|| format!("запись {:?}", batch_path))?;
    if !a.options.quiet {
        eprintln!(
            "Итого: {}, анализировано {}, ошибок обработки {}, непечатаемых {}",
            batch_path.display(),
            manifest.summary.analyzed,
            manifest.summary.failed,
            manifest.summary.printability_errors
        );
    }
    if failed > 0 {
        Ok(ExitCode::FAILURE)
    } else if a.options.fail_on_error && printability_errors > 0 {
        Ok(ExitCode::from(3))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn run_sdf(a: SdfArgs) -> Result<ExitCode> {
    if !a.field_only && a.output.is_none() {
        bail!("укажите --out <FILE> или --field-only");
    }
    let t_all = Instant::now();
    let meta = std::fs::metadata(&a.input).with_context(|| format!("нет файла {:?}", a.input))?;
    let text = std::fs::read_to_string(&a.input)
        .with_context(|| format!("чтение спецификации {:?}", a.input))?;
    let spec: sdf::SdfSpec = serde_json::from_str(&text)
        .with_context(|| format!("неверный JSON спецификации {:?}", a.input))?;

    let t = Instant::now();
    let (field, applied) = sdf::build_field(&spec)?;
    let field_ms = t.elapsed().as_secs_f64() * 1000.0;

    let mut mesh_ms = 0.0;
    let mut write_ms = 0.0;
    let mut mesh_info = None;
    let mut output_path = None;
    // при извлечении сетки касание края уже отвергнуто внутри Field::mesh()
    let mut touches_border = false;

    if a.field_only {
        touches_border = field.touches_border();
    } else {
        let t = Instant::now();
        let mesh = field.mesh()?;
        sdf::ensure_single_part(&mesh, a.min_volume)?;
        mesh_ms = t.elapsed().as_secs_f64() * 1000.0;

        if let Some(out) = &a.output {
            let t = Instant::now();
            mesh::write_stl(out, &mesh)?;
            write_ms = t.elapsed().as_secs_f64() * 1000.0;
            output_path = Some(out.display().to_string());
        }

        let bbox = mesh.bbox();
        mesh_info = Some(SdfMeshInfo {
            vertices: mesh.verts.len(),
            triangles: mesh.tris.len(),
            bbox,
            size_mm: bbox.size,
            volume_mm3: mesh.signed_volume().abs(),
            surface_area_mm2: mesh.surface_area(),
        });
    }

    let report = SdfReport {
        schema: SDF_SCHEMA.to_string(),
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        spec: SdfSpecInfo {
            path: a.input.display().to_string(),
            bytes: meta.len(),
            step_mm: spec.step,
            bounds_mm: [spec.bounds.lo, spec.bounds.hi],
            operations: spec.ops.len(),
            min_part_volume_mm3: a.min_volume,
        },
        field: SdfFieldInfo {
            grid: field.n,
            points: field.points(),
            applied_operations: applied,
            touches_border,
        },
        mesh: mesh_info,
        output: output_path,
        timings_ms: SdfTimings {
            field: field_ms,
            mesh: mesh_ms,
            write: write_ms,
            total: t_all.elapsed().as_secs_f64() * 1000.0,
        },
    };

    let json = serialize_report(&report, a.compact)?;
    match &a.report {
        Some(p) => write_atomic(p, &json).with_context(|| format!("запись {p:?}"))?,
        None => println!("{json}"),
    }
    if !a.quiet {
        eprintln!();
        eprintln!("  спецификация {}", report.spec.path);
        eprintln!(
            "  поле {}x{}x{} = {} точек, шаг {:.3} мм, применено операций {}",
            report.field.grid[0],
            report.field.grid[1],
            report.field.grid[2],
            report.field.points,
            report.spec.step_mm,
            report.field.applied_operations
        );
        if let Some(m) = &report.mesh {
            eprintln!(
                "  сетка: {} вершин, {} треугольников, объём {:.1} мм³",
                m.vertices, m.triangles, m.volume_mm3
            );
        }
        if let Some(out) = &report.output {
            eprintln!("  STL: {out}");
        }
        eprintln!(
            "  время: поле {:.1} мс, сетка {:.1} мс, запись {:.1} мс",
            report.timings_ms.field, report.timings_ms.mesh, report.timings_ms.write
        );
        eprintln!();
    }
    Ok(ExitCode::SUCCESS)
}

fn print_summary(r: &Report) {
    let m = &r.mesh;
    eprintln!();
    eprintln!("  {} [{}]", r.input.path, r.input.format);
    eprintln!(
        "  тел {}, треугольников {}, вершин {} (после сварки {})",
        m.bodies, m.triangles, m.vertices, m.vertices_after_weld
    );
    eprintln!(
        "  габарит {:.2} x {:.2} x {:.2} мм, объём {:.1} мм³, площадь {:.1} мм²",
        m.size_mm[0], m.size_mm[1], m.size_mm[2], m.volume_mm3, m.surface_area_mm2
    );
    eprintln!(
        "  топология: {} | граничных {} | non-manifold {} | оболочек {}",
        if r.topology.closed {
            "замкнут"
        } else {
            "ОТКРЫТ"
        },
        r.topology.boundary_edges,
        r.topology.non_manifold_edges,
        r.topology.shells
    );
    if let Some(v) = r.thickness.min_mm {
        eprintln!(
            "  толщина: min {:.2} мм, медиана {:.2} мм, тоньше {:.1}% (порог {:.2})",
            v,
            r.thickness.median_mm.unwrap_or(0.0),
            r.thickness.thin_ratio * 100.0,
            r.thickness.threshold_mm
        );
    }
    if let Some(o) = &r.orientation
        && let Some(b) = &o.best
    {
        eprintln!(
            "  ориентация: {} | нависаний {:.0}% | высота {:.1} мм | score {:.3}",
            b.up_axis,
            b.overhang_ratio * 100.0,
            b.height_mm,
            b.score
        );
    }
    eprintln!(
        "  вердикт: {} (ошибок {}, предупреждений {})",
        if r.printability.ok {
            "OK"
        } else {
            "НЕ ГОТОВО"
        },
        r.printability.errors,
        r.printability.warnings
    );
    for i in &r.printability.issues {
        eprintln!("    [{:7}] {} — {}", i.severity, i.code, i.message);
    }
    eprintln!("  время: {:.1} мс всего", r.timings_ms.total);
    eprintln!();
}

fn run_bench(a: BenchArgs) -> Result<ExitCode> {
    let mut load_times = Vec::new();
    let mut full_times = Vec::new();
    let mut tris = 0;
    for _ in 0..a.iters {
        let t = Instant::now();
        let loaded = mesh::load(&a.input)?;
        load_times.push(t.elapsed().as_secs_f64() * 1000.0);
        tris = loaded.bodies.iter().map(|m| m.tris.len()).sum();

        let t = Instant::now();
        let mut bodies = loaded.bodies.clone();
        for m in &mut bodies {
            m.weld((m.diag() * 1e-6).clamp(1e-6, 1e-3));
            m.drop_degenerate(1e-12);
            m.compact();
        }
        let (_, inverted) = topology::analyse_bodies_flags(&bodies);
        let _ = thickness::analyse_bodies(
            &bodies,
            &inverted,
            &thickness::Params {
                min_wall: a.min_wall,
                samples_per_tri: 1,
            },
        )?;
        full_times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let stat = |v: &Vec<f64>| {
        let mut s = v.clone();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (s[0], s[s.len() / 2], *s.last().unwrap())
    };
    let (lmin, lmed, lmax) = stat(&load_times);
    let (fmin, fmed, fmax) = stat(&full_times);
    println!("треугольников: {tris}");
    println!("загрузка,  мс: min {lmin:.1}  med {lmed:.1}  max {lmax:.1}");
    println!("обработка, мс: min {fmin:.1}  med {fmed:.1}  max {fmax:.1}");
    Ok(ExitCode::SUCCESS)
}

fn self_test() -> Result<ExitCode> {
    let m = mesh::cube(10.0);
    let topo = topology::analyse(&m);
    let bvh = thickness::build_bvh(&m)?;
    let th = thickness::analyse(
        &m,
        &bvh,
        &thickness::Params {
            min_wall: 1.0,
            samples_per_tri: 1,
        },
        topo.inverted,
    );
    let o = orient::analyse(
        &m,
        &orient::Params {
            overhang_deg: 45.0,
            bed: [256.0, 256.0, 256.0],
            top_n: 3,
        },
    );
    println!("куб 10 мм:");
    println!("  объём {:.2} (ожидается 1000)", m.signed_volume());
    println!("  площадь {:.2} (ожидается 600)", m.surface_area());
    println!("  замкнут: {} (ожидается true)", topo.closed);
    println!("  толщина min: {:?} (ожидается ~10)", th.min_mm);
    println!(
        "  ориентаций: {}",
        o.alternatives.len() + o.best.is_some() as usize
    );
    assert!((m.signed_volume() - 1000.0).abs() < 1e-3);
    assert!(topo.closed);
    assert!((th.min_mm.expect("толщина куба") - 10.0).abs() < 0.5);
    assert!(o.best.expect("ориентация куба").fits_bed);
    println!("self-test: OK");
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bed_parser_accepts_supported_separators() {
        assert_eq!(parse_bed("256x256x250").unwrap(), [256.0, 256.0, 250.0]);
        assert_eq!(parse_bed("256, 256, 250").unwrap(), [256.0, 256.0, 250.0]);
    }

    #[test]
    fn bed_parser_rejects_invalid_values() {
        for value in [
            "256x256",
            "256x0x250",
            "256xNaNx250",
            "256xInfx250",
            "axbxc",
        ] {
            assert!(parse_bed(value).is_err(), "{value}");
        }
    }

    #[test]
    fn atomic_report_write_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        std::fs::write(&path, b"old").unwrap();
        write_atomic(&path, b"new report").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new report");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_atomic_report_write_keeps_destination_and_cleans_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("marker"), b"keep").unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        assert_eq!(std::fs::read(path.join("marker")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn numeric_parsers_enforce_domain() {
        for value in ["0", "-1", "NaN", "inf"] {
            assert!(parse_positive_f32(value).is_err(), "{value}");
        }
        assert!(parse_nonnegative_f32("0").is_ok());
        assert!(parse_nonnegative_f32("-0.1").is_err());
        assert!(parse_overhang("0").is_ok());
        assert!(parse_overhang("90").is_ok());
        assert!(parse_overhang("90.1").is_err());
        assert!(parse_ratio("0").is_ok());
        assert!(parse_ratio("1").is_ok());
        assert!(parse_ratio("1.01").is_err());
        assert!(parse_ratio("NaN").is_err());
    }
}
