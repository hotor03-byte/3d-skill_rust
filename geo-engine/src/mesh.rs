//! Загрузка/сохранение мешей, базовая геометрия, сварка вершин.

use anyhow::{Context, Result, bail, ensure};
use parry3d::math::Vec3;
use rustc_hash::FxHashMap as HashMap;
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub verts: Vec<Vec3>,
    pub tris: Vec<[u32; 3]>,
}

#[derive(Clone, Debug, Default)]
pub struct LoadedMesh {
    pub bodies: Vec<Mesh>,
    pub source_units: String,
    pub unit_scale_to_mm: f32,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct BBox {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub size: [f32; 3],
    pub center: [f32; 3],
}

impl Mesh {
    #[allow(dead_code)]
    pub fn vert(&self, i: u32) -> Vec3 {
        self.verts[i as usize]
    }

    pub fn tri(&self, i: usize) -> [Vec3; 3] {
        let t = self.tris[i];
        [
            self.verts[t[0] as usize],
            self.verts[t[1] as usize],
            self.verts[t[2] as usize],
        ]
    }

    #[allow(dead_code)]
    pub fn from_vertices_and_tris(verts: Vec<Vec3>, tris: Vec<[u32; 3]>) -> Self {
        Self { verts, tris }
    }

    pub fn combine(bodies: &[Mesh]) -> Self {
        let vertex_count = bodies.iter().map(|m| m.verts.len()).sum();
        let triangle_count = bodies.iter().map(|m| m.tris.len()).sum();
        let mut result = Self {
            verts: Vec::with_capacity(vertex_count),
            tris: Vec::with_capacity(triangle_count),
        };
        for body in bodies {
            let base = result.verts.len() as u32;
            result.verts.extend_from_slice(&body.verts);
            result.tris.extend(
                body.tris
                    .iter()
                    .map(|t| [base + t[0], base + t[1], base + t[2]]),
            );
        }
        result
    }

