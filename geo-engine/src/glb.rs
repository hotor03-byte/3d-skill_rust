//! Загрузка glTF 2.0: бинарный GLB и текстовый .gltf с внешними или встроенными буферами.
//!
//! Берём только геометрию: POSITION + индексы, узлы сцены и их трансформации.
//! Материалы, текстуры, скиннинг и анимации игнорируются. По спецификации glTF
//! координаты заданы в метрах, поэтому результат переводится в миллиметры.

use crate::mesh::{LoadedMesh, Mesh};
use anyhow::{Context, Result, bail, ensure};
use parry3d::math::{Mat3, Vec3};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRIANGLES: usize = 5_000_000;
const MAX_BUFFER_BYTES: usize = 256 * 1024 * 1024;
const MAX_TOTAL_BUFFER_BYTES: usize = 512 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const JSON_CHUNK: u32 = 0x4E4F_534A;
const BIN_CHUNK: u32 = 0x004E_4942;

pub fn load(path: &Path) -> Result<LoadedMesh> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let data = std::fs::read(path).with_context(|| format!("чтение {path:?}"))?;
    ensure!(
        data.len() <= 256 * 1024 * 1024,
        "файл glTF больше 256 МиБ ({} байт)",
        data.len()
    );
    let (document, bin) = match ext.as_str() {
        "glb" => read_glb(&data)?,
        "gltf" => (parse_json(&data)?, None),
        other => bail!("неподдерживаемый формат glTF: .{other}"),
    };
    let bodies = build_meshes(&document, bin, path)?;
    ensure!(!bodies.is_empty(), "в glTF нет треугольных примитивов");
    Ok(LoadedMesh {
        bodies,
        source_units: "meter".into(),
        unit_scale_to_mm: 1000.0,
    })
}

fn read_glb(data: &[u8]) -> Result<(Value, Option<&[u8]>)> {
    ensure!(data.len() >= 20, "обрезан заголовок GLB");
    ensure!(&data[0..4] == b"glTF", "неверная сигнатура GLB");
    let version = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    ensure!(
        version == 2,
        "поддерживается только GLB 2.0, получено {version}"
    );
    let declared = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    ensure!(
        declared == data.len(),
        "длина GLB в заголовке {declared} не совпадает с размером файла {}",
        data.len()
    );

    let mut offset = 12usize;
    let mut json: Option<Value> = None;
    let mut bin: Option<&[u8]> = None;
    while offset + 8 <= data.len() {
        let length = u32::from_le_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        let kind = u32::from_le_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]);
        offset += 8;
        ensure!(
            offset + length <= data.len(),
            "блок glTF выходит за границы файла"
        );
        let chunk = &data[offset..offset + length];
        match kind {
            JSON_CHUNK => {
                ensure!(json.is_none(), "в GLB больше одного JSON-блока");
                ensure!(length <= MAX_JSON_BYTES, "JSON-блок GLB больше 16 МиБ");
                json = Some(parse_json(chunk)?);
            }
            BIN_CHUNK => {
                ensure!(bin.is_none(), "в GLB больше одного BIN-блока");
                bin = Some(chunk);
            }
            // спецификация glTF требует пропускать блоки неизвестного типа
            _ => {}
        }
        offset += length;
    }
    let json = json.context("в GLB нет JSON-блока")?;
    Ok((json, bin))
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    ensure!(bytes.len() <= MAX_JSON_BYTES, "JSON glTF больше 16 МиБ");
    let document: Value = serde_json::from_slice(bytes).context("разбор JSON glTF")?;
    ensure!(
        document
            .get("asset")
            .and_then(|a| a.get("version"))
            .and_then(Value::as_str)
            == Some("2.0"),
        "поддерживается только glTF 2.0"
    );
    if let Some(required) = document.get("extensionsRequired").and_then(Value::as_array) {
        ensure!(
            required.is_empty(),
            "обязательные расширения glTF не поддерживаются: {required:?}"
        );
    }
    Ok(document)
}

