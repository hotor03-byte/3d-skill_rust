//! Неявные поверхности (SDF) с плавным слиянием и извлечение сетки.
//!
//! Формулы примитивов и операций повторяют `sdf_kit.py` 3D-навыка: то же сглаженное
//! объединение/вычитание (полиномиальный smin/smax), те же рамки расчёта и то же
//! требование «тело не касается края поля». Сетка извлекается surface nets —
//! дуальным методом без таблиц; в Python-навыке для этого используется marching cubes.

use crate::mesh::Mesh;
use anyhow::{Result, bail, ensure};
use parry3d::math::Vec3;
use rayon::prelude::*;
use serde::Deserialize;

pub const FAR: f32 = 50.0;
/// Верхняя граница числа точек решётки (f32 → 256 МиБ).
pub const MAX_POINTS: usize = 64_000_000;
/// Верхняя граница числа сегментов сплайна трубки.
pub const MAX_SEGMENTS: usize = 1024;
/// Верхняя граница числа точек трубки.
pub const MAX_TUBE_POINTS: usize = 10_000;

#[derive(Clone, Debug)]
pub enum Shape {
    Sphere {
        c: [f32; 3],
        r: f32,
    },
    Capsule {
        a: [f32; 3],
        b: [f32; 3],
        r1: f32,
        r2: f32,
        ry: f32,
    },
    Ellipsoid {
        c: [f32; 3],
        radii: [f32; 3],
        u: [f32; 3],
        e1: [f32; 3],
        e2: [f32; 3],
    },
    Fluted {
        c: [f32; 3],
        l: f32,
        w: f32,
        h: f32,
        n: f32,
        amp: f32,
        twist: f32,
        u: [f32; 3],
        e1: [f32; 3],
        e2: [f32; 3],
    },
    Halfspace {
        c: [f32; 3],
        normal: [f32; 3],
        box_size: f32,
    },
    Band {
        a: [f32; 3],
        b: [f32; 3],
        r1: f32,
        r2: f32,
        nrm: [f32; 3],
        flat: f32,
    },
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

fn normalize3(a: [f32; 3], what: &str) -> Result<[f32; 3]> {
    let len = norm3(a);
    ensure!(len > 1e-6, "{what}: вырожденный вектор");
    Ok([a[0] / len, a[1] / len, a[2] / len])
}

/// Базис детали как в `sdf_kit.frame`: u — вдоль оси, e1 — в плоскости XZ, e2 = u × e1.
pub fn frame(axis: [f32; 3]) -> Result<([f32; 3], [f32; 3], [f32; 3])> {
    let u = normalize3(axis, "axis")?;
    let mut e1 = cross3(u, [0.0, 1.0, 0.0]);
    if norm3(e1) < 1e-6 {
        e1 = [1.0, 0.0, 0.0];
    }
    let e1 = normalize3(e1, "e1")?;
    Ok((u, e1, cross3(u, e1)))
}

fn ellipsoid_local(a: f32, b1: f32, b2: f32, l: f32, w: f32, h: f32) -> f32 {
    let k0 = ((a / l).powi(2) + (b1 / w).powi(2) + (b2 / h).powi(2)).sqrt();
    let k1 = ((a / (l * l)).powi(2) + (b1 / (w * w)).powi(2) + (b2 / (h * h)).powi(2)).sqrt();
    k0 * (k0 - 1.0) / k1.max(1e-9)
}

impl Shape {
    /// Значение SDF в точке; NaN заменяется на FAR, как `np.nan_to_num` в навыке.
    pub fn eval(&self, p: [f32; 3]) -> f32 {
        let value = match self {
            Shape::Sphere { c, r } => norm3(sub3(p, *c)) - r,
            Shape::Capsule { a, b, r1, r2, ry } => {
                let ba = sub3(*b, *a);
                let bay = ba[1] / ry;
                let l2 = (ba[0] * ba[0] + bay * bay + ba[2] * ba[2]).max(1e-12);
                let px = p[0] - a[0];
                let py = (p[1] - a[1]) / ry;
                let pz = p[2] - a[2];
                let t = ((px * ba[0] + py * bay + pz * ba[2]) / l2).clamp(0.0, 1.0);
                let dx = px - ba[0] * t;
                let dy = py - bay * t;
                let dz = pz - ba[2] * t;
                ((dx * dx + dy * dy + dz * dz).sqrt() - (r1 + (r2 - r1) * t)) * ry.min(1.0)
            }
            Shape::Ellipsoid {
                c,
                radii,
                u,
                e1,
                e2,
            } => {
                let q = sub3(p, *c);
                ellipsoid_local(
                    dot3(q, *u),
                    dot3(q, *e1),
                    dot3(q, *e2),
                    radii[0],
                    radii[1],
                    radii[2],
                )
            }
            Shape::Fluted {
                c,
                l,
                w,
                h,
                n,
                amp,
                twist,
                u,
                e1,
                e2,
            } => {
                let q = sub3(p, *c);
                let a = dot3(q, *u);
                let b1 = dot3(q, *e1);
                let b2 = dot3(q, *e2);
                let fade = ((b1 * b1 + b2 * b2).sqrt() / (0.6 * w.min(*h))).clamp(0.0, 1.0);
                ellipsoid_local(a, b1, b2, *l, *w, *h)
                    - amp * fade * (n * b2.atan2(b1) + twist * a / l).cos()
            }
            Shape::Halfspace { c, normal, .. } => dot3(sub3(p, *c), *normal),
            Shape::Band {
                a,
                b,
                r1,
                r2,
                nrm,
                flat,
            } => {
                let s = 1.0 / flat - 1.0;
                let mut ba = sub3(*b, *a);
                let along = dot3(ba, *nrm) * s;
                ba[0] += along * nrm[0];
                ba[1] += along * nrm[1];
                ba[2] += along * nrm[2];
                let l2 = dot3(ba, ba).max(1e-12);
                let mut q = sub3(p, *a);
                let pn = dot3(q, *nrm) * s;
                q[0] += pn * nrm[0];
                q[1] += pn * nrm[1];
                q[2] += pn * nrm[2];
                let t = (dot3(q, ba) / l2).clamp(0.0, 1.0);
                let d = [q[0] - ba[0] * t, q[1] - ba[1] * t, q[2] - ba[2] * t];
                (norm3(d) - (r1 + (r2 - r1) * t)) * flat
            }
        };
        if value.is_nan() { FAR } else { value }
    }

