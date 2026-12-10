use crate::mesh::{LoadedMesh, Mesh};
use anyhow::{Context, Result, bail, ensure};
use parry3d::math::{Mat3, Vec3};
use rustc_hash::FxHashMap as HashMap;
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

const MODEL_ENTRY_LIMIT: u64 = 256 * 1024 * 1024;
const TOTAL_MODEL_LIMIT: u64 = 512 * 1024 * 1024;
const RELS_ENTRY_LIMIT: u64 = 1024 * 1024;
const MAX_TRIANGLES: usize = 5_000_000;
/// Сколько разворачиваний объектов допустимо: компонент без треугольников не
/// растит счётчик треугольников, а DAG из 60 объектов даёт 2^60 листьев.
const MAX_EXPANDED_OBJECTS: usize = 1_000_000;
const MAX_COMPONENT_DEPTH: usize = 64;
const MAX_MODEL_PARTS: usize = 256;

#[derive(Clone, Copy)]
struct Transform {
    basis: Mat3,
    translation: Vec3,
}

impl Transform {
    const IDENTITY: Self = Self {
        basis: Mat3::IDENTITY,
        translation: Vec3::ZERO,
    };

    fn parse(value: &str) -> Result<Self> {
        let values: Vec<f32> = value
            .split_whitespace()
            .map(|v| {
                v.parse::<f32>()
                    .map_err(|_| anyhow::anyhow!("неверное число в transform: {v:?}"))
            })
            .collect::<Result<_>>()?;
        ensure!(values.len() == 12, "transform должен содержать 12 чисел");
        ensure!(
            values.iter().all(|v| v.is_finite()),
            "transform содержит не-конечное число"
        );
        Ok(Self {
            basis: Mat3::from_cols(
                Vec3::new(values[0], values[3], values[6]),
                Vec3::new(values[1], values[4], values[7]),
                Vec3::new(values[2], values[5], values[8]),
            ),
            translation: Vec3::new(values[9], values[10], values[11]),
        })
    }

    fn compose(self, child: Self) -> Self {
        Self {
            basis: self.basis * child.basis,
            translation: self.basis * child.translation + self.translation,
        }
    }

    fn apply(self, point: Vec3) -> Vec3 {
        self.basis * point + self.translation
    }
}

#[derive(Clone)]
enum Object {
    Mesh {
        vertices: Vec<Vec3>,
        triangles: Vec<[u32; 3]>,
    },
    Components(Vec<Component>),
}

#[derive(Clone)]
struct Component {
    object_id: u32,
    transform: Transform,
    path: Option<String>,
}

#[derive(Clone)]
struct BuildItem {
    object_id: u32,
    transform: Transform,
}

#[derive(Default)]
struct ParsedModel {
    objects: HashMap<u32, Object>,
    build: Vec<BuildItem>,
}

struct Loader<'a> {
    archive: &'a mut zip::ZipArchive<File>,
    models: HashMap<String, ParsedModel>,
    unit_name: &'static str,
    unit_scale: f32,
    total_xml_bytes: u64,
    triangle_count: usize,
    expanded_objects: usize,
}

impl Loader<'_> {
    fn ensure_model(&mut self, path: &str) -> Result<()> {
        if self.models.contains_key(path) {
            return Ok(());
        }
        ensure!(
            self.models.len() < MAX_MODEL_PARTS,
            "3MF содержит больше {MAX_MODEL_PARTS} model parts"
        );
        let xml = read_entry(self.archive, path, MODEL_ENTRY_LIMIT)?;
        ensure!(
            self.total_xml_bytes + xml.len() as u64 <= TOTAL_MODEL_LIMIT,
            "суммарный XML 3MF превышает лимит {TOTAL_MODEL_LIMIT} байт"
        );
        let (model, unit_name, unit_scale) = parse_model(&xml, path)?;
        ensure!(
            unit_name == self.unit_name && unit_scale == self.unit_scale,
            "model part {path:?} использует другие единицы: {unit_name}"
        );
        self.total_xml_bytes += xml.len() as u64;
        self.models.insert(path.to_string(), model);
        Ok(())
    }
}

