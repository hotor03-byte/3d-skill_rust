//! Анализ нависаний и подбор ориентации на столе печати.
//!
//! Перебираем 24 осевые ориентации (6 вариантов «вниз» × 4 поворота вокруг оси),
//! для каждой считаем площадь нависаний, габарит и вписывание в стол.

use crate::mesh::{BBox, Mesh};
use parry3d::math::{Mat3, Vec3};

#[derive(Clone, Debug, serde::Serialize)]
pub struct OrientationOption {
    /// Куда смотрит «верх» модели в её исходной системе, например "+Z".
    pub up_axis: String,
    /// Новые оси в исходных координатах: строка i - i-я ось.
    /// Поворот геометрии - транспонирование этой матрицы: p' = M^T p.
    pub matrix: [[f32; 3]; 3],
    pub size_mm: [f32; 3],
    pub height_mm: f32,
    pub footprint_mm2: f32,
    pub overhang_area_mm2: f32,
    pub overhang_ratio: f32,
    pub fits_bed: bool,
    /// Чем меньше, тем лучше (0 — идеально).
    pub score: f32,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct OrientationReport {
    pub overhang_angle_deg: f32,
    pub bed_mm: [f32; 3],
    pub total_area_mm2: f32,
    /// Площадь нависаний в исходной ориентации.
    pub current_overhang_area_mm2: f32,
    pub current_overhang_ratio: f32,
    pub best: Option<OrientationOption>,
    pub alternatives: Vec<OrientationOption>,
}

pub struct Params {
    pub overhang_deg: f32,
    pub bed: [f32; 3],
    pub top_n: usize,
}

/// 24 ортогональные матрицы с det = +1.
fn orientations() -> Vec<(String, Mat3)> {
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    let names = ["X", "Y", "Z"];
    let mut out = Vec::new();
    for (uz, &zdir) in axes.iter().enumerate() {
        for sz in [1.0f32, -1.0] {
            let z = zdir * sz;
            for (ux, &xdir) in axes.iter().enumerate() {
                if ux == uz {
                    continue;
                }
                for sx in [1.0f32, -1.0] {
                    let x = xdir * sx;
                    let y = z.cross(x); // правая тройка
                    let m = Mat3::from_cols(x, y, z);
                    let label = format!("up {}{}", if sz > 0.0 { "+" } else { "-" }, names[uz]);
                    out.push((label, m));
                }
            }
        }
    }
    debug_assert_eq!(out.len(), 24);
    out
}

fn transform_bbox(b: &BBox, m: &Mat3) -> ([f32; 3], [f32; 3]) {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let c = Vec3::new(
            if i & 1 == 0 { b.min[0] } else { b.max[0] },
            if i & 2 == 0 { b.min[1] } else { b.max[1] },
            if i & 4 == 0 { b.min[2] } else { b.max[2] },
        );
        let t = *m * c;
        min = min.min(t);
        max = max.max(t);
    }
    (min.to_array(), (max - min).to_array())
}