/// Буферы glTF, разложенные один раз: раньше каждый accessor клонировал весь
/// буфер, и файл с сотней примитивов раздувал память в сто раз.
struct Buffers {
    data: Vec<Vec<u8>>,
}

impl Buffers {
    fn load(document: &Value, bin: Option<&[u8]>, base: &Path) -> Result<Self> {
        let buffers = array(document, "buffers")?;
        let mut data = Vec::with_capacity(buffers.len());
        let mut total = 0usize;
        for (index, buffer) in buffers.iter().enumerate() {
            let declared = json_usize(buffer.get("byteLength"), "byteLength буфера glTF")?;
            ensure!(
                declared <= MAX_BUFFER_BYTES,
                "буфер glTF {index} объявлен больше {MAX_BUFFER_BYTES} байт"
            );
            let bytes = match buffer.get("uri").and_then(Value::as_str) {
                Some(uri) => read_uri(base, uri)?,
                None => {
                    ensure!(
                        index == 0,
                        "буфер glTF {index} без uri: в GLB внешним может быть только буфер 0"
                    );
                    bin.context("в GLB нет BIN-блока")?.to_vec()
                }
            };
            ensure!(
                bytes.len() >= declared,
                "буфер glTF {index} обрезан: {} < {declared}",
                bytes.len()
            );
            total = total.saturating_add(bytes.len());
            ensure!(
                total <= MAX_TOTAL_BUFFER_BYTES,
                "суммарный объём буферов glTF больше {MAX_TOTAL_BUFFER_BYTES} байт"
            );
            data.push(bytes);
        }
        Ok(Self { data })
    }

    fn get(&self, index: usize) -> &[u8] {
        &self.data[index]
    }
}

fn read_uri(base: &Path, uri: &str) -> Result<Vec<u8>> {
    if let Some(payload) = uri.strip_prefix("data:") {
        let (_, encoded) = payload
            .split_once(',')
            .context("во встроенном буфере glTF нет запятой")?;
        return decode_base64(encoded);
    }
    ensure!(
        !uri.contains("://"),
        "сетевые буферы glTF не поддерживаются: {uri}"
    );
    let decoded = percent_decode(uri);
    let relative = Path::new(&decoded);
    ensure!(
        relative.components().all(|component| matches!(
            component,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )),
        "путь буфера glTF выходит за пределы каталога модели: {uri}"
    );
    let path = base.join(relative);
    let data = std::fs::read(&path).with_context(|| format!("чтение буфера {path:?}"))?;
    ensure!(
        data.len() <= MAX_BUFFER_BYTES,
        "внешний буфер glTF больше {MAX_BUFFER_BYTES} байт: {path:?}"
    );
    Ok(data)
}

fn percent_decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|text| u8::from_str_radix(text, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Число из JSON без молчаливого усечения u64 → usize.
fn json_usize(value: Option<&Value>, what: &str) -> Result<usize> {
    let raw = value
        .and_then(Value::as_u64)
        .with_context(|| format!("у {what} нет числа"))?;
    usize::try_from(raw).map_err(|_| anyhow::anyhow!("{what} слишком велико: {raw}"))
}

fn decode_base64(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => bail!("недопустимый символ в base64 буфера glTF"),
        } as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

fn array<'a>(document: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    match document.get(key) {
        Some(Value::Array(items)) => Ok(items),
        Some(_) => bail!("поле glTF {key} должно быть массивом"),
        None => Ok(static_empty()),
    }
}

fn static_empty() -> &'static Vec<Value> {
    static EMPTY: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(Vec::new)
}

fn index_of(value: Option<&Value>, len: usize, what: &str) -> Result<usize> {
    let index = value
        .and_then(Value::as_u64)
        .with_context(|| format!("у {what} нет индекса"))? as usize;
    ensure!(index < len, "{what}: индекс {index} вне диапазона {len}");
    Ok(index)
}