pub fn load(path: &Path) -> Result<LoadedMesh> {
    let file = File::open(path).with_context(|| format!("открытие 3MF {path:?}"))?;
    let mut archive = zip::ZipArchive::new(file).context("не удалось открыть ZIP-архив 3MF")?;
    let rels = read_entry(&mut archive, "_rels/.rels", RELS_ENTRY_LIMIT)?;
    let model_path = normalize_path("", &model_path(&rels)?)?;
    let root_xml = read_entry(&mut archive, &model_path, MODEL_ENTRY_LIMIT)?;
    let root_document =
        roxmltree::Document::parse(&root_xml).context("неверный XML 3D-модели 3MF")?;
    let (unit_name, unit_scale) = parse_unit(
        root_document
            .root_element()
            .attribute("unit")
            .unwrap_or("millimeter"),
    )?;
    drop(root_document);

    let mut loader = Loader {
        archive: &mut archive,
        models: HashMap::default(),
        unit_name,
        unit_scale,
        total_xml_bytes: root_xml.len() as u64,
        triangle_count: 0,
        expanded_objects: 0,
    };
    let (root_model, _, _) = parse_model(&root_xml, &model_path)?;
    loader.models.insert(model_path.clone(), root_model);
    let build = loader.models[&model_path].build.clone();
    let mut bodies = Vec::new();
    let mut component_path = HashSet::new();
    for item in build {
        append_object(
            &mut loader,
            &model_path,
            item.object_id,
            item.transform,
            &mut component_path,
            0,
            &mut bodies,
        )?;
    }
    ensure!(!bodies.is_empty(), "3MF не содержит треугольников");
    for body in &mut bodies {
        for vertex in &mut body.verts {
            *vertex *= unit_scale;
        }
    }
    Ok(LoadedMesh {
        bodies,
        source_units: unit_name.into(),
        unit_scale_to_mm: unit_scale,
    })
}

fn read_entry<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Result<String> {
    let entry = archive
        .by_name(name)
        .with_context(|| format!("в 3MF нет записи {name:?}"))?;
    ensure!(
        entry.size() <= limit,
        "запись 3MF {name:?} превышает лимит {limit} байт"
    );
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "запись 3MF {name:?} превышает лимит"
    );
    String::from_utf8(bytes).with_context(|| format!("запись 3MF {name:?} не является UTF-8"))
}

fn model_path(rels: &str) -> Result<String> {
    let document = roxmltree::Document::parse(rels).context("неверный XML отношений 3MF")?;
    for relationship in document
        .descendants()
        .filter(|n| n.tag_name().name() == "Relationship")
    {
        let rel_type = relationship.attribute("Type").unwrap_or_default();
        if rel_type.ends_with("/3dmodel") {
            let target = relationship
                .attribute("Target")
                .context("у отношения 3D-модели нет Target")?;
            let target = target.split('#').next().unwrap_or(target);
            ensure!(!target.is_empty(), "пустой Target 3D-модели");
            return Ok(target.to_string());
        }
    }
    bail!("в 3MF не найдено отношение 3D-модели")
}

fn normalize_path(base: &str, target: &str) -> Result<String> {
    let combined = if target.starts_with('/') {
        target.trim_start_matches('/').to_string()
    } else {
        let parent = base.rsplit_once('/').map_or("", |(dir, _)| dir);
        if parent.is_empty() {
            target.to_string()
        } else {
            format!("{parent}/{target}")
        }
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in combined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    bail!("путь 3MF выходит за корень архива: {target:?}");
                }
            }
            value => parts.push(value),
        }
    }
    ensure!(!parts.is_empty(), "пустой путь model part 3MF");
    Ok(parts.join("/"))
}

