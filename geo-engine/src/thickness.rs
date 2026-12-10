//! Толщина стенок через трассировку лучей по BVH.
//!
//! Метод: из центра каждого треугольника пускаем луч внутрь модели
//! (против нормали) и берём расстояние до первой поверхности. Для
//! замкнутого меша это и есть локальная толщина стенки в данной точке.

use crate::mesh::Mesh;
use anyhow::{Context, Result};
use parry3d::math::{Pose3, Vec3};
use parry3d::query::{Ray, RayCast};
use parry3d::shape::TriMesh;
use rayon::prelude::*;

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct ThicknessReport {
    pub method: String,
    pub samples: usize,
    pub hits: usize,
    /// Луч не нашёл вторую стенку (открытый меш / бесконечная деталь).
    pub misses: usize,
    pub min_mm: Option<f32>,
    pub p01_mm: Option<f32>,
    pub p05_mm: Option<f32>,
    pub median_mm: Option<f32>,
    pub mean_mm: Option<f32>,
    /// Точек тоньше порога.
    pub thin_samples: usize,
    /// Доля точек тоньше порога.
    pub thin_ratio: f32,
    pub threshold_mm: f32,
    /// Гистограмма по 10 бакетам от 0 до 2*threshold (для отчётов и UI).
    pub histogram: Vec<u32>,
}

pub struct Params {
    pub min_wall: f32,
    /// Сколько лучей на треугольник (1 = только центр, >1 — стратифицированно).
    pub samples_per_tri: u32,
}

/// Строит BVH один раз — он нужен и толщине, и ориентации.
pub fn build_bvh(mesh: &Mesh) -> Result<TriMesh> {
    TriMesh::new(mesh.verts.clone(), mesh.tris.clone())
        .map_err(|e| anyhow::anyhow!("BVH: {e:?}"))
        .context("не удалось построить TriMesh (проверьте индексы)")
}

/// Смещение начала луча внутрь тела.
///
/// Кроме диагонали учитывает удалённость модели от начала координат: на
/// координатах 1e4 мм шаг f32 (≈1e-3 мм) съедает смещение `diag*1e-5`, луч
/// стартует ровно на грани и даёт ложную нулевую толщину.
fn ray_eps(mesh: &Mesh) -> f32 {
    let coord = mesh
        .verts
        .iter()
        .fold(0.0f32, |acc, v| acc.max(v.abs().max_element()));
    (mesh.diag() * 1e-5)
        .max(coord * f32::EPSILON * 4.0)
        .max(1e-6)
}

pub fn analyse(mesh: &Mesh, bvh: &TriMesh, p: &Params, inverted: bool) -> ThicknessReport {
    summarise(measure(mesh, bvh, p, inverted), p)
}

pub fn analyse_bodies(bodies: &[Mesh], inverted: &[bool], p: &Params) -> Result<ThicknessReport> {
    let mut results = Vec::new();
    for (index, mesh) in bodies.iter().enumerate() {
        if mesh.tris.is_empty() {
            continue; // тело полностью выродилось после чистки — замерять нечего
        }
        let bvh = build_bvh(mesh)?;
        results.extend(measure(
            mesh,
            &bvh,
            p,
            inverted.get(index).copied().unwrap_or(false),
        ));
    }
    Ok(summarise(results, p))
}

/// Толщина на каждый треугольник: минимум по лучам этого треугольника.
///
/// Порядок совпадает с порядком треугольников в `mesh`. `None` — вырожденный
/// треугольник или луч не нашёл вторую стенку.
pub fn per_triangle(mesh: &Mesh, bvh: &TriMesh, p: &Params, inverted: bool) -> Vec<Option<f32>> {
    let eps = ray_eps(mesh);
    let max_toi = mesh.diag() * 4.0;
    let spf = p.samples_per_tri.max(1) as usize;
    (0..mesh.tris.len())
        .into_par_iter()
        .map(|fi| {
            let [a, b, c] = mesh.tri(fi);
            let n = (b - a).cross(c - a);
            let len = n.length();
            if len < 1e-12 {
                return None;
            }
            let n = n / len;
            // Внутрь материала: против нормали, а у вывернутого тела — по нормали.
            let dir = if inverted { n } else { -n };
            let mut best: Option<f32> = None;
            for k in 0..spf {
                let origin = sample_point(a, b, c, k, spf) + dir * eps;
                let ray = Ray::new(origin, dir);
                if let Some(hit) =
                    bvh.cast_ray_and_get_normal(&Pose3::IDENTITY, &ray, max_toi, true)
                {
                    let value = hit.time_of_impact + eps;
                    best = Some(match best {
                        Some(v) => v.min(value),
                        None => value,
                    });
                }
            }
            best
        })
        .collect()
}