pub fn analyse(mesh: &Mesh, p: &Params) -> OrientationReport {
    let total_area = mesh.surface_area() as f32;
    let limit = p.overhang_deg.to_radians().cos();
    // Допуск по Z, чтобы нижняя грань считалась лежащей на столе.
    let bed_eps = (mesh.diag() * 1e-4).max(1e-5);

    // площадь нависаний для данной матрицы и уровня стола
    let overhang_area = |m: &Mat3, bed_z: f32| -> f32 {
        let mut acc = 0.0f32;
        for i in 0..mesh.tris.len() {
            let [a, b, c] = mesh.tri(i);
            let (a, b, c) = (*m * a, *m * b, *m * c);
            let n = (b - a).cross(c - a);
            let len = n.length();
            if len < 1e-12 {
                continue;
            }
            let n = n / len;
            // смотрит вниз и достаточно горизонтальна → нужна поддержка
            if n.z < 0.0 && -n.z >= limit {
                // грань лежит на столе: её держит стол, поддержка не нужна
                if a.z <= bed_z + bed_eps && b.z <= bed_z + bed_eps && c.z <= bed_z + bed_eps {
                    continue;
                }
                acc += 0.5 * len;
            }
        }
        acc
    };

    let ident = Mat3::IDENTITY;
    let bbox = mesh.bbox();
    let (cur_min, _) = transform_bbox(&bbox, &ident);
    let cur_area = overhang_area(&ident, cur_min[2]);
    let max_extent = bbox.size.iter().cloned().fold(0.0f32, f32::max).max(1e-6);

    let mut all: Vec<OrientationOption> = Vec::with_capacity(24);
    for (label, m) in orientations() {
        let (tmin, size) = transform_bbox(&bbox, &m);
        let area = overhang_area(&m, tmin[2]);
        let ratio = if total_area > 0.0 {
            area / total_area
        } else {
            0.0
        };
        let footprint = size[0] * size[1];
        let height = size[2];
        let fits = size[0] <= p.bed[0] && size[1] <= p.bed[1] && height <= p.bed[2];
        let score = 0.65 * ratio
            + 0.25 * (height / max_extent)
            + 0.10 * (footprint / (p.bed[0] * p.bed[1]).max(1.0))
            + if fits { 0.0 } else { 10.0 };
        all.push(OrientationOption {
            up_axis: label,
            matrix: [
                [m.x_axis.x, m.x_axis.y, m.x_axis.z],
                [m.y_axis.x, m.y_axis.y, m.y_axis.z],
                [m.z_axis.x, m.z_axis.y, m.z_axis.z],
            ],
            size_mm: size,
            height_mm: height,
            footprint_mm2: footprint,
            overhang_area_mm2: area,
            overhang_ratio: ratio,
            fits_bed: fits,
            score,
        });
    }
    all.sort_by(|a, b| {
        a.score
            .partial_cmp(&b.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let best = all.first().cloned();
    let alternatives = all
        .iter()
        .skip(1)
        .take(p.top_n.saturating_sub(1))
        .cloned()
        .collect();

    OrientationReport {
        overhang_angle_deg: p.overhang_deg,
        bed_mm: p.bed,
        total_area_mm2: total_area,
        current_overhang_area_mm2: cur_area,
        current_overhang_ratio: if total_area > 0.0 {
            cur_area / total_area
        } else {
            0.0
        },
        best,
        alternatives,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::cube;

    fn params() -> Params {
        Params {
            overhang_deg: 45.0,
            bed: [256.0, 256.0, 256.0],
            top_n: 3,
        }
    }

    /// Коробка с размерами sx, sy, sz и низом на уровне z_lo.
    fn scaled_box(sx: f32, sy: f32, sz: f32, z_lo: f32) -> Mesh {
        let mut m = cube(1.0);
        for v in &mut m.verts {
            v.x *= sx;
            v.y *= sy;
            v.z = v.z * sz + z_lo + sz * 0.5;
        }
        m
    }

    #[test]
    fn cube_orientation_is_stable() {
        let m = cube(10.0);
        let r = analyse(&m, &params());
        let best = r.best.expect("должна быть хотя бы одна ориентация");
        assert!(best.fits_bed);
        // куб стоит на столе: нижнюю грань держит стол, нависаний нет
        assert!(
            r.current_overhang_ratio.abs() < 1e-6,
            "ratio {}",
            r.current_overhang_ratio
        );
    }

    #[test]
    fn slab_is_oriented_onto_its_large_face() {
        let m = scaled_box(30.0, 2.0, 20.0, 0.0);
        let r = analyse(&m, &params());
        let best = r.best.expect("должна быть хотя бы одна ориентация");
        assert!(best.fits_bed);
        assert!(
            (best.size_mm[2] - 2.0).abs() < 1e-3,
            "высота {} вместо 2 мм",
            best.size_mm[2]
        );
    }

    /// Контракт JSON: `matrix[i]` - i-я ось в исходных координатах, поэтому
    /// поворот геометрии - транспонирование. Потребитель (Blender) собирает
    /// матрицу со строками `rows[i][j] = matrix[j][i]`.
    #[test]
    fn json_matrix_rows_are_axes() {
        let m = scaled_box(30.0, 2.0, 20.0, 0.0);
        let bbox = m.bbox();
        for (_, mat) in orientations() {
            let axes = [
                [mat.x_axis.x, mat.x_axis.y, mat.x_axis.z],
                [mat.y_axis.x, mat.y_axis.y, mat.y_axis.z],
                [mat.z_axis.x, mat.z_axis.y, mat.z_axis.z],
            ];
            // строки матрицы потребителя: rows[i][j] = axes[j][i]
            let rows: [[f32; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| axes[j][i]));
            for i in 0..8 {
                let v = Vec3::new(
                    if i & 1 == 0 { bbox.min[0] } else { bbox.max[0] },
                    if i & 2 == 0 { bbox.min[1] } else { bbox.max[1] },
                    if i & 4 == 0 { bbox.min[2] } else { bbox.max[2] },
                );
                let got = Vec3::new(
                    rows[0][0] * v.x + rows[0][1] * v.y + rows[0][2] * v.z,
                    rows[1][0] * v.x + rows[1][1] * v.y + rows[1][2] * v.z,
                    rows[2][0] * v.x + rows[2][1] * v.y + rows[2][2] * v.z,
                );
                let want = mat * v;
                assert!(
                    (got - want).length() < 1e-4,
                    "точка {i}: {got:?} вместо {want:?}"
                );
            }
        }
    }

    #[test]
    fn elevated_downward_face_is_an_overhang() {
        let base = scaled_box(10.0, 10.0, 2.0, 0.0);
        let cap = scaled_box(20.0, 20.0, 2.0, 2.0);
        let m = Mesh::combine(&[base, cap]);
        let r = analyse(&m, &params());
        assert!(
            r.current_overhang_ratio > 0.2,
            "ratio {}",
            r.current_overhang_ratio
        );
    }
}