fn parse_model(xml: &str, path: &str) -> Result<(ParsedModel, &'static str, f32)> {
    let document = roxmltree::Document::parse(xml)
        .with_context(|| format!("неверный XML model part {path:?}"))?;
    let root = document.root_element();
    ensure!(
        root.tag_name().name() == "model",
        "корневой элемент 3MF не model"
    );
    let (unit_name, unit_scale) = parse_unit(root.attribute("unit").unwrap_or("millimeter"))?;
    let mut model = ParsedModel::default();

    for node in root.children().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "resources" => {
                for object in node
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "object")
                {
                    let id = parse_id(object.attribute("id"), "id объекта")?;
                    ensure!(
                        !model.objects.contains_key(&id),
                        "повторный ID объекта 3MF в {path:?}: {id}"
                    );
                    let object_type = object.attribute("type").unwrap_or("model");
                    ensure!(
                        object_type == "model",
                        "неподдерживаемый тип объекта 3MF: {object_type}"
                    );
                    let parsed = if let Some(mesh) = object
                        .children()
                        .find(|n| n.is_element() && n.tag_name().name() == "mesh")
                    {
                        Object::Mesh {
                            vertices: parse_vertices(mesh)?,
                            triangles: parse_triangles(mesh)?,
                        }
                    } else {
                        let components_node = object
                            .children()
                            .find(|n| n.is_element() && n.tag_name().name() == "components")
                            .with_context(|| {
                                format!("объект 3MF {id} не содержит mesh или components")
                            })?;
                        let components = components_node
                            .children()
                            .filter(|n| n.is_element() && n.tag_name().name() == "component")
                            .map(|component| {
                                let object_id = parse_id(
                                    component.attribute("objectid"),
                                    "objectid компонента",
                                )?;
                                let transform = component
                                    .attribute("transform")
                                    .map(Transform::parse)
                                    .transpose()?
                                    .unwrap_or(Transform::IDENTITY);
                                let path = attribute_local(component, "path")
                                    .map(|target| normalize_path(path, target))
                                    .transpose()?;
                                Ok(Component {
                                    object_id,
                                    transform,
                                    path,
                                })
                            })
                            .collect::<Result<Vec<_>>>()?;
                        ensure!(
                            !components.is_empty(),
                            "объект 3MF {id} не содержит components"
                        );
                        Object::Components(components)
                    };
                    model.objects.insert(id, parsed);
                }
            }
            "build" => {
                for item in node
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "item")
                {
                    let object_id = parse_id(item.attribute("objectid"), "objectid build item")?;
                    let transform = item
                        .attribute("transform")
                        .map(Transform::parse)
                        .transpose()?
                        .unwrap_or(Transform::IDENTITY);
                    model.build.push(BuildItem {
                        object_id,
                        transform,
                    });
                }
            }
            _ => {}
        }
    }
    Ok((model, unit_name, unit_scale))
}

fn attribute_local<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn parse_id(value: Option<&str>, field: &str) -> Result<u32> {
    let value = value.with_context(|| format!("у элемента 3MF нет {field}"))?;
    let id = value
        .parse::<u32>()
        .with_context(|| format!("неверный {field}: {value:?}"))?;
    // ST_ResourceID в схеме 3MF — xs:positiveInteger с maxExclusive 2147483648
    ensure!(
        id != 0 && id < 2_147_483_648,
        "{field} вне диапазона 1..2147483648: {id}"
    );
    Ok(id)
}

fn parse_unit(unit: &str) -> Result<(&'static str, f32)> {
    match unit {
        "micron" => Ok(("micron", 0.001)),
        "millimeter" => Ok(("millimeter", 1.0)),
        "centimeter" => Ok(("centimeter", 10.0)),
        "inch" => Ok(("inch", 25.4)),
        "foot" => Ok(("foot", 304.8)),
        "meter" => Ok(("meter", 1000.0)),
        _ => bail!("неподдерживаемые единицы 3MF: {unit:?}"),
    }
}