struct Geometry {
    verts: Vec<Vec3>,
    tris: Vec<[u32; 3]>,
}

fn read_positions(
    document: &Value,
    buffers: &Buffers,
    views: &[Value],
    accessor: &Value,
) -> Result<Vec<Vec3>> {
    let count = json_usize(accessor.get("count"), "count accessor POSITION")?;
    ensure!(count > 0, "accessor POSITION пуст");
    ensure!(
        accessor.get("type").and_then(Value::as_str) == Some("VEC3"),
        "POSITION должен быть VEC3"
    );
    ensure!(
        accessor.get("componentType").and_then(Value::as_u64) == Some(5126),
        "POSITION должен быть float32"
    );
    ensure!(
        accessor.get("sparse").is_none(),
        "разреженные accessor glTF не поддерживаются"
    );
    let view = read_view(document, buffers, views, accessor, 12, count)?;
    let stride = view.stride;
    let mut verts = Vec::with_capacity(count);
    for i in 0..count {
        let start = view.start + i * stride;
        ensure!(
            start + 12 <= view.data.len(),
            "POSITION выходит за границы буфера glTF"
        );
        verts.push(read_vec3(&view.data[start..start + 12]));
    }
    Ok(verts)
}

fn read_indices(
    document: &Value,
    buffers: &Buffers,
    views: &[Value],
    accessor: &Value,
) -> Result<Vec<u32>> {
    let count = json_usize(accessor.get("count"), "count accessor индексов")?;
    ensure!(count > 0, "accessor индексов пуст");
    ensure!(
        accessor.get("type").and_then(Value::as_str) == Some("SCALAR"),
        "индексы должны быть SCALAR"
    );
    ensure!(
        accessor.get("normalized").is_none(),
        "нормализованные индексы glTF не поддерживаются"
    );
    ensure!(
        accessor.get("sparse").is_none(),
        "разреженные индексы glTF не поддерживаются"
    );
    let width = match accessor.get("componentType").and_then(Value::as_u64) {
        Some(5121) => 1usize,
        Some(5123) => 2,
        Some(5125) => 4,
        other => bail!("неподдерживаемый тип индексов glTF: {other:?}"),
    };
    let view = read_view(document, buffers, views, accessor, width, count)?;
    ensure!(
        view.stride == width,
        "индексы glTF должны идти подряд, без byteStride"
    );
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start = view.start + i * width;
        ensure!(
            start + width <= view.data.len(),
            "индексы выходят за границы буфера glTF"
        );
        let bytes = &view.data[start..start + width];
        out.push(match width {
            1 => bytes[0] as u32,
            2 => u16::from_le_bytes([bytes[0], bytes[1]]) as u32,
            _ => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        });
    }
    Ok(out)
}

struct View<'a> {
    data: &'a [u8],
    start: usize,
    stride: usize,
}

fn read_view<'a>(
    document: &Value,
    buffers: &'a Buffers,
    views: &[Value],
    accessor: &Value,
    element: usize,
    count: usize,
) -> Result<View<'a>> {
    let view_index = index_of(accessor.get("bufferView"), views.len(), "bufferView")?;
    let view = &views[view_index];
    let buffer_index = index_of(
        view.get("buffer"),
        array(document, "buffers")?.len(),
        "buffer",
    )?;
    let data = buffers.get(buffer_index);
    let view_offset = match view.get("byteOffset") {
        Some(value) => json_usize(Some(value), "byteOffset bufferView")?,
        None => 0,
    };
    let view_length = json_usize(view.get("byteLength"), "byteLength bufferView")?;
    let accessor_offset = match accessor.get("byteOffset") {
        Some(value) => json_usize(Some(value), "byteOffset accessor")?,
        None => 0,
    };
    let stride = match view.get("byteStride") {
        Some(value) => json_usize(Some(value), "byteStride")?,
        None => element,
    };
    ensure!(stride >= element, "byteStride меньше размера элемента glTF");
    ensure!(
        accessor_offset.is_multiple_of(element),
        "смещение accessor не выровнено по размеру элемента"
    );
    // все проверки границ — в u128: значения из JSON могут переполнить usize
    let end = view_offset as u128 + view_length as u128;
    ensure!(
        end <= data.len() as u128,
        "bufferView выходит за границы буфера glTF"
    );
    let needed =
        accessor_offset as u128 + (count.max(1) as u128 - 1) * stride as u128 + element as u128;
    ensure!(
        needed <= view_length as u128,
        "данные accessor выходят за границы bufferView glTF"
    );
    let start = view_offset + accessor_offset;
    Ok(View {
        data,
        start,
        stride,
    })
}

