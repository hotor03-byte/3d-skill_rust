//! Топологические проверки: замкнутость, non-manifold, ориентация, оболочки.

use crate::mesh::Mesh;
use rustc_hash::FxHashMap as HashMap;

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct TopologyReport {
    /// true, если каждое ребро принадлежит ровно двум треугольникам.
    pub closed: bool,
    /// Рёбра, встречающиеся один раз (граница открытой поверхности).
    pub boundary_edges: usize,
    /// Рёбра, встречающиеся больше двух раз.
    pub non_manifold_edges: usize,
    /// Совпадающие треугольники (дубли геометрии).
    pub duplicate_faces: usize,
    /// Треугольники с согласованной ориентацией относительно соседей.
    pub inconsistent_faces: usize,
    /// Число связных оболочек (shells).
    pub shells: usize,
    /// Эйлерова характеристика V - E + F.
    pub euler: i64,
    /// Знаковый объём отрицателен → нормали смотрят внутрь.
    pub inverted: bool,
}

fn key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

pub fn analyse(mesh: &Mesh) -> TopologyReport {
    analyse_bodies(std::slice::from_ref(mesh))
}

pub fn analyse_bodies(meshes: &[Mesh]) -> TopologyReport {
    analyse_bodies_flags(meshes).0
}

/// Агрегат плюс флаг вывернутости по каждому телу: толщине нужно знать, в какую
/// сторону пускать луч, а второй проход по рёбрам слишком дорог.
pub fn analyse_bodies_flags(meshes: &[Mesh]) -> (TopologyReport, Vec<bool>) {
    let mut total = TopologyReport::default();
    let mut flags = Vec::with_capacity(meshes.len());
    let mut all_closed = !meshes.is_empty();
    for mesh in meshes {
        let report = analyse_single(mesh);
        all_closed &= report.closed;
        total.boundary_edges += report.boundary_edges;
        total.non_manifold_edges += report.non_manifold_edges;
        total.duplicate_faces += report.duplicate_faces;
        total.inconsistent_faces += report.inconsistent_faces;
        total.shells += report.shells;
        total.euler += report.euler;
        flags.push(report.inverted);
    }
    total.closed = all_closed;
    total.inverted = flags.iter().any(|&flag| flag);
    (total, flags)
}

fn analyse_single(mesh: &Mesh) -> TopologyReport {
    let mut edge_count: HashMap<(u32, u32), u32> = HashMap::default();
    edge_count.reserve(mesh.tris.len() * 3);
    // направленные рёбра — для проверки согласованности обхода
    let mut directed: HashMap<(u32, u32), u32> = HashMap::default();
    directed.reserve(mesh.tris.len() * 3);
    let mut face_set: HashMap<[u32; 3], u32> = HashMap::default();
    face_set.reserve(mesh.tris.len());

    let mut dup = 0usize;
    for t in &mesh.tris {
        let mut sorted = *t;
        sorted.sort_unstable();
        *face_set.entry(sorted).or_insert(0) += 1;
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            *edge_count.entry(key(a, b)).or_insert(0) += 1;
            *directed.entry((a, b)).or_insert(0) += 1;
        }
    }
    dup += face_set
        .values()
        .filter(|&&c| c > 1)
        .map(|&c| (c - 1) as usize)
        .sum::<usize>();

    let mut boundary = 0usize;
    let mut non_manifold = 0usize;
    for &c in edge_count.values() {
        if c == 1 {
            boundary += 1;
        }
        if c > 2 {
            non_manifold += 1;
        }
    }
    // одинаково направленное ребро у двух треугольников = рассогласование обхода
    let inconsistent = directed
        .values()
        .filter(|&&c| c > 1)
        .map(|&c| (c - 1) as usize)
        .sum::<usize>();

    let shells = count_shells(mesh);
    let euler = mesh.verts.len() as i64 - edge_count.len() as i64 + mesh.tris.len() as i64;
    let closed = boundary == 0 && non_manifold == 0 && !mesh.tris.is_empty();

    TopologyReport {
        closed,
        boundary_edges: boundary,
        non_manifold_edges: non_manifold,
        duplicate_faces: dup,
        inconsistent_faces: inconsistent,
        shells,
        euler,
        // Знак объёма открытой поверхности зависит от опорной точки и ничего не
        // говорит о нормалях — вывернутость определяем только для замкнутых тел.
        inverted: closed && mesh.signed_volume() < 0.0,
    }
}

/// Связные компоненты по общим рёбрам (DSU).
fn count_shells(mesh: &Mesh) -> usize {
    let n = mesh.tris.len();
    if n == 0 {
        return 0;
    }
    let mut parent: Vec<u32> = (0..n as u32).collect();

    fn find(p: &mut [u32], mut x: u32) -> u32 {
        while p[x as usize] != x {
            p[x as usize] = p[p[x as usize] as usize];
            x = p[x as usize];
        }
        x
    }

    let mut edge_owner: HashMap<(u32, u32), u32> = HashMap::default();
    edge_owner.reserve(n * 3);
    for (fi, t) in mesh.tris.iter().enumerate() {
        let fi = fi as u32;
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            let k = key(a, b);
            match edge_owner.get(&k) {
                Some(&other) => {
                    let ra = find(&mut parent, fi);
                    let rb = find(&mut parent, other);
                    if ra != rb {
                        parent[ra as usize] = rb;
                    }
                }
                None => {
                    edge_owner.insert(k, fi);
                }
            }
        }
    }
    let mut roots = std::collections::HashSet::new();
    for i in 0..n as u32 {
        let r = find(&mut parent, i);
        roots.insert(r);
    }
    roots.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::cube;

    #[test]
    fn closed_cube() {
        let r = analyse(&cube(10.0));
        assert!(r.closed);
        assert_eq!(r.boundary_edges, 0);
        assert_eq!(r.non_manifold_edges, 0);
        assert_eq!(r.shells, 1);
        assert_eq!(r.euler, 2); // V - E + F = 8 - 18 + 12
        assert!(!r.inverted);
    }

    #[test]
    fn open_mesh_detected() {
        let mut m = cube(10.0);
        m.tris.pop(); // убираем грань
        let r = analyse(&m);
        assert!(!r.closed);
        assert!(r.boundary_edges > 0);
    }

    #[test]
    fn separate_touching_bodies_are_not_non_manifold() {
        let first = cube(10.0);
        let mut second = cube(10.0);
        for vertex in &mut second.verts {
            vertex.x += 10.0;
        }
        let r = analyse_bodies(&[first, second]);
        assert!(r.closed);
        assert_eq!(r.non_manifold_edges, 0);
        assert_eq!(r.boundary_edges, 0);
        assert_eq!(r.shells, 2);
        assert_eq!(r.euler, 4);
    }
}