fn parse_vertices(mesh: roxmltree::Node<'_, '_>) -> Result<Vec<Vec3>> {
    let vertices = mesh
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "vertices")
        .context("mesh 3MF не содержит vertices")?;
    let mut result = Vec::new();
    for vertex in vertices
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "vertex")
    {
        let x = vertex.attribute("x").context("vertex 3MF не содержит x")?;
        let y = vertex.attribute("y").context("vertex 3MF не содержит y")?;
        let z = vertex.attribute("z").context("vertex 3MF не содержит z")?;
        let mut coords = [0.0f32; 3];
        for (slot, value) in coords.iter_mut().zip([x, y, z]) {
            *slot = value
                .parse::<f32>()
                .map_err(|_| anyhow::anyhow!("неверная координата vertex: {value:?}"))?;
        }
        ensure!(
            coords.iter().all(|v| v.is_finite()),
            "vertex 3MF содержит не-конечные координаты"
        );
        result.push(Vec3::new(coords[0], coords[1], coords[2]));
    }
    ensure!(!result.is_empty(), "vertices 3MF пусты");
    Ok(result)
}

fn parse_triangles(mesh: roxmltree::Node<'_, '_>) -> Result<Vec<[u32; 3]>> {
    let triangles = mesh
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "triangles")
        .context("mesh 3MF не содержит triangles")?;
    let mut result = Vec::new();
    for triangle in triangles
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "triangle")
    {
        let mut indices = [0u32; 3];
        for (slot, name) in indices.iter_mut().zip(["v1", "v2", "v3"]) {
            let value = triangle
                .attribute(name)
                .with_context(|| format!("triangle 3MF не содержит {name}"))?;
            *slot = value
                .parse::<u32>()
                .with_context(|| format!("неверный индекс {name}: {value:?}"))?;
        }
        result.push(indices);
    }
    Ok(result)
}

fn append_object(
    loader: &mut Loader<'_>,
    model_path: &str,
    object_id: u32,
    transform: Transform,
    active: &mut HashSet<(String, u32)>,
    depth: usize,
    output: &mut Vec<Mesh>,
) -> Result<()> {
    ensure!(
        depth <= MAX_COMPONENT_DEPTH,
        "слишком глубокая вложенность компонентов 3MF"
    );
    let key = (model_path.to_string(), object_id);
    ensure!(
        active.insert(key.clone()),
        "цикл компонентов 3MF: {model_path:?} object {object_id}"
    );
    loader.expanded_objects += 1;
    ensure!(
        loader.expanded_objects <= MAX_EXPANDED_OBJECTS,
        "3MF разворачивает больше {MAX_EXPANDED_OBJECTS} объектов (подозрительный граф компонентов)"
    );
    loader.ensure_model(model_path)?;
    let object = loader
        .models
        .get(model_path)
        .and_then(|model| model.objects.get(&object_id))
        .with_context(|| format!("не найден объект 3MF {object_id} в {model_path:?}"))?
        .clone();
    match object {
        Object::Mesh {
            vertices,
            triangles,
        } => {
            let mut body = Mesh {
                verts: vertices.iter().map(|v| transform.apply(*v)).collect(),
                tris: Vec::with_capacity(triangles.len()),
            };
            let flip = transform.basis.determinant() < 0.0;
            for triangle in triangles {
                let mut t = triangle;
                ensure!(
                    t.iter().all(|i| (*i as usize) < vertices.len()),
                    "индекс triangle 3MF вне vertices"
                );
                if flip {
                    t.swap(1, 2);
                }
                body.tris.push(t);
                loader.triangle_count += 1;
                ensure!(
                    loader.triangle_count <= MAX_TRIANGLES,
                    "3MF содержит больше {MAX_TRIANGLES} треугольников"
                );
            }
            output.push(body);
        }
        Object::Components(components) => {
            for component in components {
                let target_path = component.path.unwrap_or_else(|| model_path.to_string());
                append_object(
                    loader,
                    &target_path,
                    component.object_id,
                    transform.compose(component.transform),
                    active,
                    depth + 1,
                    output,
                )?;
            }
        }
    }
    active.remove(&key);
    Ok(())
}

// ---------------------------------------------------------------- запись пакета