    /// Рамка примитива (как возвращают примитивы `sdf_kit`).
    pub fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        match self {
            Shape::Sphere { c, r } => (
                [c[0] - r, c[1] - r, c[2] - r],
                [c[0] + r, c[1] + r, c[2] + r],
            ),
            Shape::Capsule { a, b, r1, r2, .. } => {
                let m = r1.max(*r2);
                (
                    [a[0].min(b[0]) - m, a[1].min(b[1]) - m, a[2].min(b[2]) - m],
                    [a[0].max(b[0]) + m, a[1].max(b[1]) + m, a[2].max(b[2]) + m],
                )
            }
            Shape::Ellipsoid { c, radii, .. } => {
                let m = radii[0].max(radii[1]).max(radii[2]);
                (
                    [c[0] - m, c[1] - m, c[2] - m],
                    [c[0] + m, c[1] + m, c[2] + m],
                )
            }
            Shape::Fluted {
                c, l, w, h, amp, ..
            } => {
                let m = l.max(*w).max(*h) + amp;
                (
                    [c[0] - m, c[1] - m, c[2] - m],
                    [c[0] + m, c[1] + m, c[2] + m],
                )
            }
            Shape::Halfspace { c, box_size, .. } => (
                [c[0] - box_size, c[1] - box_size, c[2] - box_size],
                [c[0] + box_size, c[1] + box_size, c[2] + box_size],
            ),
            Shape::Band { a, b, r1, r2, .. } => {
                let m = r1.max(*r2);
                (
                    [a[0].min(b[0]) - m, a[1].min(b[1]) - m, a[2].min(b[2]) - m],
                    [a[0].max(b[0]) + m, a[1].max(b[1]) + m, a[2].max(b[2]) + m],
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Add,
    Sub,
}

pub struct Field {
    pub lo: [f32; 3],
    pub h: f32,
    pub n: [usize; 3],
    pub d: Vec<f32>,
}

impl Field {
    pub fn new(lo: [f32; 3], hi: [f32; 3], h: f32) -> Result<Self> {
        ensure!(h.is_finite() && h > 0.0, "шаг поля должен быть больше нуля");
        let mut n = [0usize; 3];
        for axis in 0..3 {
            let size = hi[axis] - lo[axis];
            ensure!(
                size.is_finite() && size > 0.0,
                "границы поля: hi должен быть больше lo по оси {}",
                axis
            );
            let points_f = (size / h).ceil() + 1.0;
            ensure!(
                points_f.is_finite() && points_f <= MAX_POINTS as f32,
                "решётка по оси {axis} слишком велика; увеличьте шаг или сожмите рамку"
            );
            let points = points_f as usize;
            ensure!(points >= 2, "поле слишком мало по оси {axis}");
            n[axis] = points;
        }
        let total = n[0]
            .checked_mul(n[1])
            .and_then(|v| v.checked_mul(n[2]))
            .ok_or_else(|| anyhow::anyhow!("размер решётки переполняет usize"))?;
        ensure!(
            total <= MAX_POINTS,
            "решётка {total} точек больше лимита {MAX_POINTS}; увеличьте шаг или сожмите рамку"
        );
        Ok(Self {
            lo,
            h,
            n,
            d: vec![FAR; total],
        })
    }

    pub fn points(&self) -> usize {
        self.d.len()
    }

    #[inline]
    fn index(&self, ix: usize, iy: usize, iz: usize) -> usize {
        (ix * self.n[1] + iy) * self.n[2] + iz
    }

    fn region(&self, bmin: [f32; 3], bmax: [f32; 3]) -> Option<([usize; 3], [usize; 3])> {
        let mut i0 = [0usize; 3];
        let mut i1 = [0usize; 3];
        for axis in 0..3 {
            let lo = ((bmin[axis] - self.lo[axis]) / self.h).floor();
            let hi = ((bmax[axis] - self.lo[axis]) / self.h).ceil() + 1.0;
            let clamp = |v: f32| -> usize {
                if v.is_nan() {
                    0
                } else {
                    v.clamp(0.0, self.n[axis] as f32) as usize
                }
            };
            i0[axis] = clamp(lo);
            i1[axis] = clamp(hi);
            if i0[axis] >= i1[axis] {
                return None;
            }
        }
        Some((i0, i1))
    }

    /// Плавное объединение: k > 0 — радиус сглаживания (полиномиальный smin).
    pub fn add(&mut self, shape: &Shape, k: f32) {
        let (bmin, bmax) = shape.bounds();
        let pad = k + 2.0 * self.h + 0.5;
        let padded = [
            [bmin[0] - pad, bmin[1] - pad, bmin[2] - pad],
            [bmax[0] + pad, bmax[1] + pad, bmax[2] + pad],
        ];
        self.apply(shape, k, padded[0], padded[1], OpKind::Add);
    }

    /// Вычитание: k > 0 — скруглённая кромка выреза.
    pub fn sub(&mut self, shape: &Shape, k: f32) {
        let (bmin, bmax) = shape.bounds();
        let pad = 1.0 + k;
        let padded = [
            [bmin[0] - pad, bmin[1] - pad, bmin[2] - pad],
            [bmax[0] + pad, bmax[1] + pad, bmax[2] + pad],
        ];
        self.apply(shape, k, padded[0], padded[1], OpKind::Sub);
    }

    fn apply(&mut self, shape: &Shape, k: f32, bmin: [f32; 3], bmax: [f32; 3], kind: OpKind) {
        let Some((i0, i1)) = self.region(bmin, bmax) else {
            return;
        };
        let slab = self.n[1] * self.n[2];
        let start = i0[0] * slab;
        let end = i1[0] * slab;
        let lo = self.lo;
        let h = self.h;
        let nz = self.n[2];
        let iy_range = i0[1]..i1[1];
        let iz_range = i0[2]..i1[2];

        self.d[start..end]
            .par_chunks_mut(slab)
            .enumerate()
            .for_each(|(offset, data)| {
                let ix = i0[0] + offset;
                let x = lo[0] + h * ix as f32;
                for iy in iy_range.clone() {
                    let y = lo[1] + h * iy as f32;
                    let row = iy * nz;
                    for iz in iz_range.clone() {
                        let z = lo[2] + h * iz as f32;
                        let value = shape.eval([x, y, z]);
                        let slot = &mut data[row + iz];
                        *slot = combine(*slot, value, k, kind);
                    }
                }
            });
    }

    /// Тело не должно упираться в границу поля — иначе сетка будет открытой.
    pub fn touches_border(&self) -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};
        let [nx, ny, nz] = self.n;
        let hit = AtomicBool::new(false);
        self.d
            .par_chunks(ny * nz)
            .enumerate()
            .for_each(|(ix, slab)| {
                if hit.load(Ordering::Relaxed) {
                    return;
                }
                let edge_x = ix == 0 || ix + 1 == nx;
                if edge_x {
                    if slab.iter().any(|&v| v <= 0.0) {
                        hit.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                for iy in 0..ny {
                    let row = &slab[iy * nz..(iy + 1) * nz];
                    let edge_y = iy == 0 || iy + 1 == ny;
                    let bad = if edge_y {
                        row.iter().any(|&v| v <= 0.0)
                    } else {
                        row[0] <= 0.0 || row[nz - 1] <= 0.0
                    };
                    if bad {
                        hit.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            });
        hit.load(Ordering::Relaxed)
    }

    /// Извлечение сетки методом surface nets.
    pub fn mesh(&self) -> Result<Mesh> {
        ensure!(
            !self.touches_border(),
            "тело касается края поля — расширь lo/hi"
        );
        let [nx, ny, nz] = self.n;
        let cx = nx - 1;
        let cy = ny - 1;
        let cz = nz - 1;

        // вершина на каждую ячейку со сменой знака
        let positions: Vec<Option<[f32; 3]>> = (0..cx)
            .into_par_iter()
            .flat_map_iter(|ix| {
                let mut local = Vec::with_capacity(cy * cz);
                for iy in 0..cy {
                    for iz in 0..cz {
                        local.push(self.cell_vertex(ix, iy, iz));
                    }
                }
                local
            })
            .collect();

        let mut verts: Vec<Vec3> = Vec::new();
        let mut remap = vec![u32::MAX; positions.len()];
        for (cell, slot) in positions.iter().enumerate() {
            let Some(offset) = slot else { continue };
            remap[cell] = verts.len() as u32;
            verts.push(Vec3::new(
                self.lo[0] + self.h * offset[0],
                self.lo[1] + self.h * offset[1],
                self.lo[2] + self.h * offset[2],
            ));
        }

        // квады по рёбрам решётки со сменой знака
        let per_slab: Vec<Vec<[u32; 3]>> = (0..nx)
            .into_par_iter()
            .map(|ix| {
                let mut local = Vec::new();
                for iy in 0..ny {
                    for iz in 0..nz {
                        let d0 = self.d[self.index(ix, iy, iz)];
                        if ix + 1 < nx && iy >= 1 && iy + 1 < ny && iz >= 1 && iz + 1 < nz {
                            let d1 = self.d[self.index(ix + 1, iy, iz)];
                            if (d0 <= 0.0) != (d1 <= 0.0) {
                                let cells = [
                                    cell_id(ix, iy - 1, iz - 1, cy, cz),
                                    cell_id(ix, iy, iz - 1, cy, cz),
                                    cell_id(ix, iy, iz, cy, cz),
                                    cell_id(ix, iy - 1, iz, cy, cz),
                                ];
                                push_quad(
                                    &mut local,
                                    &remap,
                                    &verts,
                                    cells,
                                    [1.0, 0.0, 0.0],
                                    d0 <= 0.0,
                                );
                            }
                        }
                        if iy + 1 < ny && ix >= 1 && ix + 1 < nx && iz >= 1 && iz + 1 < nz {
                            let d1 = self.d[self.index(ix, iy + 1, iz)];
                            if (d0 <= 0.0) != (d1 <= 0.0) {
                                let cells = [
                                    cell_id(ix - 1, iy, iz - 1, cy, cz),
                                    cell_id(ix, iy, iz - 1, cy, cz),
                                    cell_id(ix, iy, iz, cy, cz),
                                    cell_id(ix - 1, iy, iz, cy, cz),
                                ];
                                push_quad(
                                    &mut local,
                                    &remap,
                                    &verts,
                                    cells,
                                    [0.0, 1.0, 0.0],
                                    d0 <= 0.0,
                                );
                            }
                        }
                        if iz + 1 < nz && ix >= 1 && ix + 1 < nx && iy >= 1 && iy + 1 < ny {
                            let d1 = self.d[self.index(ix, iy, iz + 1)];
                            if (d0 <= 0.0) != (d1 <= 0.0) {
                                let cells = [
                                    cell_id(ix - 1, iy - 1, iz, cy, cz),
                                    cell_id(ix, iy - 1, iz, cy, cz),
                                    cell_id(ix, iy, iz, cy, cz),
                                    cell_id(ix - 1, iy, iz, cy, cz),
                                ];
                                push_quad(
                                    &mut local,
                                    &remap,
                                    &verts,
                                    cells,
                                    [0.0, 0.0, 1.0],
                                    d0 <= 0.0,
                                );
                            }
                        }
                    }
                }
                local
            })
            .collect();
        let tris: Vec<[u32; 3]> = per_slab.into_iter().flatten().collect();

        let mut mesh = Mesh { verts, tris };
        mesh.drop_degenerate(1e-12);
        mesh.compact();
        ensure!(
            !mesh.tris.is_empty(),
            "поле не содержит тела — проверьте операции и границы"
        );
        if mesh.signed_volume() < 0.0 {
            for t in &mut mesh.tris {
                t.swap(1, 2);
            }
        }
        Ok(mesh)
    }

    /// Позиция вершины ячейки в координатах решётки: среднее точек пересечения рёбер.
    fn cell_vertex(&self, ix: usize, iy: usize, iz: usize) -> Option<[f32; 3]> {
        let mut corners = [0.0f32; 8];
        let mut inside = 0;
        for (c, slot) in corners.iter_mut().enumerate() {
            let dx = c & 1;
            let dy = (c >> 1) & 1;
            let dz = (c >> 2) & 1;
            let value = self.d[self.index(ix + dx, iy + dy, iz + dz)];
            *slot = value;
            if value <= 0.0 {
                inside += 1;
            }
        }
        if inside == 0 || inside == 8 {
            return None;
        }
        let mut acc = [0.0f32; 3];
        let mut count = 0.0f32;
        for (a, b) in CELL_EDGES {
            let (da, db) = (corners[a], corners[b]);
            if (da <= 0.0) == (db <= 0.0) {
                continue;
            }
            let t = da / (da - db);
            let (ax, ay, az) = corner_offset(a);
            let (bx, by, bz) = corner_offset(b);
            acc[0] += ax + (bx - ax) * t;
            acc[1] += ay + (by - ay) * t;
            acc[2] += az + (bz - az) * t;
            count += 1.0;
        }
        if count == 0.0 {
            return None;
        }
        Some([
            ix as f32 + acc[0] / count,
            iy as f32 + acc[1] / count,
            iz as f32 + acc[2] / count,
        ])
    }
}

const CELL_EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

fn corner_offset(corner: usize) -> (f32, f32, f32) {
    (
        (corner & 1) as f32,
        ((corner >> 1) & 1) as f32,
        ((corner >> 2) & 1) as f32,
    )
}

fn cell_id(ix: usize, iy: usize, iz: usize, cy: usize, cz: usize) -> usize {
    (ix * cy + iy) * cz + iz
}

fn push_quad(
    tris: &mut Vec<[u32; 3]>,
    remap: &[u32],
    verts: &[Vec3],
    cells: [usize; 4],
    axis: [f32; 3],
    inside_first: bool,
) {
    let mut ids = [u32::MAX; 4];
    for (slot, cell) in ids.iter_mut().zip(cells) {
        *slot = remap[cell];
    }
    if ids.contains(&u32::MAX) {
        return;
    }
    let p0 = verts[ids[0] as usize];
    let p1 = verts[ids[1] as usize];
    let p3 = verts[ids[3] as usize];
    let normal = (p1 - p0).cross(p3 - p0);
    // нормаль должна смотреть из тела наружу: от точки со знаком ≤ 0 к точке со знаком > 0
    let expected = Vec3::new(axis[0], axis[1], axis[2]) * if inside_first { 1.0 } else { -1.0 };
    if normal.dot(expected) >= 0.0 {
        tris.push([ids[0], ids[1], ids[2]]);
        tris.push([ids[0], ids[2], ids[3]]);
    } else {
        tris.push([ids[0], ids[2], ids[1]]);
        tris.push([ids[0], ids[3], ids[2]]);
    }
}

fn combine(a: f32, value: f32, k: f32, kind: OpKind) -> f32 {
    match kind {
        OpKind::Add => {
            if k <= 0.0 {
                a.min(value)
            } else {
                let hh = (0.5 + 0.5 * (value - a) / k).clamp(0.0, 1.0);
                value * (1.0 - hh) + a * hh - k * hh * (1.0 - hh)
            }
        }
        OpKind::Sub => {
            let b = -value;
            if k <= 0.0 {
                a.max(b)
            } else {
                let hh = (0.5 - 0.5 * (b - a) / k).clamp(0.0, 1.0);
                b * (1.0 - hh) + a * hh + k * hh * (1.0 - hh)
            }
        }
    }
}

// ───────────────────────────── JSON-спецификация ─────────────────────────────

#[derive(Debug, Deserialize)]
pub struct SdfSpec {
    pub bounds: SpecBounds,
    pub step: f32,
    pub ops: Vec<SpecOp>,
}

#[derive(Debug, Deserialize)]
pub struct SpecBounds {
    pub lo: [f32; 3],
    pub hi: [f32; 3],
}

#[derive(Debug, Deserialize)]
pub struct SpecOp {
    pub op: String,
    #[serde(default)]
    pub k: f32,
    pub shape: SpecShape,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SpecShape {
    Sphere {
        c: [f32; 3],
        r: f32,
    },
    Capsule {
        a: [f32; 3],
        b: [f32; 3],
        r1: f32,
        r2: f32,
        #[serde(default = "default_one")]
        ry: f32,
    },
    Ellipsoid {
        c: [f32; 3],
        radii: [f32; 3],
        #[serde(default = "default_x")]
        axis: [f32; 3],
    },
    Fluted {
        c: [f32; 3],
        #[serde(alias = "L")]
        l: f32,
        #[serde(alias = "W")]
        w: f32,
        #[serde(alias = "H")]
        h: f32,
        n: f32,
        amp: f32,
        #[serde(default)]
        twist: f32,
        #[serde(default = "default_x")]
        axis: [f32; 3],
    },
    Halfspace {
        c: [f32; 3],
        normal: [f32; 3],
        #[serde(rename = "box", default = "default_box")]
        box_size: f32,
    },
    Band {
        a: [f32; 3],
        b: [f32; 3],
        r1: f32,
        r2: f32,
        nrm: [f32; 3],
        flat: f32,
    },
    Tube {
        points: Vec<[f32; 4]>,
        #[serde(default = "default_segments")]
        segments: usize,
        #[serde(default = "default_one")]
        ry: f32,
    },
}

fn default_one() -> f32 {
    1.0
}

fn default_x() -> [f32; 3] {
    [1.0, 0.0, 0.0]
}

fn default_box() -> f32 {
    100.0
}

fn default_segments() -> usize {
    8
}

/// Сплайн Катмулла — Рома через точки произвольной размерности.
pub fn catmull(points: &[[f32; 4]], segments: usize) -> Vec<[f32; 4]> {
    let n = points.len();
    if n < 3 || segments == 0 {
        return points.to_vec();
    }
    let segments = segments.min(MAX_SEGMENTS);
    let mut out = Vec::with_capacity((n - 1) * segments + 1);
    for i in 0..n - 1 {
        let p0 = if i == 0 {
            let mut v = [0.0; 4];
            for k in 0..4 {
                v[k] = 2.0 * points[0][k] - points[1][k];
            }
            v
        } else {
            points[i - 1]
        };
        let p1 = points[i];
        let p2 = points[i + 1];
        let p3 = if i + 2 < n {
            points[i + 2]
        } else {
            let mut v = [0.0; 4];
            for k in 0..4 {
                v[k] = 2.0 * points[n - 1][k] - points[n - 2][k];
            }
            v
        };
        for s in 0..segments {
            let t = s as f32 / segments as f32;
            let mut value = [0.0f32; 4];
            for k in 0..4 {
                value[k] = 0.5
                    * (2.0 * p1[k]
                        + (-p0[k] + p2[k]) * t
                        + (2.0 * p0[k] - 5.0 * p1[k] + 4.0 * p2[k] - p3[k]) * t * t
                        + (-p0[k] + 3.0 * p1[k] - 3.0 * p2[k] + p3[k]) * t * t * t);
            }
            out.push(value);
        }
    }
    out.push(points[n - 1]);
    out
}

impl SpecShape {
    fn expand(&self) -> Result<Vec<Shape>> {
        Ok(match self {
            SpecShape::Sphere { c, r } => {
                ensure!(*r > 0.0, "радиус сферы должен быть больше нуля");
                vec![Shape::Sphere { c: *c, r: *r }]
            }
            SpecShape::Capsule { a, b, r1, r2, ry } => {
                ensure!(
                    *r1 > 0.0 && *r2 > 0.0,
                    "радиусы капсулы должны быть больше нуля"
                );
                ensure!(*ry > 0.0, "ry капсулы должен быть больше нуля");
                vec![Shape::Capsule {
                    a: *a,
                    b: *b,
                    r1: *r1,
                    r2: *r2,
                    ry: *ry,
                }]
            }
            SpecShape::Ellipsoid { c, radii, axis } => {
                ensure!(
                    radii.iter().all(|&r| r > 0.0),
                    "полуоси эллипсоида должны быть больше нуля"
                );
                let (u, e1, e2) = frame(*axis)?;
                vec![Shape::Ellipsoid {
                    c: *c,
                    radii: *radii,
                    u,
                    e1,
                    e2,
                }]
            }
            SpecShape::Fluted {
                c,
                l,
                w,
                h,
                n,
                amp,
                twist,
                axis,
            } => {
                ensure!(
                    *l > 0.0 && *w > 0.0 && *h > 0.0,
                    "полуоси fluted должны быть больше нуля"
                );
                ensure!(*amp >= 0.0, "amp не может быть отрицательным");
                let (u, e1, e2) = frame(*axis)?;
                vec![Shape::Fluted {
                    c: *c,
                    l: *l,
                    w: *w,
                    h: *h,
                    n: *n,
                    amp: *amp,
                    twist: *twist,
                    u,
                    e1,
                    e2,
                }]
            }
            SpecShape::Halfspace {
                c,
                normal,
                box_size,
            } => {
                ensure!(
                    *box_size > 0.0,
                    "box полупространства должен быть больше нуля"
                );
                vec![Shape::Halfspace {
                    c: *c,
                    normal: normalize3(*normal, "normal")?,
                    box_size: *box_size,
                }]
            }
            SpecShape::Band {
                a,
                b,
                r1,
                r2,
                nrm,
                flat,
            } => {
                ensure!(
                    *r1 > 0.0 && *r2 > 0.0,
                    "радиусы ленты должны быть больше нуля"
                );
                ensure!(*flat > 0.0, "flat ленты должен быть больше нуля");
                vec![Shape::Band {
                    a: *a,
                    b: *b,
                    r1: *r1,
                    r2: *r2,
                    nrm: normalize3(*nrm, "nrm")?,
                    flat: *flat,
                }]
            }
            SpecShape::Tube {
                points,
                segments,
                ry,
            } => {
                ensure!(points.len() >= 2, "tube требует минимум две точки");
                ensure!(
                    points.len() <= MAX_TUBE_POINTS,
                    "tube: больше {MAX_TUBE_POINTS} точек"
                );
                ensure!(*ry > 0.0, "ry трубки должен быть больше нуля");
                ensure!(
                    *segments >= 1 && *segments <= MAX_SEGMENTS,
                    "segments трубки должен быть в диапазоне 1..={MAX_SEGMENTS}"
                );
                ensure!(
                    points
                        .iter()
                        .all(|p| p.iter().all(|v| v.is_finite()) && p[3] > 0.0),
                    "tube: координаты должны быть конечными, радиус — больше нуля"
                );
                let dense = catmull(points, *segments);
                dense
                    .windows(2)
                    .map(|w| Shape::Capsule {
                        a: [w[0][0], w[0][1], w[0][2]],
                        b: [w[1][0], w[1][1], w[1][2]],
                        r1: w[0][3],
                        r2: w[1][3],
                        ry: *ry,
                    })
                    .collect()
            }
        })
    }
}

/// Применяет спецификацию к полю. Возвращает число применённых операций.
pub fn build_field(spec: &SdfSpec) -> Result<(Field, usize)> {
    let mut field = Field::new(spec.bounds.lo, spec.bounds.hi, spec.step)?;
    let mut applied = 0usize;
    for op in &spec.ops {
        let kind = match op.op.as_str() {
            "add" => OpKind::Add,
            "sub" => OpKind::Sub,
            other => bail!("неизвестная операция SDF: {other:?} (доступны add и sub)"),
        };
        ensure!(
            op.k.is_finite() && op.k >= 0.0,
            "k операции должен быть неотрицательным"
        );
        for shape in op.shape.expand()? {
            match kind {
                OpKind::Add => field.add(&shape, op.k),
                OpKind::Sub => field.sub(&shape, op.k),
            }
            applied += 1;
        }
    }
    Ok((field, applied))
}

/// Связные компоненты по общим рёбрам (DSU по треугольникам).
pub fn components(mesh: &Mesh) -> Vec<Vec<usize>> {
    use rustc_hash::FxHashMap as HashMap;
    let n = mesh.tris.len();
    let mut parent: Vec<u32> = (0..n as u32).collect();
    fn find(p: &mut [u32], mut x: u32) -> u32 {
        while p[x as usize] != x {
            p[x as usize] = p[p[x as usize] as usize];
            x = p[x as usize];
        }
        x
    }
    let mut owner: HashMap<(u32, u32), u32> = HashMap::default();
    for (fi, t) in mesh.tris.iter().enumerate() {
        let fi = fi as u32;
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            let key = if a < b { (a, b) } else { (b, a) };
            match owner.get(&key) {
                Some(&other) => {
                    let ra = find(&mut parent, fi);
                    let rb = find(&mut parent, other);
                    if ra != rb {
                        parent[ra as usize] = rb;
                    }
                }
                None => {
                    owner.insert(key, fi);
                }
            }
        }
    }
    let mut groups: HashMap<u32, Vec<usize>> = HashMap::default();
    for i in 0..n as u32 {
        let root = find(&mut parent, i);
        groups.entry(root).or_default().push(i as usize);
    }
    let mut groups: Vec<Vec<usize>> = groups.into_values().collect();
    // порядок компонент не должен зависеть от обхода хеш-таблицы
    groups.sort_by_key(|tris| tris[0]);
    groups
}

/// Проверка «одна деталь»: как `Field.mesh()` в навыке — куски и пустоты считаются ошибкой.
pub fn ensure_single_part(mesh: &Mesh, min_volume: f32) -> Result<()> {
    let groups = components(mesh);
    if groups.len() <= 1 {
        return Ok(());
    }
    let mut parts: Vec<(f64, [f32; 3], [f32; 3])> = groups
        .iter()
        .map(|tris| {
            let mut sub = Mesh {
                verts: mesh.verts.clone(),
                tris: tris.iter().map(|&i| mesh.tris[i]).collect(),
            };
            sub.compact();
            let volume = sub.signed_volume();
            let bbox = sub.bbox();
            (volume, bbox.min, bbox.max)
        })
        .filter(|(volume, _, _)| volume.abs() > min_volume as f64)
        .collect();
    parts.sort_by(|a, b| b.0.abs().total_cmp(&a.0.abs()));
    if parts.len() <= 1 {
        return Ok(());
    }
    let main = parts[0];
    let centers: Vec<String> = parts
        .iter()
        .map(|(_, lo, hi)| {
            format!(
                "[{:.1}, {:.1}, {:.1}]",
                (lo[0] + hi[0]) * 0.5,
                (lo[1] + hi[1]) * 0.5,
                (lo[2] + hi[2]) * 0.5
            )
        })
        .collect();
    let voids: Vec<String> = parts[1..]
        .iter()
        .filter(|(volume, lo, hi)| {
            (0..3).all(|a| lo[a] > main.1[a] && hi[a] < main.2[a]) && *volume * main.0 < 0.0
        })
        .map(|(_, lo, hi)| {
            format!(
                "[{:.1}, {:.1}, {:.1}]",
                (lo[0] + hi[0]) * 0.5,
                (lo[1] + hi[1]) * 0.5,
                (lo[2] + hi[2]) * 0.5
            )
        })
        .collect();
    if !voids.is_empty() {
        bail!(
            "пустота внутри тела (вырез не дошёл до поверхности), центры: {}",
            voids.join(", ")
        );
    }
    bail!(
        "сетка из {} кусков (деталь висит отдельно), центры: {}",
        parts.len(),
        centers.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sphere_field(radius: f32, h: f32) -> Field {
        let mut field = Field::new([-12.0, -12.0, -12.0], [12.0, 12.0, 12.0], h).unwrap();
        field.add(
            &Shape::Sphere {
                c: [0.0, 0.0, 0.0],
                r: radius,
            },
            0.0,
        );
        field
    }

    #[test]
    fn sphere_field_matches_distance() {
        let field = sphere_field(5.0, 1.0);
        let value = field.d[field.index(12, 12, 12)];
        assert!((value + 5.0).abs() < 1e-4, "центр: {value}");
        let edge = field.d[field.index(17, 12, 12)];
        assert!((edge - 0.0).abs() < 1e-3, "поверхность: {edge}");
    }

    #[test]
    fn sphere_mesh_volume_is_close_to_analytic() {
        let mesh = sphere_field(8.0, 0.5).mesh().expect("сетка сферы");
        let analytic = 4.0 / 3.0 * std::f64::consts::PI * 512.0;
        let volume = mesh.signed_volume();
        let error = (volume - analytic).abs() / analytic;
        assert!(error < 0.01, "объём {volume} против {analytic}");
        assert_eq!(mesh.tris.len() % 2, 0);
    }

    #[test]
    fn smooth_union_grows_volume_over_hard_union() {
        let mut hard = Field::new([-12.0, -12.0, -12.0], [12.0, 12.0, 12.0], 0.5).unwrap();
        let mut smooth = Field::new([-12.0, -12.0, -12.0], [12.0, 12.0, 12.0], 0.5).unwrap();
        let a = Shape::Sphere {
            c: [-3.0, 0.0, 0.0],
            r: 5.0,
        };
        let b = Shape::Sphere {
            c: [3.0, 0.0, 0.0],
            r: 5.0,
        };
        hard.add(&a, 0.0);
        hard.add(&b, 0.0);
        smooth.add(&a, 0.0);
        smooth.add(&b, 3.0);
        let hard_mesh = hard.mesh().unwrap();
        let smooth_mesh = smooth.mesh().unwrap();
        assert!(smooth_mesh.signed_volume() > hard_mesh.signed_volume());
    }

    #[test]
    fn subtraction_carves_material() {
        let mut field = sphere_field(8.0, 0.5);
        field.sub(
            &Shape::Sphere {
                c: [8.0, 0.0, 0.0],
                r: 4.0,
            },
            0.0,
        );
        let mesh = field.mesh().expect("сетка с вырезом");
        let analytic = 4.0 / 3.0 * std::f64::consts::PI * 512.0;
        assert!(mesh.signed_volume() < analytic);
    }

    #[test]
    fn body_touching_border_is_rejected() {
        let mut field = Field::new([-5.0, -5.0, -5.0], [5.0, 5.0, 5.0], 0.5).unwrap();
        field.add(
            &Shape::Sphere {
                c: [0.0, 0.0, 0.0],
                r: 6.0,
            },
            0.0,
        );
        assert!(field.touches_border());
        assert!(field.mesh().is_err());
    }

    #[test]
    fn separate_parts_are_reported() {
        let mut field = Field::new([-20.0, -10.0, -10.0], [20.0, 10.0, 10.0], 0.5).unwrap();
        field.add(
            &Shape::Sphere {
                c: [-10.0, 0.0, 0.0],
                r: 4.0,
            },
            0.0,
        );
        field.add(
            &Shape::Sphere {
                c: [10.0, 0.0, 0.0],
                r: 4.0,
            },
            0.0,
        );
        let mesh = field.mesh().unwrap();
        let err = ensure_single_part(&mesh, 1.0).expect_err("должно быть два куска");
        assert!(err.to_string().contains("кусков"), "{err}");
    }

    #[test]
    fn spec_parses_and_builds() {
        let spec: SdfSpec = serde_json::from_str(
            r#"{
                "bounds": {"lo": [-12, -12, -12], "hi": [12, 12, 12]},
                "step": 1.0,
                "ops": [
                    {"op": "add", "k": 2.0, "shape": {"type": "capsule", "a": [0,0,0], "b": [5,0,0], "r1": 4, "r2": 3}},
                    {"op": "sub", "k": 0.5, "shape": {"type": "sphere", "c": [0,0,6], "r": 2}}
                ]
            }"#,
        )
        .unwrap();
        let (field, applied) = build_field(&spec).unwrap();
        assert_eq!(applied, 2);
        assert_eq!(field.n, [25, 25, 25]);
        let mesh = field.mesh().unwrap();
        assert!(mesh.signed_volume() > 0.0);
    }

    #[test]
    fn tube_expands_to_capsules() {
        let shape = SpecShape::Tube {
            points: vec![
                [0.0, 0.0, 0.0, 2.0],
                [5.0, 0.0, 0.0, 2.0],
                [10.0, 3.0, 0.0, 2.0],
            ],
            segments: 4,
            ry: 1.0,
        };
        let shapes = shape.expand().unwrap();
        assert_eq!(shapes.len(), 8);
    }

    #[test]
    fn catmull_passes_through_endpoints() {
        let pts = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [2.0, 1.0, 0.0, 1.0],
        ];
        let dense = catmull(&pts, 4);
        assert_eq!(dense.len(), 9);
        assert_eq!(dense[0], pts[0]);
        assert_eq!(dense[8], pts[2]);
    }

    #[test]
    fn field_rejects_too_large_grid() {
        let err = Field::new([0.0, 0.0, 0.0], [1000.0, 1000.0, 1000.0], 0.01);
        assert!(err.is_err());
    }

    #[test]
    fn field_rejects_grid_that_overflows_usize() {
        let err = Field::new([0.0, 0.0, 0.0], [1.0e30, 1.0e30, 1.0e30], 1.0e-30);
        assert!(err.is_err());
    }

    #[test]
    fn tube_rejects_zero_radius() {
        let shape = SpecShape::Tube {
            points: vec![[0.0, 0.0, 0.0, 0.0], [5.0, 0.0, 0.0, 2.0]],
            segments: 4,
            ry: 1.0,
        };
        assert!(shape.expand().is_err());
    }

    #[test]
    fn tube_rejects_unbounded_segments() {
        let shape = SpecShape::Tube {
            points: vec![[0.0, 0.0, 0.0, 2.0], [5.0, 0.0, 0.0, 2.0]],
            segments: usize::MAX,
            ry: 1.0,
        };
        assert!(shape.expand().is_err());
    }

    #[test]
    fn catmull_clamps_segments_instead_of_overflowing() {
        let pts = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [2.0, 1.0, 0.0, 1.0],
        ];
        let dense = catmull(&pts, usize::MAX);
        assert_eq!(dense.len(), 2 * MAX_SEGMENTS + 1);
    }
}
