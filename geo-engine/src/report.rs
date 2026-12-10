//! JSON-контракт отчёта. Схема версионируется: клиенты проверяют `schema`.

use crate::mesh::BBox;
use crate::orient::OrientationReport;
use crate::thickness::ThicknessReport;
use crate::topology::TopologyReport;
use serde::Serialize;

pub const SCHEMA: &str = "geo-engine/report/v1";
pub const SDF_SCHEMA: &str = "geo-engine/sdf/v1";
pub const THIN_MAP_SCHEMA: &str = "geo-engine/thin-map/v1";

/// Карта толщин по треугольникам исходного файла (для подсветки в UI).
#[derive(Debug, Serialize)]
pub struct ThinMap {
    pub schema: String,
    pub tool_version: String,
    pub input: Input,
    pub method: String,
    pub threshold_mm: f32,
    pub samples_per_tri: u32,
    pub bodies: Vec<ThinMapBody>,
}

#[derive(Debug, Serialize)]
pub struct ThinMapBody {
    pub body: usize,
    /// Число треугольников тела в исходном файле.
    pub triangles: usize,
    /// Толщина на треугольник, мм; null — вырожденный треугольник или
    /// луч не нашёл вторую стенку.
    pub values_mm: Vec<Option<f32>>,
    pub thin_triangles: usize,
}

#[derive(Debug, Serialize)]
pub struct SdfReport {
    pub schema: String,
    pub tool_version: String,
    pub spec: SdfSpecInfo,
    pub field: SdfFieldInfo,
    pub mesh: Option<SdfMeshInfo>,
    pub output: Option<String>,
    pub timings_ms: SdfTimings,
}

#[derive(Debug, Serialize)]
pub struct SdfSpecInfo {
    pub path: String,
    pub bytes: u64,
    pub step_mm: f32,
    pub bounds_mm: [[f32; 3]; 2],
    pub operations: usize,
    pub min_part_volume_mm3: f32,
}

#[derive(Debug, Serialize)]
pub struct SdfFieldInfo {
    pub grid: [usize; 3],
    pub points: usize,
    pub applied_operations: usize,
    pub touches_border: bool,
}

#[derive(Debug, Serialize)]
pub struct SdfMeshInfo {
    pub vertices: usize,
    pub triangles: usize,
    pub bbox: BBox,
    pub size_mm: [f32; 3],
    pub volume_mm3: f64,
    pub surface_area_mm2: f64,
}

#[derive(Debug, Default, Serialize)]
pub struct SdfTimings {
    pub field: f64,
    pub mesh: f64,
    pub write: f64,
    pub total: f64,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: String,
    pub tool_version: String,
    pub input: Input,
    pub mesh: MeshInfo,
    pub topology: TopologyReport,
    pub thickness: ThicknessReport,
    pub orientation: Option<OrientationReport>,
    pub printability: Printability,
    pub timings_ms: Timings,
}

#[derive(Debug, Serialize)]
pub struct BatchManifest {
    pub schema: String,
    pub tool_version: String,
    pub summary: BatchSummary,
    pub models: Vec<BatchItem>,
}

#[derive(Debug, Serialize)]
pub struct BatchSummary {
    pub total: usize,
    pub analyzed: usize,
    pub failed: usize,
    pub printability_errors: usize,
}

#[derive(Debug, Serialize)]
pub struct BatchItem {
    pub index: usize,
    pub path: String,
    /// ok — отчёт создан; error — чтение или обработка не удались.
    pub status: String,
    pub report_path: Option<String>,
    pub error: Option<String>,
    pub report: Option<Report>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Input {
    pub path: String,
    pub bytes: u64,
    pub format: String,
    pub units: String,
    pub source_units: String,
    pub unit_scale_to_mm: f32,
    pub scale_applied: f32,
}

#[derive(Debug, Serialize)]
pub struct MeshInfo {
    pub bodies: usize,
    pub vertices: usize,
    pub triangles: usize,
    pub vertices_after_weld: usize,
    pub bbox: BBox,
    pub size_mm: [f32; 3],
    pub volume_mm3: f64,
    pub surface_area_mm2: f64,
    pub center_of_mass: [f32; 3],
}

#[derive(Debug, Serialize)]
pub struct Printability {
    pub ok: bool,
    pub errors: usize,
    pub warnings: usize,
    pub issues: Vec<Issue>,
}

#[derive(Debug, Serialize, Clone)]
pub struct Issue {
    /// Машиночитаемый код: THIN_WALL, NOT_CLOSED, ...
    pub code: String,
    /// error | warning | info
    pub severity: String,
    pub message: String,
    pub hint: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Timings {
    pub load: f64,
    pub prepare: f64,
    pub topology: f64,
    pub thickness: f64,
    pub orientation: f64,
    pub total: f64,
}

impl Printability {
    pub fn new(issues: Vec<Issue>) -> Self {
        let errors = issues.iter().filter(|i| i.severity == "error").count();
        let warnings = issues.iter().filter(|i| i.severity == "warning").count();
        Self {
            ok: errors == 0,
            errors,
            warnings,
            issues,
        }
    }
}