/// Объект для записи в 3MF: имя (попадает в Bambu-метаданные), геометрия в мм
/// и слот экструдера (AMS, 1..=16).
pub struct ExportObject<'a> {
    pub name: String,
    pub mesh: &'a Mesh,
    pub extruder: u8,
}

/// Пластина 3MF: имя и объекты на ней. Пластины независимы, координаты объектов
/// не пересчитываются: каждая пластина - своя система координат стола.
pub struct ExportPlate<'a> {
    pub name: String,
    pub objects: Vec<ExportObject<'a>>,
}

impl<'a> ExportPlate<'a> {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            objects: Vec::new(),
        }
    }

    pub fn push(&mut self, name: impl Into<String>, mesh: &'a Mesh, extruder: u8) {
        self.objects.push(ExportObject {
            name: name.into(),
            mesh,
            extruder,
        });
    }
}

const CONTENT_TYPES: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
    "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n",
    " <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n",
    " <Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/>\n",
    " <Default Extension=\"png\" ContentType=\"image/png\"/>\n",
    " <Default Extension=\"gcode\" ContentType=\"text/x.gcode\"/>\n",
    "</Types>\n",
);

const ROOT_RELS: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
    "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n",
    " <Relationship Target=\"/3D/3dmodel.model\" Id=\"rel-1\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/>\n",
    "</Relationships>\n",
);

fn entry_options() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)
}

fn write_bytes_entry<W: Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    name: &str,
    bytes: &[u8],
) -> Result<()> {
    zip.start_file(name, entry_options())
        .with_context(|| format!("создание записи 3MF {name:?}"))?;
    zip.write_all(bytes)
        .with_context(|| format!("запись записи 3MF {name:?}"))?;
    Ok(())
}

fn write_model_xml<W: Write>(w: &mut W, plates: &[ExportPlate<'_>]) -> Result<()> {
    let objects: Vec<&ExportObject<'_>> = plates
        .iter()
        .flat_map(|plate| plate.objects.iter())
        .collect();
    writeln!(w, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        w,
        "<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">"
    )?;
    writeln!(
        w,
        " <metadata name=\"Application\">geo-engine-{}</metadata>",
        env!("CARGO_PKG_VERSION")
    )?;
    writeln!(w, " <resources>")?;
    for (index, object) in objects.iter().enumerate() {
        writeln!(w, "  <object id=\"{}\" type=\"model\">", index + 1)?;
        writeln!(w, "   <mesh>")?;
        writeln!(w, "    <vertices>")?;
        for v in &object.mesh.verts {
            writeln!(
                w,
                "     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>",
                v.x, v.y, v.z
            )?;
        }
        writeln!(w, "    </vertices>")?;
        writeln!(w, "    <triangles>")?;
        for t in &object.mesh.tris {
            writeln!(
                w,
                "     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>",
                t[0], t[1], t[2]
            )?;
        }
        writeln!(w, "    </triangles>")?;
        writeln!(w, "   </mesh>")?;
        writeln!(w, "  </object>")?;
    }
    writeln!(w, " </resources>")?;
    writeln!(w, " <build>")?;
    for index in 0..objects.len() {
        writeln!(w, "  <item objectid=\"{}\"/>", index + 1)?;
    }
    writeln!(w, " </build>")?;
    writeln!(w, "</model>")?;
    Ok(())
}

/// Метаданные Bambu Studio: имена объектов, экструдер и состав пластин.
/// Формат сверен с экспортом Bambu Studio (`Metadata/model_settings.config`):
/// все объекты описаны один раз, пластины перечисляют свои `model_instance`.
fn write_model_settings<W: Write>(w: &mut W, plates: &[ExportPlate<'_>]) -> Result<()> {
    writeln!(w, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(w, "<config>")?;
    let mut ids = Vec::with_capacity(plates.len());
    let mut next_id = 0usize;
    for plate in plates {
        let mut plate_ids = Vec::with_capacity(plate.objects.len());
        for object in &plate.objects {
            next_id += 1;
            plate_ids.push(next_id);
            writeln!(w, "  <object id=\"{next_id}\">")?;
            writeln!(
                w,
                "    <metadata key=\"name\" value=\"{}\"/>",
                xml_escape(&object.name)
            )?;
            writeln!(
                w,
                "    <metadata key=\"extruder\" value=\"{}\"/>",
                object.extruder
            )?;
            writeln!(
                w,
                "    <metadata face_count=\"{}\"/>",
                object.mesh.tris.len()
            )?;
            writeln!(w, "  </object>")?;
        }
        ids.push(plate_ids);
    }
    for (index, plate) in plates.iter().enumerate() {
        writeln!(w, "  <plate>")?;
        writeln!(
            w,
            "    <metadata key=\"plater_id\" value=\"{}\"/>",
            index + 1
        )?;
        writeln!(
            w,
            "    <metadata key=\"plater_name\" value=\"{}\"/>",
            xml_escape(&plate.name)
        )?;
        writeln!(w, "    <metadata key=\"locked\" value=\"false\"/>")?;
        for id in &ids[index] {
            writeln!(w, "    <model_instance>")?;
            writeln!(w, "      <metadata key=\"object_id\" value=\"{id}\"/>")?;
            writeln!(w, "      <metadata key=\"instance_id\" value=\"0\"/>")?;
            writeln!(w, "      <metadata key=\"identify_id\" value=\"{id}\"/>")?;
            writeln!(w, "    </model_instance>")?;
        }
        writeln!(w, "  </plate>")?;
    }
    writeln!(w, "</config>")?;
    Ok(())
}

fn xml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            // XML 1.0 запрещает управляющие символы и не-символы (U+xFFFE, U+xFFFF)
            c if c.is_control() || (c as u32 & 0xFFFE) == 0xFFFE => {}
            c => out.push(c),
        }
    }
    out
}