    pub fn bbox(&self) -> BBox {
        if self.verts.is_empty() {
            return BBox {
                min: [0.0; 3],
                max: [0.0; 3],
                size: [0.0; 3],
                center: [0.0; 3],
            };
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for v in &self.verts {
            min = min.min(*v);
            max = max.max(*v);
        }
        BBox {
            min: min.to_array(),
            max: max.to_array(),
            size: (max - min).to_array(),
            center: ((max + min) * 0.5).to_array(),
        }
    }

    /// Диагональ габарита — удобная единица для допусков.
    pub fn diag(&self) -> f32 {
        let s = self.bbox().size;
        (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt()
    }

    pub fn surface_area(&self) -> f64 {
        let mut a = 0.0f64;
        for i in 0..self.tris.len() {
            let [p0, p1, p2] = self.tri(i);
            a += 0.5 * (p1 - p0).cross(p2 - p0).length() as f64;
        }
        a
    }

    /// Знаковый объём через тетраэдры (a, b, c, опорная точка).
    /// Положительный — нормали смотрят наружу (при правой системе координат).
    pub fn signed_volume(&self) -> f64 {
        self.volume_moments().0
    }

    /// Центр масс объёма (а не поверхности).
    pub fn center_of_mass(&self) -> Vec3 {
        let (vol, acc, origin) = self.volume_moments();
        if !vol.is_finite() || vol.abs() < 1e-12 {
            return self.bbox_center();
        }
        let com = [
            origin[0] + acc[0] / vol,
            origin[1] + acc[1] / vol,
            origin[2] + acc[2] / vol,
        ];
        if !com.iter().all(|v| v.is_finite()) {
            return self.bbox_center();
        }
        Vec3::new(com[0] as f32, com[1] as f32, com[2] as f32)
    }

    /// Знаковый объём и взвешенная сумма центров тетраэдров относительно центра
    /// габарита, всё в f64.
    ///
    /// Опорная точка — не начало координат: на моделях, далёких от нуля, сумма
    /// тетраэдров в f32 теряет точность (центр масс врал на сотни миллиметров
    /// уже при смещении 1e6 мм).
    fn volume_moments(&self) -> (f64, [f64; 3], [f64; 3]) {
        let c = self.bbox().center;
        let origin = [c[0] as f64, c[1] as f64, c[2] as f64];
        let mut vol = 0.0f64;
        let mut acc = [0.0f64; 3];
        for i in 0..self.tris.len() {
            let [a, b, c] = self.tri(i);
            let a = [
                a.x as f64 - origin[0],
                a.y as f64 - origin[1],
                a.z as f64 - origin[2],
            ];
            let b = [
                b.x as f64 - origin[0],
                b.y as f64 - origin[1],
                b.z as f64 - origin[2],
            ];
            let c = [
                c.x as f64 - origin[0],
                c.y as f64 - origin[1],
                c.z as f64 - origin[2],
            ];
            let v = (a[0] * (b[1] * c[2] - b[2] * c[1])
                + a[1] * (b[2] * c[0] - b[0] * c[2])
                + a[2] * (b[0] * c[1] - b[1] * c[0]))
                / 6.0;
            vol += v;
            for k in 0..3 {
                acc[k] += (a[k] + b[k] + c[k]) * 0.25 * v;
            }
        }
        (vol, acc, origin)
    }

    fn bbox_center(&self) -> Vec3 {
        Vec3::from_array(self.bbox().center)
    }

    /// Сварка вершин по сетке с шагом `tol`. Для STL это ключевая операция:
    /// формат хранит каждую вершину по три раза на каждый треугольник.
    ///
    /// Сетка строится от минимальной вершины габарита, а ключ — биты округлённого
    /// f64. Так сварка не насыщает целочисленный ключ на далёких от нуля моделях
    /// (раньше весь меш молча слипался в одну вершину).
    pub fn weld(&mut self, tol: f32) {
        if self.verts.is_empty() || tol <= 0.0 {
            return;
        }
        let inv = 1.0 / tol as f64;
        let min = self.bbox().min;
        let origin = [min[0] as f64, min[1] as f64, min[2] as f64];
        let mut map: HashMap<[u64; 3], u32> = HashMap::default();
        map.reserve(self.verts.len());
        let mut new_verts: Vec<Vec3> = Vec::with_capacity(self.verts.len());
        let mut remap: Vec<u32> = Vec::with_capacity(self.verts.len());

        for v in &self.verts {
            let key = [
                (((v.x as f64 - origin[0]) * inv).round() + 0.0).to_bits(),
                (((v.y as f64 - origin[1]) * inv).round() + 0.0).to_bits(),
                (((v.z as f64 - origin[2]) * inv).round() + 0.0).to_bits(),
            ];
            let idx = *map.entry(key).or_insert_with(|| {
                new_verts.push(*v);
                (new_verts.len() - 1) as u32
            });
            remap.push(idx);
        }
        for t in &mut self.tris {
            t[0] = remap[t[0] as usize];
            t[1] = remap[t[1] as usize];
            t[2] = remap[t[2] as usize];
        }
        self.verts = new_verts;
    }

    /// Удаляет вырожденные треугольники (нулевая площадь / совпавшие индексы).
    pub fn drop_degenerate(&mut self, area_eps: f64) -> usize {
        let before = self.tris.len();
        let mut keep: Vec<[u32; 3]> = Vec::with_capacity(before);
        for i in 0..before {
            let t = self.tris[i];
            if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
                continue;
            }
            let [p0, p1, p2] = self.tri(i);
            let a = 0.5 * (p1 - p0).cross(p2 - p0).length() as f64;
            if a <= area_eps {
                continue;
            }
            keep.push(t);
        }
        self.tris = keep;
        before - self.tris.len()
    }

    /// Убирает неиспользуемые вершины (после drop_degenerate).
    pub fn compact(&mut self) {
        let mut used = vec![false; self.verts.len()];
        for t in &self.tris {
            for &i in t {
                used[i as usize] = true;
            }
        }
        let mut remap = vec![u32::MAX; self.verts.len()];
        let mut nv = Vec::with_capacity(self.verts.len());
        for (i, &u) in used.iter().enumerate() {
            if u {
                remap[i] = nv.len() as u32;
                nv.push(self.verts[i]);
            }
        }
        for t in &mut self.tris {
            for i in t.iter_mut() {
                *i = remap[*i as usize];
            }
        }
        self.verts = nv;
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(!self.verts.is_empty(), "меш не содержит вершин");
        ensure!(!self.tris.is_empty(), "меш не содержит треугольников");
        for (i, v) in self.verts.iter().enumerate() {
            ensure!(
                v.x.is_finite() && v.y.is_finite() && v.z.is_finite(),
                "вершина {i} содержит NaN/Infinity"
            );
        }
        for (i, t) in self.tris.iter().enumerate() {
            for &index in t {
                ensure!(
                    (index as usize) < self.verts.len(),
                    "треугольник {i} ссылается на отсутствующую вершину {index}"
                );
            }
        }
        Ok(())
    }
}

pub fn load(path: &Path) -> Result<LoadedMesh> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let loaded = match ext.as_str() {
        "stl" => LoadedMesh {
            bodies: vec![load_stl(path)?],
            source_units: "unspecified".into(),
            unit_scale_to_mm: 1.0,
        },
        "obj" => LoadedMesh {
            bodies: load_obj(path)?,
            source_units: "unspecified".into(),
            unit_scale_to_mm: 1.0,
        },
        "3mf" => crate::three_mf::load(path)?,
        "glb" | "gltf" => crate::glb::load(path)?,
        other => {
            bail!("неподдерживаемый формат: .{other} (поддерживаются STL, OBJ, 3MF, GLB и glTF)")
        }
    };
    ensure!(!loaded.bodies.is_empty(), "файл не содержит мешей");
    for body in &loaded.bodies {
        body.validate()?;
    }
    Ok(loaded)
}

/// Бинарная запись STL. Нормали считаются по геометрии треугольника.
pub fn write_stl(path: &Path, mesh: &Mesh) -> Result<()> {
    let triangles: Vec<stl_io::Triangle> = (0..mesh.tris.len())
        .map(|i| {
            let [a, b, c] = mesh.tri(i);
            let n = (b - a).cross(c - a);
            let len = n.length();
            let normal = if len > 1e-12 { n / len } else { Vec3::ZERO };
            stl_io::Triangle {
                normal: stl_io::Normal::new(normal.to_array()),
                vertices: [
                    stl_io::Vertex::new(a.to_array()),
                    stl_io::Vertex::new(b.to_array()),
                    stl_io::Vertex::new(c.to_array()),
                ],
            }
        })
        .collect();
    let mut file = std::fs::File::create(path).with_context(|| format!("создание {path:?}"))?;
    stl_io::write_stl(&mut file, triangles.iter())
        .with_context(|| format!("запись STL {path:?}"))?;
    Ok(())
}

fn load_stl(path: &Path) -> Result<Mesh> {
    let mut f = std::fs::File::open(path).with_context(|| format!("открытие {path:?}"))?;
    let m = stl_io::read_stl(&mut f).with_context(|| format!("разбор STL {path:?}"))?;
    let verts: Vec<Vec3> = m
        .vertices
        .iter()
        .map(|v| Vec3::new(v[0], v[1], v[2]))
        .collect();
    let tris: Vec<[u32; 3]> = m
        .faces
        .iter()
        .map(|t| {
            [
                t.vertices[0] as u32,
                t.vertices[1] as u32,
                t.vertices[2] as u32,
            ]
        })
        .collect();
    Ok(Mesh { verts, tris })
}

fn load_obj(path: &Path) -> Result<Vec<Mesh>> {
    let (models, _mats) = tobj::load_obj(path, &tobj::GPU_LOAD_OPTIONS)
        .with_context(|| format!("разбор OBJ {path:?}"))?;
    let mut bodies = Vec::with_capacity(models.len());
    for model in &models {
        let mut verts: Vec<Vec3> = Vec::new();
        let mut tris: Vec<[u32; 3]> = Vec::new();
        let p = &model.mesh.positions;
        for i in (0..p.len()).step_by(3) {
            verts.push(Vec3::new(p[i], p[i + 1], p[i + 2]));
        }
        for i in (0..model.mesh.indices.len()).step_by(3) {
            tris.push([
                model.mesh.indices[i],
                model.mesh.indices[i + 1],
                model.mesh.indices[i + 2],
            ]);
        }
        bodies.push(Mesh { verts, tris });
    }
    Ok(bodies)
}

/// Быстрый билдер куба — нужен для тестов и `--self-test`.
pub fn cube(size: f32) -> Mesh {
    let h = size / 2.0;
    let p = [
        Vec3::new(-h, -h, -h),
        Vec3::new(h, -h, -h),
        Vec3::new(h, h, -h),
        Vec3::new(-h, h, -h),
        Vec3::new(-h, -h, h),
        Vec3::new(h, -h, h),
        Vec3::new(h, h, h),
        Vec3::new(-h, h, h),
    ];
    // против часовой стрелки, наружу
    let f: [[usize; 3]; 12] = [
        [0, 2, 1],
        [0, 3, 2], // низ (-Z)
        [4, 5, 6],
        [4, 6, 7], // верх (+Z)
        [0, 1, 5],
        [0, 5, 4], // перед (-Y)
        [2, 3, 7],
        [2, 7, 6], // зад (+Y)
        [1, 2, 6],
        [1, 6, 5], // право (+X)
        [3, 0, 4],
        [3, 4, 7], // лево (-X)
    ];
    Mesh {
        verts: p.to_vec(),
        tris: f
            .iter()
            .map(|t| [t[0] as u32, t[1] as u32, t[2] as u32])
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_volume_and_area() {
        let m = cube(10.0);
        assert!(
            (m.signed_volume() - 1000.0).abs() < 1e-3,
            "volume {}",
            m.signed_volume()
        );
        assert!((m.surface_area() - 600.0).abs() < 1e-3);
    }

    #[test]
    fn weld_collapses_duplicates() {
        let mut m = cube(10.0);
        // раздуваем меш до STL-подобного: каждая вершина своя
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        for t in &m.tris {
            let base = verts.len() as u32;
            for &i in t {
                verts.push(m.verts[i as usize]);
            }
            tris.push([base, base + 1, base + 2]);
        }
        m.verts = verts;
        m.tris = tris;
        assert_eq!(m.verts.len(), 36);
        m.weld(1e-4);
        assert_eq!(m.verts.len(), 8);
        assert!((m.signed_volume() - 1000.0).abs() < 1e-3);
    }

    #[test]
    fn validation_rejects_non_finite_vertices() {
        let mut m = cube(10.0);
        m.verts[0].x = f32::NAN;
        assert!(m.validate().is_err());
    }

    #[test]
    fn validation_rejects_invalid_indices() {
        let mut m = cube(10.0);
        m.tris[0][0] = 99;
        assert!(m.validate().is_err());
    }

    #[test]
    fn volume_and_centroid_survive_far_from_origin() {
        let mut m = cube(10.0);
        for vertex in &mut m.verts {
            vertex.x += 1.0e6;
            vertex.y -= 2.0e6;
        }
        // в f32 на таких координатах шаг ≈0.125 мм, и наивная сумма теряет объём
        assert!(
            (m.signed_volume() - 1000.0).abs() < 1.0,
            "volume {}",
            m.signed_volume()
        );
        // cube() центрирован в нуле, поэтому центр масс совпадает с переносом
        let center = m.center_of_mass();
        assert!(
            (center.x - 1.0e6).abs() < 1.0 && (center.y + 2.0e6).abs() < 1.0,
            "центр {center:?}"
        );
    }

    #[test]
    fn weld_is_stable_far_from_origin() {
        let mut m = cube(10.0);
        for vertex in &mut m.verts {
            vertex.x += 1.0e6;
        }
        // раздуваем меш до STL-подобного: каждая вершина своя
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        for t in &m.tris {
            let base = verts.len() as u32;
            for &i in t {
                verts.push(m.verts[i as usize]);
            }
            tris.push([base, base + 1, base + 2]);
        }
        m.verts = verts;
        m.tris = tris;
        m.weld(1e-4);
        assert_eq!(m.verts.len(), 8, "сварка не должна дробить вершины");
        assert!((m.signed_volume() - 1000.0).abs() < 1.0);
    }
}