fn read_vec3(bytes: &[u8]) -> Vec3 {
    Vec3::new(
        f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
    )
}

fn read_geometry(document: &Value, buffers: &Buffers, primitive: &Value) -> Result<Geometry> {
    let views = array(document, "bufferViews")?;
    let accessors = array(document, "accessors")?;
    let attributes = primitive
        .get("attributes")
        .and_then(Value::as_object)
        .context("у примитива glTF нет attributes")?;
    let position = attributes
        .get("POSITION")
        .context("у примитива glTF нет POSITION")?;
    let accessor = accessors
        .get(index_of(
            Some(position),
            accessors.len(),
            "accessor POSITION",
        )?)
        .context("accessor POSITION не найден")?;
    let verts = read_positions(document, buffers, views, accessor)?;

    let indices = match primitive.get("indices") {
        Some(value) => {
            let accessor = accessors
                .get(index_of(Some(value), accessors.len(), "accessor индексов")?)
                .context("accessor индексов не найден")?;
            read_indices(document, buffers, views, accessor)?
        }
        None => {
            ensure!(
                verts.len() <= u32::MAX as usize,
                "в примитиве glTF больше {} вершин без индексов",
                u32::MAX
            );
            (0..verts.len() as u32).collect()
        }
    };
    ensure!(indices.len() % 3 == 0, "число индексов glTF не кратно трём");
    ensure!(
        indices.len() / 3 <= MAX_TRIANGLES,
        "примитив glTF содержит больше {MAX_TRIANGLES} треугольников"
    );
    let mut tris = Vec::with_capacity(indices.len() / 3);
    let (chunks, _) = indices.as_chunks::<3>();
    for chunk in chunks {
        for &i in chunk {
            ensure!(
                (i as usize) < verts.len(),
                "индекс glTF {i} вне диапазона вершин {}",
                verts.len()
            );
        }
        tris.push([chunk[0], chunk[1], chunk[2]]);
    }
    Ok(Geometry { verts, tris })
}

#[derive(Clone, Copy)]
struct Transform {
    rotation: Mat3,
    translation: Vec3,
}

impl Transform {
    const IDENTITY: Self = Self {
        rotation: Mat3::IDENTITY,
        translation: Vec3::ZERO,
    };

    fn apply(&self, v: Vec3) -> Vec3 {
        self.rotation * v + self.translation
    }

    fn then(&self, child: &Transform) -> Transform {
        Transform {
            rotation: self.rotation * child.rotation,
            translation: self.rotation * child.translation + self.translation,
        }
    }

    fn determinant(&self) -> f32 {
        self.rotation.determinant()
    }
}