/// Записывает 3MF-пакет: геометрию в мм плюс метаданные Bambu Studio.
/// `plates` — пластины с объектами (минимум одна, каждая непустая);
/// `project_settings` — готовое содержимое `Metadata/project_settings.config`
/// (JSON профиля печати); без него пакет остаётся геометрией без настроек.
pub fn write_package(
    path: &Path,
    plates: &[ExportPlate<'_>],
    project_settings: Option<&[u8]>,
) -> Result<()> {
    ensure!(!plates.is_empty(), "нет пластин для записи 3MF");
    for (index, plate) in plates.iter().enumerate() {
        ensure!(
            !plate.objects.is_empty(),
            "пластина {} не содержит объектов",
            index + 1
        );
        for object in &plate.objects {
            ensure!(
                !object.name.is_empty(),
                "у объекта на пластине {} пустое имя",
                index + 1
            );
            ensure!(
                (1..=16).contains(&object.extruder),
                "экструдер {:?} вне диапазона 1..=16",
                object.extruder
            );
            object
                .mesh
                .validate()
                .with_context(|| format!("объект {:?}", object.name))?;
        }
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("временный файл рядом с {path:?}"))?;
    let mut zip = zip::ZipWriter::new(temp);

    write_bytes_entry(&mut zip, "[Content_Types].xml", CONTENT_TYPES.as_bytes())?;
    write_bytes_entry(&mut zip, "_rels/.rels", ROOT_RELS.as_bytes())?;

    zip.start_file("3D/3dmodel.model", entry_options())
        .context("создание записи 3D/3dmodel.model")?;
    {
        let mut w = std::io::BufWriter::new(&mut zip);
        write_model_xml(&mut w, plates)?;
        w.flush()?;
    }

    zip.start_file("Metadata/model_settings.config", entry_options())
        .context("создание записи Metadata/model_settings.config")?;
    {
        let mut w = std::io::BufWriter::new(&mut zip);
        write_model_settings(&mut w, plates)?;
        w.flush()?;
    }

    if let Some(settings) = project_settings {
        write_bytes_entry(&mut zip, "Metadata/project_settings.config", settings)?;
    }

    let file = zip
        .finish()
        .with_context(|| format!("завершение записи 3MF {path:?}"))?;
    file.as_file()
        .sync_all()
        .with_context(|| format!("sync {path:?}"))?;
    let file = file
        .persist(path)
        .map_err(|err| err.error)
        .with_context(|| format!("замена {path:?}"))?;
    file.sync_all().with_context(|| format!("sync {path:?}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_package(name: &str) -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("three-mf-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("package.3mf")
    }

    #[test]
    fn package_replacement_is_atomic() {
        let path = temp_package("atomic-replace");
        std::fs::write(&path, b"previous").unwrap();
        let cube = crate::mesh::cube(10.0);
        let mut invalid = ExportPlate::new("plate");
        invalid.push("", &cube, 1);
        assert!(write_package(&path, &[invalid], None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"previous");

        let mut plate = ExportPlate::new("plate");
        plate.push("cube", &cube, 1);
        write_package(&path, &[plate], None).unwrap();
        assert_eq!(load(&path).unwrap().bodies.len(), 1);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn writes_package_readable_by_loader() {
        let path = temp_package("round-trip");
        let cube = crate::mesh::cube(10.0);
        let shifted = Mesh {
            verts: cube
                .verts
                .iter()
                .map(|v| *v + Vec3::new(20.0, 0.0, 0.0))
                .collect(),
            tris: cube.tris.clone(),
        };
        let mut plate = ExportPlate::new("plate");
        plate.push("cube", &cube, 1);
        plate.push("shifted", &shifted, 1);
        write_package(&path, &[plate], None).unwrap();

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.source_units, "millimeter");
        assert_eq!(loaded.unit_scale_to_mm, 1.0);
        assert_eq!(loaded.bodies.len(), 2);
        assert_eq!(loaded.bodies[0].tris.len(), 12);
        let second = loaded.bodies[1].bbox();
        for (actual, expected) in second.center.iter().zip([20.0, 0.0, 0.0]) {
            assert!((actual - expected).abs() < 1e-4);
        }
        assert!((loaded.bodies[1].signed_volume() - 1000.0).abs() < 1e-3);

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn writes_bambu_metadata_and_optional_profile() {
        let path = temp_package("metadata");
        let cube = crate::mesh::cube(10.0);
        let mut plate = ExportPlate::new("plate");
        plate.push("деталь \"A\" & B", &cube, 1);
        write_package(&path, &[plate], Some(b"{\"printer_model\":\"X\"}")).unwrap();

        let file = File::open(&path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        assert!(names.contains(&"3D/3dmodel.model".to_string()));
        assert!(names.contains(&"Metadata/model_settings.config".to_string()));
        assert!(names.contains(&"Metadata/project_settings.config".to_string()));

        let mut xml = String::new();
        archive
            .by_name("Metadata/model_settings.config")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert!(xml.contains("<object id=\"1\">"));
        assert!(xml.contains("value=\"деталь &quot;A&quot; &amp; B\""));
        assert!(xml.contains("<metadata key=\"plater_id\" value=\"1\"/>"));
        assert!(xml.contains("<metadata key=\"object_id\" value=\"1\"/>"));
        assert!(xml.contains("<metadata key=\"identify_id\" value=\"1\"/>"));

        let mut settings = String::new();
        archive
            .by_name("Metadata/project_settings.config")
            .unwrap()
            .read_to_string(&mut settings)
            .unwrap();
        assert_eq!(settings, "{\"printer_model\":\"X\"}");

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn writes_two_plates_with_extruders() {
        let path = temp_package("plates");
        let cube = crate::mesh::cube(10.0);
        let mut first = ExportPlate::new("Основание");
        first.push("крышка", &cube, 1);
        first.push("вставка", &cube, 2);
        let mut second = ExportPlate::new("");
        second.push("винт", &cube, 3);
        write_package(&path, &[first, second], None).unwrap();

        let file = File::open(&path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut xml = String::new();
        archive
            .by_name("Metadata/model_settings.config")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert_eq!(xml.matches("<plate>").count(), 2);
        assert!(xml.contains("<metadata key=\"plater_id\" value=\"2\"/>"));
        assert!(xml.contains("<metadata key=\"plater_name\" value=\"Основание\"/>"));
        assert!(xml.contains("<metadata key=\"extruder\" value=\"2\"/>"));
        assert!(xml.contains("<metadata key=\"extruder\" value=\"3\"/>"));
        assert_eq!(xml.matches("<model_instance>").count(), 3);
        // Пластина 2 содержит только третий объект.
        let second_plate = &xml[xml
            .find("<metadata key=\"plater_id\" value=\"2\"/>")
            .unwrap()..];
        assert_eq!(second_plate.matches("<model_instance>").count(), 1);
        assert!(second_plate.contains("<metadata key=\"object_id\" value=\"3\"/>"));

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.bodies.len(), 3);
        assert!(loaded.bodies.iter().all(|body| body.tris.len() == 12));

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn rejects_empty_plate_and_bad_extruder() {
        let path = temp_package("empty-plate");
        assert!(write_package(&path, &[], None).is_err());

        let cube = crate::mesh::cube(10.0);
        let empty = ExportPlate::new("пусто");
        assert!(write_package(&path, &[empty], None).is_err());

        let mut bad = ExportPlate::new("плохой");
        bad.push("куб", &cube, 0);
        assert!(write_package(&path, &[bad], None).is_err());

        let mut too_big = ExportPlate::new("много");
        too_big.push("куб", &cube, 17);
        assert!(write_package(&path, &[too_big], None).is_err());
    }

    #[test]
    fn escapes_xml_special_characters_and_drops_control() {
        assert_eq!(
            xml_escape("a&b<c>d\"e'f"),
            "a&amp;b&lt;c&gt;d&quot;e&apos;f"
        );
        assert_eq!(xml_escape("ok\u{0007}!"), "ok!");
        assert_eq!(xml_escape("keep\ttab"), "keep\ttab");
        assert_eq!(xml_escape("bad\u{FFFE}\u{FFFF}end"), "badend");
    }

    #[test]
    fn rejects_ids_outside_schema_range() {
        assert!(parse_id(Some("0"), "id").is_err());
        assert!(parse_id(Some("2147483648"), "id").is_err());
        assert_eq!(parse_id(Some("2147483647"), "id").unwrap(), 2_147_483_647);
    }

    #[test]
    fn loads_nested_components_units_and_transforms() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/unit_cube.3mf");
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.source_units, "centimeter");
        assert_eq!(loaded.unit_scale_to_mm, 10.0);
        assert_eq!(loaded.bodies.len(), 1);
        let mesh = Mesh::combine(&loaded.bodies);
        assert_eq!(mesh.tris.len(), 12);
        let bbox = mesh.bbox();
        assert_eq!(bbox.size, [10.0, 10.0, 10.0]);
        for (actual, expected) in bbox.center.iter().zip([10.0, 0.0, 10.0]) {
            assert!((actual - expected).abs() < 1e-4);
        }
        assert!((mesh.signed_volume() - 1000.0).abs() < 1e-3);
        assert!(!crate::topology::analyse(&mesh).inverted);
    }

    #[test]
    fn loads_external_production_model_part() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/external_cube.3mf");
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.bodies.len(), 1);
        let mesh = Mesh::combine(&loaded.bodies);
        assert_eq!(mesh.tris.len(), 12);
        let bbox = mesh.bbox();
        assert_eq!(bbox.size, [10.0, 10.0, 10.0]);
        for (actual, expected) in bbox.center.iter().zip([10.0, 0.0, 10.0]) {
            assert!((actual - expected).abs() < 1e-4);
        }
    }

    #[test]
    fn rejects_invalid_transform_unit_and_path() {
        assert!(Transform::parse("1 2 3").is_err());
        assert!(parse_unit("furlong").is_err());
        assert!(normalize_path("3D/3dmodel.model", "../../escape.model").is_err());
        assert_eq!(
            normalize_path("3D/3dmodel.model", "Objects/object.model").unwrap(),
            "3D/Objects/object.model"
        );
    }
}