fn measure(mesh: &Mesh, bvh: &TriMesh, p: &Params, inverted: bool) -> Vec<Option<f32>> {
    let eps = ray_eps(mesh);
    let max_toi = mesh.diag() * 4.0;
    let spf = p.samples_per_tri.max(1) as usize;
    (0..mesh.tris.len())
        .into_par_iter()
        .flat_map_iter(|fi| {
            let [a, b, c] = mesh.tri(fi);
            let n = (b - a).cross(c - a);
            let len = n.length();
            if len < 1e-12 {
                // вырожденная грань даёт столько же «промахов», сколько и обычная
                return vec![None; spf].into_iter();
            }
            let n = n / len;
            let dir = if inverted { n } else { -n };
            (0..spf)
                .map(|k| {
                    let origin = sample_point(a, b, c, k, spf) + dir * eps;
                    let ray = Ray::new(origin, dir);
                    bvh.cast_ray_and_get_normal(&Pose3::IDENTITY, &ray, max_toi, true)
                        .map(|h| h.time_of_impact + eps)
                })
                .collect::<Vec<_>>()
                .into_iter()
        })
        .collect()
}

fn summarise(results: Vec<Option<f32>>, p: &Params) -> ThicknessReport {
    let mut vals: Vec<f32> = results.iter().filter_map(|value| *value).collect();
    let hits = vals.len();
    let misses = results.len() - hits;
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let thin_samples = vals.iter().filter(|&&v| v < p.min_wall).count();
    let pct = |q: f32| -> Option<f32> {
        if vals.is_empty() {
            return None;
        }
        let i = ((vals.len() as f32 - 1.0) * q).round() as usize;
        Some(vals[i])
    };
    let mean = if vals.is_empty() {
        None
    } else {
        Some((vals.iter().map(|&v| v as f64).sum::<f64>() / vals.len() as f64) as f32)
    };

    // гистограмма: 10 бакетов от 0 до 2*min_wall
    let hi = (p.min_wall * 2.0).max(1e-3);
    let mut hist = vec![0u32; 10];
    for v in &vals {
        let b = ((v / hi) * 10.0).floor() as isize;
        let b = b.clamp(0, 9) as usize;
        hist[b] += 1;
    }

    ThicknessReport {
        method: "raycast-inward-bvh".into(),
        samples: results.len(),
        hits,
        misses,
        min_mm: vals.first().copied(),
        p01_mm: pct(0.01),
        p05_mm: pct(0.05),
        median_mm: pct(0.5),
        mean_mm: mean,
        thin_samples,
        thin_ratio: if hits == 0 {
            0.0
        } else {
            thin_samples as f32 / hits as f32
        },
        threshold_mm: p.min_wall,
        histogram: hist,
    }
}