fn node_transform(node: &Value) -> Result<Transform> {
    if let Some(matrix) = node.get("matrix").and_then(Value::as_array) {
        ensure!(
            matrix.len() == 16,
            "matrix узла glTF должна содержать 16 чисел"
        );
        let m: Vec<f32> = matrix
            .iter()
            .map(|v| v.as_f64().unwrap_or(f64::NAN) as f32)
            .collect();
        ensure!(
            m.iter().all(|v| v.is_finite()),
            "matrix узла содержит NaN/Infinity"
        );
        // glTF хранит матрицу по столбцам
        let rotation = Mat3::from_cols(
            Vec3::new(m[0], m[1], m[2]),
            Vec3::new(m[4], m[5], m[6]),
            Vec3::new(m[8], m[9], m[10]),
        );
        return Ok(Transform {
            rotation,
            translation: Vec3::new(m[12], m[13], m[14]),
        });
    }
    let translation = match node.get("translation").and_then(Value::as_array) {
        Some(values) => read_vec3_json(values)?,
        None => Vec3::ZERO,
    };
    let rotation = match node.get("rotation").and_then(Value::as_array) {
        Some(values) => {
            ensure!(
                values.len() == 4,
                "rotation узла glTF должен содержать 4 числа"
            );
            let q: Vec<f32> = values
                .iter()
                .map(|v| v.as_f64().unwrap_or(f64::NAN) as f32)
                .collect();
            ensure!(
                q.iter().all(|v| v.is_finite()),
                "rotation узла содержит NaN/Infinity"
            );
            let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
            let norm = (x * x + y * y + z * z + w * w).sqrt();
            ensure!(norm > 1e-6, "rotation узла вырожден");
            let (x, y, z, w) = (x / norm, y / norm, z / norm, w / norm);
            Mat3::from_cols(
                Vec3::new(
                    1.0 - 2.0 * (y * y + z * z),
                    2.0 * (x * y + z * w),
                    2.0 * (x * z - y * w),
                ),
                Vec3::new(
                    2.0 * (x * y - z * w),
                    1.0 - 2.0 * (x * x + z * z),
                    2.0 * (y * z + x * w),
                ),
                Vec3::new(
                    2.0 * (x * z + y * w),
                    2.0 * (y * z - x * w),
                    1.0 - 2.0 * (x * x + y * y),
                ),
            )
        }
        None => Mat3::IDENTITY,
    };
    Ok(Transform {
        rotation,
        translation,
    })
}

fn read_vec3_json(values: &[Value]) -> Result<Vec3> {
    ensure!(values.len() == 3, "вектор glTF должен содержать 3 числа");
    let v: Vec<f32> = values
        .iter()
        .map(|value| value.as_f64().unwrap_or(f64::NAN) as f32)
        .collect();
    ensure!(
        v.iter().all(|value| value.is_finite()),
        "вектор glTF содержит NaN/Infinity"
    );
    Ok(Vec3::new(v[0], v[1], v[2]))
}

fn build_meshes(document: &Value, bin: Option<&[u8]>, path: &Path) -> Result<Vec<Mesh>> {
    let base = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let buffers = Buffers::load(document, bin, &base)?;
    let nodes = array(document, "nodes")?;
    let meshes = array(document, "meshes")?;

    let roots: Vec<usize> = match document.get("scenes").and_then(Value::as_array) {
        Some(scenes) => {
            let scene_index = document.get("scene").and_then(Value::as_u64).unwrap_or(0) as usize;
            match scenes.get(scene_index) {
                Some(scene) => scene
                    .get("nodes")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_u64)
                            .map(|i| i as usize)
                            .collect()
                    })
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        }
        None => (0..nodes.len()).collect(),
    };

    let mut bodies = Vec::new();
    let mut visited: HashSet<usize> = HashSet::new();
    let mut triangles = 0usize;
    for root in roots {
        ensure!(root < nodes.len(), "узел сцены {root} не найден");
        walk(
            document,
            &buffers,
            nodes,
            meshes,
            root,
            Transform::IDENTITY,
            0,
            &mut visited,
            &mut triangles,
            &mut bodies,
        )?;
    }
    Ok(bodies)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    document: &Value,
    buffers: &Buffers,
    nodes: &[Value],
    meshes: &[Value],
    node_index: usize,
    parent: Transform,
    depth: usize,
    visited: &mut HashSet<usize>,
    triangles: &mut usize,
    bodies: &mut Vec<Mesh>,
) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "иерархия узлов glTF глубже {MAX_DEPTH}");
    ensure!(
        visited.insert(node_index),
        "узел glTF {node_index} встречается повторно: цикл или несколько родителей"
    );
    let node = &nodes[node_index];
    let transform = parent.then(&node_transform(node)?);

    if let Some(mesh_value) = node.get("mesh") {
        let mesh_index = index_of(Some(mesh_value), meshes.len(), "mesh")?;
        let mesh = &meshes[mesh_index];
        let primitives = mesh
            .get("primitives")
            .and_then(Value::as_array)
            .context("у mesh glTF нет primitives")?;
        for primitive in primitives {
            let mode = primitive.get("mode").and_then(Value::as_u64).unwrap_or(4);
            ensure!(
                mode == 4,
                "поддерживаются только примитивы TRIANGLES, получено mode={mode}"
            );
            let geometry = read_geometry(document, buffers, primitive)?;
            *triangles = triangles.saturating_add(geometry.tris.len());
            ensure!(
                *triangles <= MAX_TRIANGLES,
                "glTF содержит больше {MAX_TRIANGLES} треугольников"
            );
            let flip = transform.determinant() < 0.0;
            let mut verts: Vec<Vec3> = geometry.verts.iter().map(|v| transform.apply(*v)).collect();
            for v in &mut verts {
                *v *= 1000.0;
            }
            let mut tris = geometry.tris;
            if flip {
                for t in &mut tris {
                    t.swap(1, 2);
                }
            }
            bodies.push(Mesh { verts, tris });
        }
    }

    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            let child_index = index_of(Some(child), nodes.len(), "дочерний узел")?;
            walk(
                document,
                buffers,
                nodes,
                meshes,
                child_index,
                transform,
                depth + 1,
                visited,
                triangles,
                bodies,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube_gltf() -> (Value, Vec<u8>) {
        let positions: [f32; 24] = [
            -0.005, -0.005, -0.005, 0.005, -0.005, -0.005, 0.005, 0.005, -0.005, -0.005, 0.005,
            -0.005, -0.005, -0.005, 0.005, 0.005, -0.005, 0.005, 0.005, 0.005, 0.005, -0.005,
            0.005, 0.005,
        ];
        let indices: [u16; 36] = [
            0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 2, 3, 7, 2, 7, 6, 1, 2, 6, 1, 6,
            5, 3, 0, 4, 3, 4, 7,
        ];
        let mut bin = Vec::new();
        for value in positions {
            bin.extend_from_slice(&value.to_le_bytes());
        }
        for value in indices {
            bin.extend_from_slice(&value.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let index_offset = positions.len() * 4;
        let index_bytes = indices.len() * 2;
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "translation": [0.0, 0.0, 0.0]}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": index_offset},
                {"buffer": 0, "byteOffset": index_offset, "byteLength": index_bytes}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 8, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": 36, "type": "SCALAR"}
            ]
        });
        (document, bin)
    }

    fn write_glb(path: &Path, document: &Value, bin: &[u8], extra: &[(u32, &[u8])]) {
        let mut json = serde_json::to_vec(document).unwrap();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut data = Vec::new();
        data.extend_from_slice(b"glTF");
        data.extend_from_slice(&2u32.to_le_bytes());
        let mut total = 12 + 8 + json.len() + 8 + bin.len();
        for (_, chunk) in extra {
            total += 8 + chunk.len();
        }
        data.extend_from_slice(&(total as u32).to_le_bytes());
        data.extend_from_slice(&(json.len() as u32).to_le_bytes());
        data.extend_from_slice(&JSON_CHUNK.to_le_bytes());
        data.extend_from_slice(&json);
        for (kind, chunk) in extra {
            data.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            data.extend_from_slice(&kind.to_le_bytes());
            data.extend_from_slice(chunk);
        }
        data.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        data.extend_from_slice(&BIN_CHUNK.to_le_bytes());
        data.extend_from_slice(bin);
        std::fs::write(path, &data).unwrap();
    }

    #[test]
    fn glb_cube_is_loaded_in_millimetres() {
        let (document, bin) = cube_gltf();
        let path = std::env::temp_dir().join("geo-engine-glb-test.glb");
        write_glb(&path, &document, &bin, &[]);

        let loaded = load(&path).expect("GLB должен читаться");
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded.source_units, "meter");
        assert_eq!(loaded.unit_scale_to_mm, 1000.0);
        assert_eq!(loaded.bodies.len(), 1);
        let mesh = &loaded.bodies[0];
        assert_eq!(mesh.tris.len(), 12);
        let bbox = mesh.bbox();
        for axis in 0..3 {
            assert!(
                (bbox.size[axis] - 10.0).abs() < 1e-4,
                "ось {axis}: {:?}",
                bbox.size
            );
        }
        assert!((mesh.signed_volume().abs() - 1000.0).abs() < 1e-2);
    }

    #[test]
    fn unknown_chunk_is_ignored() {
        let (document, bin) = cube_gltf();
        let path = std::env::temp_dir().join("geo-engine-glb-unknown.glb");
        write_glb(&path, &document, &bin, &[(0x1234_5678, b"ignored")]);
        let loaded = load(&path);
        let _ = std::fs::remove_file(&path);
        let loaded = loaded.expect("неизвестный блок glTF должен пропускаться");
        assert_eq!(loaded.bodies[0].tris.len(), 12);
    }

    #[test]
    fn huge_accessor_count_is_rejected_without_allocation() {
        let (mut document, bin) = cube_gltf();
        document["accessors"][0]["count"] = serde_json::json!(1u64 << 62);
        let path = std::env::temp_dir().join("geo-engine-glb-count.glb");
        write_glb(&path, &document, &bin, &[]);
        let result = load(&path);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err(), "count 2^62 должен отклоняться");
    }

    #[test]
    fn buffer_uri_outside_model_directory_is_rejected() {
        let (mut document, _) = cube_gltf();
        document["buffers"][0]["uri"] = serde_json::json!("../secret.bin");
        let path = std::env::temp_dir().join("geo-engine-gltf-traversal.gltf");
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        let result = load(&path);
        let _ = std::fs::remove_file(&path);
        assert!(
            result.is_err(),
            "буфер вне каталога модели должен отклоняться"
        );
    }

    #[test]
    fn base64_decoder_matches_known_vector() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello".to_vec());
        assert_eq!(decode_base64("aGk=").unwrap(), b"hi".to_vec());
        assert!(decode_base64("****").is_err());
    }

    #[test]
    fn required_extensions_are_rejected() {
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "extensionsRequired": ["KHR_draco_mesh_compression"]
        });
        assert!(parse_json(&serde_json::to_vec(&document).unwrap()).is_err());
    }

    #[test]
    fn wrong_version_is_rejected() {
        let document = serde_json::json!({"asset": {"version": "1.0"}});
        assert!(parse_json(&serde_json::to_vec(&document).unwrap()).is_err());
    }

    #[test]
    fn rotation_matrix_is_orthonormal() {
        let node = serde_json::json!({
            "rotation": [0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2]
        });
        let t = node_transform(&node).unwrap();
        let m = t.rotation;
        let identity = m.transpose() * m;
        let rows = [identity.x_axis, identity.y_axis, identity.z_axis];
        for (i, row) in rows.iter().enumerate() {
            let values = [row.x, row.y, row.z];
            for (j, value) in values.iter().enumerate() {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!(
                    (value - expected).abs() < 1e-5,
                    "элемент ({i},{j}) = {value}"
                );
            }
        }
        assert!((t.determinant() - 1.0).abs() < 1e-5);
    }
}