/// Стратифицированная точка внутри треугольника.
fn sample_point(a: Vec3, b: Vec3, c: Vec3, k: usize, n: usize) -> Vec3 {
    if n <= 1 {
        return (a + b + c) / 3.0;
    }
    // детерминированная сетка по барицентрическим координатам
    let k = k as f32;
    let u = ((k * 0.618_034) % 1.0) * 0.8 + 0.1;
    let v = ((k * 0.754_877 + 0.31) % 1.0) * 0.8 + 0.1;
    let (u, v) = if u + v > 1.0 {
        (1.0 - u, 1.0 - v)
    } else {
        (u, v)
    };
    a + (b - a) * u + (c - a) * v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::cube;

    #[test]
    fn cube_thickness_equals_size() {
        let m = cube(10.0);
        let bvh = build_bvh(&m).unwrap();
        let r = analyse(
            &m,
            &bvh,
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
            false,
        );
        let min = r.min_mm.unwrap();
        // из центра грани внутрь — ровно 10 мм
        assert!((min - 10.0).abs() < 0.5, "min thickness {min}");
        assert_eq!(r.thin_samples, 0);
        assert_eq!(r.samples, 12);
    }

    #[test]
    fn far_from_origin_cube_has_no_false_zero_thickness() {
        let mut m = cube(10.0);
        for vertex in &mut m.verts {
            vertex.x += 1.0e6;
        }
        let bvh = build_bvh(&m).unwrap();
        let r = analyse(
            &m,
            &bvh,
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
            false,
        );
        let min = r.min_mm.unwrap();
        assert!((min - 10.0).abs() < 0.5, "min thickness {min}");
        assert_eq!(r.thin_samples, 0);
    }

    #[test]
    fn inverted_body_is_measured_along_its_own_normals() {
        let mut m = cube(10.0);
        for t in &mut m.tris {
            t.swap(1, 2);
        }
        let bvh = build_bvh(&m).unwrap();
        let r = analyse(
            &m,
            &bvh,
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
            true,
        );
        assert_eq!(r.misses, 0);
        assert!((r.min_mm.unwrap() - 10.0).abs() < 0.5);
    }

    #[test]
    fn empty_body_is_skipped() {
        let empty = Mesh::default();
        let r = analyse_bodies(
            &[empty, cube(10.0)],
            &[false, false],
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
        )
        .unwrap();
        assert_eq!(r.samples, 12);
        assert!(r.min_mm.unwrap() > 9.5);
    }

    #[test]
    fn thin_plate_detected() {
        let m = crate::mesh::Mesh::from_vertices_and_tris(
            vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(20.0, 0.0, 0.0),
                Vec3::new(20.0, 20.0, 0.0),
                Vec3::new(0.0, 20.0, 0.0),
                Vec3::new(0.0, 0.0, 0.5),
                Vec3::new(20.0, 0.0, 0.5),
                Vec3::new(20.0, 20.0, 0.5),
                Vec3::new(0.0, 20.0, 0.5),
            ],
            vec![
                [0, 2, 1],
                [0, 3, 2],
                [4, 5, 6],
                [4, 6, 7],
                [0, 1, 5],
                [0, 5, 4],
                [2, 3, 7],
                [2, 7, 6],
                [1, 2, 6],
                [1, 6, 5],
                [3, 0, 4],
                [3, 4, 7],
            ],
        );
        let bvh = build_bvh(&m).unwrap();
        let r = analyse(
            &m,
            &bvh,
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
            false,
        );
        assert!(r.thin_samples > 0, "тонкая пластина должна ловиться");
        assert!(r.min_mm.unwrap() < 1.0);
    }

    #[test]
    fn per_triangle_matches_triangle_count() {
        let m = cube(10.0);
        let bvh = build_bvh(&m).unwrap();
        let vals = per_triangle(
            &m,
            &bvh,
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
            false,
        );
        assert_eq!(vals.len(), m.tris.len());
        for v in vals {
            assert!((v.unwrap() - 10.0).abs() < 0.5);
        }
    }

    #[test]
    fn per_triangle_keeps_degenerate_as_none() {
        let mut m = cube(10.0);
        m.tris.push([0, 0, 1]);
        let bvh = build_bvh(&m).unwrap();
        let vals = per_triangle(
            &m,
            &bvh,
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
            false,
        );
        assert_eq!(vals.len(), m.tris.len());
        assert!(vals[12].is_none());
    }

    #[test]
    fn touching_bodies_do_not_create_zero_thickness() {
        let first = cube(10.0);
        let mut second = cube(10.0);
        for vertex in &mut second.verts {
            vertex.x += 10.0;
        }
        let r = analyse_bodies(
            &[first, second],
            &[false, false],
            &Params {
                min_wall: 1.0,
                samples_per_tri: 1,
            },
        )
        .unwrap();
        assert!(r.min_mm.unwrap() > 9.5);
        assert_eq!(r.thin_samples, 0);
    }
}
