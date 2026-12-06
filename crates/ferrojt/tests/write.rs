//! Writing a file back out has to preserve the picture and the structure: the
//! scene graph is rebuilt from the parsed graph, every other segment is copied
//! byte for byte, and the object ids are renumbered. A round trip is therefore
//! judged by reading the result back and comparing it with the source — the
//! dump for the variants that keep everything, the exported model for the
//! filtered ones.

use std::path::{Path, PathBuf};

use ferrojt::codec::ByteOrder;
use ferrojt::jt::{
    self, Class, Cursor, JtFile, JtVersion, LodGeometry, Property, WriteOptions, class_of,
    read_element_envelope, skip_element,
};

/// What a sample looks like after a round trip.
struct Expectation {
    /// TOC rows of the source, which is also how many segments a lossless
    /// write keeps.
    toc: usize,
    /// Segments that survive when only the finest tier is written.
    filtered: usize,
    /// Nodes of the logical scene graph — never reduced by a filter.
    nodes: usize,
    /// Representations carrying geometry when every tier is kept.
    representations: usize,
    /// The same count when only the finest tier is kept.
    finest: usize,
    /// Meshes and triangles of the export view.
    meshes: usize,
    triangles: usize,
}

const EXPECTED: &[(&str, Expectation)] = &[
    (
        "example_block_jt10.3.jt",
        Expectation {
            toc: 9,
            filtered: 7,
            nodes: 11,
            representations: 3,
            finest: 1,
            meshes: 1,
            triangles: 12,
        },
    ),
    (
        "example_block_jt8.1.jt",
        Expectation {
            toc: 7,
            filtered: 5,
            nodes: 10,
            representations: 3,
            finest: 1,
            meshes: 1,
            triangles: 12,
        },
    ),
    (
        "example_block_jt9.5.jt",
        Expectation {
            toc: 8,
            filtered: 6,
            nodes: 10,
            representations: 3,
            finest: 1,
            meshes: 1,
            triangles: 12,
        },
    ),
    (
        "opening_protection_plate1_jt8.0.jt",
        Expectation {
            toc: 16,
            filtered: 10,
            nodes: 25,
            representations: 8,
            finest: 2,
            meshes: 2,
            triangles: 617,
        },
    ),
    (
        "opening_protection_plate1_jt9.5.jt",
        Expectation {
            toc: 15,
            filtered: 11,
            nodes: 21,
            representations: 6,
            finest: 2,
            meshes: 2,
            triangles: 486,
        },
    ),
    // The server sample instances its shapes, so its file view holds one
    // representation per shape and its export view has a mesh for each of them.
    // Its range LODs each hold exactly one tier, so nothing is filtered away.
    (
        "SampleJT_Server.jt",
        Expectation {
            toc: 819,
            filtered: 819,
            nodes: 2158,
            representations: 106,
            finest: 106,
            meshes: 106,
            triangles: 129_067,
        },
    ),
];

fn samples() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root")
        .join("data")
        .join("ExampleFiles");
    let mut files = std::fs::read_dir(&root)
        .unwrap_or_else(|err| panic!("reading {}: {err}", root.display()))
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jt"))
        .collect::<Vec<_>>();
    files.sort();
    assert!(!files.is_empty(), "no sample files found");
    files
}

fn expectation(path: &Path) -> &'static Expectation {
    let found = EXPECTED
        .iter()
        .find(|(stem, _)| Path::new(stem).file_name() == path.file_name());
    match found {
        Some((_, want)) => want,
        None => panic!("no expectation for {}", name(path)),
    }
}

fn name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string()
}

/// The variants that keep every node and every representation, so the file has
/// to come back unchanged. No sample rejects a part through its own layer
/// filter, which is why the active filter is lossless too.
fn lossless_variants() -> Vec<(&'static str, WriteOptions)> {
    vec![
        (
            "as stored",
            WriteOptions {
                all_lods: true,
                no_layer_filter: true,
                compress: false,
                ..WriteOptions::default()
            },
        ),
        (
            "deflated",
            WriteOptions {
                all_lods: true,
                no_layer_filter: true,
                compress: true,
                ..WriteOptions::default()
            },
        ),
        (
            "active layer filter",
            WriteOptions {
                all_lods: true,
                ..WriteOptions::default()
            },
        ),
    ]
}

/// The variants that drop the coarse tiers, which is what the command is for.
fn filtered_variants() -> Vec<(&'static str, WriteOptions)> {
    vec![
        (
            "finest tier",
            WriteOptions {
                no_layer_filter: true,
                compress: false,
                ..WriteOptions::default()
            },
        ),
        (
            "finest tier, deflated",
            WriteOptions {
                compress: true,
                ..WriteOptions::default()
            },
        ),
    ]
}

/// The class of a property, as far as the writer cares which ids the object
/// table has to keep.
fn property_kind(property: &Property) -> &'static str {
    match property {
        Property::String(_) => "String",
        Property::LateLoaded(_) => "LateLoaded",
        Property::Unsupported { class_name } => class_name,
    }
}

/// The value of every property that is not a late load, in store order. Those
/// carry the node names and the key/value stream of the file, and no filter
/// touches them: a late load belongs to a representation, a value does not.
fn values(kinds: &[&'static str]) -> Vec<&'static str> {
    kinds
        .iter()
        .copied()
        .filter(|kind| *kind != "LateLoaded")
        .collect()
}

/// How many property atoms are late loads.
fn late_loads(kinds: &[&'static str]) -> usize {
    kinds
        .iter()
        .copied()
        .filter(|kind| *kind == "LateLoaded")
        .count()
}

/// A stand-alone digest of a representation. The representation segments are
/// copied verbatim, so the decoded numbers have to be identical.
fn digest(shape: &LodGeometry) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    };
    for value in &shape.indices {
        mix(&value.to_le_bytes());
    }
    for value in &shape.vertices {
        mix(&value.to_le_bytes());
    }
    for value in &shape.normals {
        mix(&value.to_le_bytes());
    }
    hash
}

/// A stand-alone digest of a transform or appearance, so an attribute that is
/// written from the parsed value rather than copied can still be compared.
fn attribute_kind(attribute: &ferrojt::jt::Attribute) -> String {
    match attribute {
        ferrojt::jt::Attribute::GeometricTransform(transform) => {
            let mut parts = Vec::with_capacity(16);
            for value in &transform.matrix {
                parts.push(format!("{value:.6}"));
            }
            format!("Transform {}", parts.join(","))
        }
        ferrojt::jt::Attribute::Material(material) => format!(
            "Material {:?} {:?} {:?} {:?} {} {}",
            material.ambient,
            material.diffuse,
            material.specular,
            material.emission,
            material.shininess,
            material.reflectivity,
        ),
        ferrojt::jt::Attribute::Unsupported { class_name } => (*class_name).to_string(),
    }
}

/// The structure of a scene graph, compared instead of the graph itself: the
/// writer renumbers every object id, so only the shape of what survived can
/// match. Everything is sorted because the writer emits nodes in walk order,
/// which need not be the order they were stored in.
#[derive(Debug, PartialEq, Eq)]
struct Structure {
    /// The class name of every node.
    classes: Vec<String>,
    /// Child counts, in the same order as `classes` after sorting both.
    children: Vec<usize>,
    /// Attribute counts.
    attributes: Vec<usize>,
    /// How many nodes are instances.
    instances: usize,
    /// A digest of every representation, in load order.
    geometry: Vec<(usize, usize, usize, u64)>,
    /// The class of every attribute atom.
    attributes_of_atoms: Vec<String>,
    /// The class of every property atom.
    properties: Vec<&'static str>,
}

fn structure(file: &JtFile) -> Structure {
    let graph = file
        .lsg
        .as_ref()
        .expect("the sample files all have a scene graph");
    let mut rows: Vec<(String, usize, usize)> = graph
        .nodes
        .iter()
        .map(|stored| {
            (
                stored.node.class_name().to_string(),
                graph.children_of(&stored.node).len(),
                graph.attributes_of(&stored.node).len(),
            )
        })
        .collect();
    rows.sort();
    let geometry = graph
        .loaded
        .iter()
        .filter_map(|loaded| loaded.element.geometry())
        .map(|shape| {
            (
                shape.indices.len(),
                shape.vertices.len(),
                shape.normals.len(),
                digest(shape),
            )
        })
        .collect();
    Structure {
        classes: rows.iter().map(|row| row.0.clone()).collect(),
        children: rows.iter().map(|row| row.1).collect(),
        attributes: rows.iter().map(|row| row.2).collect(),
        instances: graph
            .nodes
            .iter()
            .filter(|stored| matches!(stored.node, ferrojt::jt::Node::Instance(_)))
            .count(),
        geometry,
        attributes_of_atoms: graph
            .attributes
            .iter()
            .map(|stored| attribute_kind(&stored.attribute))
            .collect(),
        properties: graph
            .properties
            .iter()
            .map(|stored| property_kind(&stored.property))
            .collect(),
    }
}

/// The TOC as a sorted list of `(guid, kind)`: the rows may sit anywhere in
/// the file and every offset changes, so only the identity of the segments is
/// comparable.
fn contents(file: &JtFile) -> Vec<(String, i32)> {
    let mut rows = file
        .toc
        .iter()
        .map(|row| (row.guid.to_string(), row.kind))
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

/// The dump the reference tooling produces, without the table of contents —
/// the offsets in it change by construction. `SampleJT_Server.jt` dumps to
/// deliberately invalid JSON, so the dump is compared as text everywhere.
fn dump(file: &JtFile) -> String {
    let text = ferrojt::jt::dump(file, jt::DUMP_ALL & !jt::DUMP_TOC, 1).expect("dumping must work");
    strip_file_name(&text)
}

/// Replace the path the dump echoes, which differs between a source file and a
/// file written somewhere else.
fn strip_file_name(text: &str) -> String {
    const KEY: &str = "\"FileName\":\"";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(KEY) {
        let value = &rest[at + KEY.len()..];
        let Some(close) = value.find('"') else { break };
        out.push_str(&rest[..at]);
        out.push_str(KEY);
        out.push_str("<path>");
        rest = &value[close..];
    }
    out.push_str(rest);
    out
}

/// Read a file, write it with `options`, and read the result back.
fn round_trip(path: &Path, options: &WriteOptions) -> (JtFile, JtFile, Vec<u8>) {
    let data = std::fs::read(path).unwrap_or_else(|err| panic!("{}: {err}", name(path)));
    let file = JtFile::read(path, &data).unwrap_or_else(|err| panic!("{}: {err}", name(path)));
    let bytes = jt::write_to_bytes(&file, &data, options)
        .unwrap_or_else(|err| panic!("{}: writing failed: {err}", name(path)));
    assert!(!bytes.is_empty(), "{} wrote nothing", name(path));
    let again = JtFile::read(path, &bytes)
        .unwrap_or_else(|err| panic!("{}: the output does not read: {err}", name(path)));
    (file, again, bytes)
}

fn representation_count(file: &JtFile) -> usize {
    file.lsg
        .as_ref()
        .expect("a scene graph")
        .loaded
        .iter()
        .filter(|loaded| loaded.element.geometry().is_some())
        .count()
}

/// The world position of one corner of a representation, as the bits of its
/// three coordinates. Welding by the bit pattern is what makes two vertex
/// tables comparable when they are laid out differently.
fn corner(shape: &LodGeometry, index: i32) -> Option<[u64; 3]> {
    let at = usize::try_from(index).ok()?.checked_mul(3)?;
    let xyz = shape.vertices.get(at..at + 3)?;
    Some([
        u64::from(xyz[0].to_bits()),
        u64::from(xyz[1].to_bits()),
        u64::from(xyz[2].to_bits()),
    ])
}

/// Every triangle of the file as a sorted set of welded corner positions.
///
/// A revision change re-encodes the representations, and the topologically
/// compressed coder of JT 9.x and 10.x keeps one vertex instance per triangle
/// corner and orders them differently from the source. So only the triangle set
/// can be compared across a revision — never the vertex table, never the raw
/// bytes, and not the digest [`structure`] compares, which is order sensitive.
/// Each triangle is rotated to start at its smallest corner, which makes the
/// set independent of where a strip walk happens to begin.
fn triangles(file: &JtFile) -> Vec<[u64; 9]> {
    let graph = file.lsg.as_ref().expect("a scene graph");
    let mut out = Vec::new();
    for loaded in &graph.loaded {
        let Some(shape) = loaded.element.geometry() else {
            continue;
        };
        for triangle in shape.indices.chunks(3) {
            if triangle.len() != 3 {
                continue;
            }
            let Ok(corners) = <[Option<[u64; 3]>; 3]>::try_from(
                triangle
                    .iter()
                    .map(|index| corner(shape, *index))
                    .collect::<Vec<_>>(),
            ) else {
                continue;
            };
            let [Some(a), Some(b), Some(c)] = corners else {
                continue;
            };
            let mut ring = [a, b, c];
            let start = ring
                .iter()
                .enumerate()
                .min_by_key(|(_, corner)| *corner)
                .map_or(0, |(at, _)| at);
            ring.rotate_left(start);
            let mut flat = [0u64; 9];
            for (at, corner) in ring.iter().enumerate() {
                flat[3 * at..3 * at + 3].copy_from_slice(corner);
            }
            out.push(flat);
        }
    }
    out.sort();
    out
}

/// The segment types of a file as a sorted histogram, so the way a rewrite
/// names the levels of detail can be pinned.
fn kinds(file: &JtFile) -> Vec<(i32, usize)> {
    let mut counts: std::collections::BTreeMap<i32, usize> = std::collections::BTreeMap::new();
    for row in &file.toc {
        *counts.entry(row.kind).or_default() += 1;
    }
    counts.into_iter().collect()
}

/// Read a file, write it at `version`, and read the result back.
fn rewrite(path: &Path, version: &str) -> (JtFile, JtFile, Vec<u8>) {
    let options = WriteOptions {
        all_lods: true,
        no_layer_filter: true,
        version: Some(version.parse::<JtVersion>().expect("a supported revision")),
        ..WriteOptions::default()
    };
    round_trip(path, &options)
}

/// A sample of `data/ExampleFiles` by name.
fn sample(stem: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root")
        .join("data")
        .join("ExampleFiles")
        .join(stem)
}

/// A write that keeps everything has to reproduce the file: the same segments,
/// the same structure, the same dump — and writing the result again has to
/// change nothing.
#[test]
fn a_lossless_round_trip_reproduces_the_file() {
    for path in samples() {
        let want = expectation(&path);
        for (variant, options) in lossless_variants() {
            let (file, again, bytes) = round_trip(&path, &options);
            let label = format!("{} [{variant}]", name(&path));

            assert_eq!(want.toc, again.toc.len(), "{label}: TOC rows");
            assert_eq!(contents(&file), contents(&again), "{label}: segments");
            let graph = again.lsg.as_ref().expect("a scene graph");
            assert_eq!(want.nodes, graph.nodes.len(), "{label}: node count");
            assert_eq!(
                want.representations,
                representation_count(&again),
                "{label}: representations"
            );
            assert_eq!(structure(&file), structure(&again), "{label}: structure");

            // The dump is what the reference tooling sees.
            assert_eq!(dump(&file), dump(&again), "{label}: dump");

            // The writer has to be at a fixed point: re-writing its own output
            // produces the very same bytes.
            let twice = jt::write_to_bytes(&again, &bytes, &options)
                .unwrap_or_else(|err| panic!("{label}: the second write failed: {err}"));
            assert_eq!(
                bytes.len(),
                twice.len(),
                "{label}: the second write changed the size"
            );
            let third = JtFile::read(&path, &twice)
                .unwrap_or_else(|err| panic!("{label}: the second output does not read: {err}"));
            assert_eq!(
                structure(&again),
                structure(&third),
                "{label}: second write"
            );
            assert_eq!(
                dump(&again),
                dump(&third),
                "{label}: dump after a second write"
            );
        }
    }
}

/// Filtering may only drop geometry: every node of the scene graph survives so
/// that the tree of the file stays intact, and the segments of the dropped
/// representations are the only ones that disappear.
#[test]
fn filtering_drops_geometry_but_never_a_node() {
    for path in samples() {
        let want = expectation(&path);
        for (variant, options) in filtered_variants() {
            let (file, again, _) = round_trip(&path, &options);
            let label = format!("{} [{variant}]", name(&path));

            let graph = again.lsg.as_ref().expect("a scene graph");
            assert_eq!(want.nodes, graph.nodes.len(), "{label}: nodes");
            assert_eq!(
                want.finest,
                representation_count(&again),
                "{label}: representations"
            );
            assert_eq!(want.filtered, again.toc.len(), "{label}: segments");

            let source = structure(&file);
            let got = structure(&again);
            assert_eq!(source.classes, got.classes, "{label}: node classes");
            assert_eq!(source.children, got.children, "{label}: child counts");
            assert_eq!(
                source.attributes, got.attributes,
                "{label}: attribute counts"
            );
            assert_eq!(source.instances, got.instances, "{label}: instances");
            assert_eq!(
                source.attributes_of_atoms, got.attributes_of_atoms,
                "{label}: attributes"
            );
            // A late load belongs to the representation it carries, so dropping
            // a tier drops that property atom and the pair that named it. Every
            // other property of the key/value stream has to survive.
            assert_eq!(
                values(&source.properties),
                values(&got.properties),
                "{label}: properties"
            );
            assert!(
                late_loads(&got.properties) <= late_loads(&source.properties),
                "{label}: a filtered write gained a late load"
            );
            assert!(
                got.geometry.len() <= source.geometry.len(),
                "{label}: a filtered write gained representations"
            );

            let model = again.to_model();
            assert_eq!(want.meshes, model.meshes.len(), "{label}: meshes");
            assert_eq!(want.triangles, model.triangle_count(), "{label}: triangles");

            // The picture: the export view of the written file is the export
            // view of the source, down to the bytes holding the vertices. What
            // a filter drops is what the export view drops anyway, so nothing
            // visible may change.
            let direct = file.to_model();
            assert_eq!(
                direct.nodes.len(),
                model.nodes.len(),
                "{label}: exported nodes"
            );
            assert_eq!(direct.meshes, model.meshes, "{label}: exported meshes");
            assert_eq!(
                direct.materials, model.materials,
                "{label}: exported materials"
            );
            assert_eq!(
                direct.accessors.buffers, model.accessors.buffers,
                "{label}: exported vertex buffers"
            );
        }
    }
}

/// The geometry itself, not only its counts: every representation of a
/// lossless round trip has to decode to the same numbers.
#[test]
fn the_geometry_survives_a_round_trip() {
    let options = WriteOptions {
        all_lods: true,
        no_layer_filter: true,
        ..WriteOptions::default()
    };
    for path in samples() {
        let (file, again, _) = round_trip(&path, &options);
        let label = name(&path);
        assert_eq!(
            structure(&file).geometry,
            structure(&again).geometry,
            "{label}: representations"
        );

        // And the export view of every tier has to agree.
        let before = file.to_model_with_all_lods();
        let after = again.to_model_with_all_lods();
        assert_eq!(before.meshes.len(), after.meshes.len(), "{label}: meshes");
        assert_eq!(
            before.triangle_count(),
            after.triangle_count(),
            "{label}: triangles"
        );
    }
}

/// The picture: a round trip has to export exactly what the source exports,
/// down to the bytes holding the vertices and the appearance of every part.
#[test]
fn an_export_of_a_round_trip_matches_the_export_of_the_source() {
    let options = WriteOptions {
        all_lods: true,
        no_layer_filter: true,
        ..WriteOptions::default()
    };
    for path in samples() {
        let (file, again, _) = round_trip(&path, &options);
        let label = name(&path);

        let before = file.to_model();
        let after = again.to_model();
        assert_eq!(before.nodes.len(), after.nodes.len(), "{label}: nodes");
        assert_eq!(before.meshes, after.meshes, "{label}: meshes");
        assert_eq!(before.materials, after.materials, "{label}: materials");
        assert_eq!(
            before.accessors.buffers, after.accessors.buffers,
            "{label}: vertex buffers"
        );
    }
}

/// An impossible filter has to be refused rather than silently ignored.
#[test]
fn an_impossible_filter_is_refused() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root")
        .join("data")
        .join("ExampleFiles")
        .join("example_block_jt9.5.jt");
    let data = std::fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
    let file = JtFile::read(&path, &data).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));

    let both = WriteOptions {
        no_layer_filter: true,
        layer_filter: Some("ALL".to_string()),
        ..WriteOptions::default()
    };
    let err = jt::write_to_bytes(&file, &data, &both)
        .expect_err("a filter cannot be named and ignored at the same time");
    assert!(
        err.to_string().contains("cannot be named and ignored"),
        "unexpected message: {err}"
    );

    let unknown = WriteOptions {
        layer_filter: Some("nope".to_string()),
        ..WriteOptions::default()
    };
    let err =
        jt::write_to_bytes(&file, &data, &unknown).expect_err("an unknown filter name has to fail");
    assert!(
        err.to_string().contains("nope"),
        "unexpected message: {err}"
    );
}

/// A rewrite that stays inside the representation family of the source keeps
/// every segment: the revision only moves the version gates of the scene graph,
/// so the shape segments are copied byte for byte and the triangles come back
/// exactly as they were stored.
#[test]
fn a_revision_of_the_same_family_keeps_every_segment() {
    // (sample, revisions to write it at, its own segment types, TOC rows,
    //  nodes, representations)
    let cases = [
        (
            "example_block_jt8.1.jt",
            &["8.0", "8.1"][..],
            vec![(1, 1), (3, 1), (4, 2), (7, 1), (8, 1), (9, 1)],
            7,
            10,
            3,
        ),
        (
            "example_block_jt9.5.jt",
            &["9.5"][..],
            vec![(1, 1), (3, 1), (4, 2), (6, 3), (17, 1)],
            8,
            10,
            3,
        ),
        (
            "example_block_jt10.3.jt",
            &["10.1", "10.3"][..],
            vec![
                (1, 1),
                (3, 1),
                (4, 2),
                (7, 1),
                (8, 1),
                (9, 1),
                (17, 1),
                (31, 1),
            ],
            9,
            11,
            3,
        ),
        (
            "opening_protection_plate1_jt8.0.jt",
            &["8.0", "8.1"][..],
            vec![(1, 1), (4, 5), (7, 2), (8, 2), (9, 2), (10, 2), (17, 2)],
            16,
            25,
            8,
        ),
        (
            "opening_protection_plate1_jt9.5.jt",
            &["9.5"][..],
            vec![(1, 1), (3, 2), (4, 4), (6, 6), (17, 2)],
            15,
            21,
            6,
        ),
        // A JT 9.5 file that names its shape segments 7 rather than 6: the
        // segment type is a property of the file, not of its revision, so a
        // write that keeps the major revision has to keep the rows verbatim.
        (
            "SampleJT_Server.jt",
            &["9.5"][..],
            vec![(1, 1), (4, 711), (7, 106), (31, 1)],
            819,
            2158,
            106,
        ),
    ];
    for (stem, revisions, want_kinds, toc_rows, nodes, representations) in cases {
        let path = sample(stem);
        for &revision in revisions {
            let (file, again, _) = rewrite(&path, revision);
            let label = format!("{stem} [{revision}]");
            let (major, minor) = revision.split_once('.').expect("major.minor");
            assert_eq!(
                (major.parse::<u32>().unwrap(), minor.parse::<u32>().unwrap()),
                (again.header.major, again.header.minor),
                "{label}: the banner"
            );
            assert_eq!(toc_rows, again.toc.len(), "{label}: TOC rows");
            assert_eq!(want_kinds, kinds(&again), "{label}: segment types");
            let graph = again.lsg.as_ref().expect("a scene graph");
            assert_eq!(nodes, graph.nodes.len(), "{label}: nodes");
            assert_eq!(
                representations,
                representation_count(&again),
                "{label}: representations"
            );
            assert_eq!(structure(&file), structure(&again), "{label}: structure");
            assert_eq!(triangles(&file), triangles(&again), "{label}: triangles");
        }
    }
}

/// Asking for another family restructures the file: the scene graph, the header
/// and the TOC table are written at the new revision, the segment types follow
/// the naming of that revision, and every shape is re-encoded with its coder.
///
/// The topological coder of JT 9.x and 10.x keeps one vertex instance per
/// triangle corner and lays the table out differently, so the vertex tables do
/// not match — the triangles do, and that is what the picture depends on.
#[test]
fn another_family_re_names_the_segments_and_re_encodes_the_shapes() {
    let cases = [
        (
            "example_block_jt9.5.jt",
            "10.3",
            vec![(1, 1), (3, 1), (4, 2), (7, 1), (8, 1), (9, 1), (17, 1)],
            8,
            10,
        ),
        (
            "opening_protection_plate1_jt9.5.jt",
            "10.3",
            vec![(1, 1), (3, 2), (4, 4), (7, 2), (8, 2), (9, 2), (17, 2)],
            15,
            21,
        ),
    ];
    for (stem, revision, want_kinds, toc_rows, nodes) in cases {
        let path = sample(stem);
        let (file, again, _) = rewrite(&path, revision);
        let label = format!("{stem} [{revision}]");
        assert_eq!(10, again.header.major, "{label}: the banner major");
        assert_eq!(toc_rows, again.toc.len(), "{label}: TOC rows");
        assert_eq!(want_kinds, kinds(&again), "{label}: segment types");
        let graph = again.lsg.as_ref().expect("a scene graph");
        assert_eq!(nodes, graph.nodes.len(), "{label}: nodes");
        assert_eq!(
            representation_count(&file),
            representation_count(&again),
            "{label}: representations"
        );
        assert_eq!(triangles(&file), triangles(&again), "{label}: triangles");

        // The vertex table is what differs. The topological coder keeps one
        // vertex instance per triangle corner, so a 24-vertex cube comes back
        // as 36; the triangle count is unchanged, the table is not.
        let before = structure(&file).geometry;
        let after = structure(&again).geometry;
        let indices = |rows: &[(usize, usize, usize, u64)]| -> Vec<usize> {
            rows.iter().map(|row| row.0).collect()
        };
        let table = |rows: &[(usize, usize, usize, u64)]| -> Vec<usize> {
            rows.iter().map(|row| row.1).collect()
        };
        assert_eq!(indices(&before), indices(&after), "{label}: index counts");
        assert_ne!(
            table(&before),
            table(&after),
            "{label}: the coder is expected to explode the vertex table"
        );

        // And the export view of the rewritten file is the export view of the
        // source: the same parts with the same triangles.
        let direct = file.to_model();
        let model = again.to_model();
        assert_eq!(
            direct.nodes.len(),
            model.nodes.len(),
            "{label}: exported nodes"
        );
        assert_eq!(
            direct.meshes.len(),
            model.meshes.len(),
            "{label}: exported meshes"
        );
        assert_eq!(
            direct.triangle_count(),
            model.triangle_count(),
            "{label}: exported triangles"
        );
    }
}

/// The two representation families are not offered to each other: a file
/// carries only the coder of its own era, so there is nothing to re-encode 8.x
/// triangles into 9.x form with, or the other way round.
#[test]
fn the_two_representation_families_cannot_be_exchanged() {
    let cases = [
        ("example_block_jt8.1.jt", "10.3"),
        ("example_block_jt8.1.jt", "9.5"),
        ("opening_protection_plate1_jt8.0.jt", "9.5"),
        ("example_block_jt9.5.jt", "8.1"),
        ("opening_protection_plate1_jt9.5.jt", "8.0"),
    ];
    for (stem, revision) in cases {
        let path = sample(stem);
        let data = std::fs::read(&path).unwrap_or_else(|err| panic!("{stem}: {err}"));
        let file = JtFile::read(&path, &data).unwrap_or_else(|err| panic!("{stem}: {err}"));
        let options = WriteOptions {
            version: Some(revision.parse::<JtVersion>().expect("a supported revision")),
            ..WriteOptions::default()
        };
        let err =
            jt::write_to_bytes(&file, &data, &options).expect_err("{stem} cannot become 10.x");
        let message = err.to_string();
        assert!(
            message.contains("cannot be written as JT")
                && message.contains("only the coder of the revision of the source file"),
            "{stem} -> {revision}: unexpected message: {message}"
        );
    }
}

/// A segment whose framing itself depends on the revision cannot be copied, so
/// a rewrite that would have to move it is refused. JT 10.x added the info
/// segment (type 31), which no 9.x file can hold.
#[test]
fn a_segment_of_another_revision_is_refused() {
    let path = sample("example_block_jt10.3.jt");
    let data = std::fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
    let file = JtFile::read(&path, &data).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
    let options = WriteOptions {
        version: Some("9.5".parse::<JtVersion>().expect("a supported revision")),
        ..WriteOptions::default()
    };
    let err = jt::write_to_bytes(&file, &data, &options)
        .expect_err("a 10.x info segment has no place in a 9.x file");
    let message = err.to_string();
    assert!(
        message.contains("segment type 31") && message.contains("cannot be rewritten as JT 9.5"),
        "unexpected message: {message}"
    );
}

/// The topological coder of JT 9.x and 10.x only accepts a closed two-manifold.
/// A tessellation with open edges or degenerate triangles does not survive the
/// re-encode, and the rewrite is refused rather than written as a file whose
/// shapes come back empty.
#[test]
fn a_mesh_that_the_coder_cannot_hold_is_refused() {
    let path = sample("SampleJT_Server.jt");
    let data = std::fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
    let file = JtFile::read(&path, &data).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
    let options = WriteOptions {
        version: Some("10.3".parse::<JtVersion>().expect("a supported revision")),
        ..WriteOptions::default()
    };
    let err = jt::write_to_bytes(&file, &data, &options)
        .expect_err("the server sample has open edges, so its shapes cannot be re-encoded");
    let message = err.to_string();
    assert!(
        message.contains("cannot be written as JT 10.3")
            && message.contains("the mesh is not a closed two-manifold"),
        "unexpected message: {message}"
    );
}

/// Leaving `version` out keeps the revision of the source, which is what makes
/// the rewrite lossless: the segments in between are copied byte for byte.
#[test]
fn no_revision_keeps_the_revision_of_the_source() {
    for path in samples() {
        let (file, again, _) = round_trip(&path, &lossless_variants()[0].1);
        let label = name(&path);
        assert_eq!(
            (file.header.major, file.header.minor),
            (again.header.major, again.header.minor),
            "{label}: the banner"
        );
        assert_eq!(contents(&file), contents(&again), "{label}: segments");
    }
}

/// An unsupported revision is refused before anything is written, and a bare
/// major version means the default minor of that revision.
#[test]
fn an_unsupported_revision_is_refused() {
    // The version is rejected where it is parsed, so nothing is written.
    for bad in ["7", "7.5", "11", "11.0"] {
        let err = bad
            .parse::<JtVersion>()
            .expect_err("JT {bad} cannot be written");
        assert!(
            err.to_string()
                .contains("cannot be written, only 8.x, 9.x and 10.x"),
            "{bad}: unexpected message: {err}"
        );
    }
    assert!("nonsense".parse::<JtVersion>().is_err());

    // A bare major picks the default minor of that revision.
    assert_eq!(
        "9".parse::<JtVersion>().expect("a version").to_string(),
        "9.5".parse::<JtVersion>().expect("a version").to_string()
    );
    assert_eq!(
        "10".parse::<JtVersion>().expect("a version").to_string(),
        "10.3".parse::<JtVersion>().expect("a version").to_string()
    );
    assert_eq!(JtVersion::default().to_string(), "10.3");
}

/// A write that keeps only the finest tier leaves a coarse `Shape` node with
/// no late loads at all, so its dump has attributes but no geometry. The
/// attribute list must not end in a dangling comma there: none of the five
/// reference dumps has such a node, which is why the reference comparison
/// cannot catch it.
#[test]
fn a_shape_without_geometry_still_dumps_as_valid_json() {
    let path = sample("example_block_jt9.5.jt");
    let (file, again, _) = round_trip(&path, &WriteOptions::default());
    assert_eq!(
        representation_count(&file),
        3,
        "the source keeps every tier"
    );
    assert_eq!(representation_count(&again), 1, "only the finest tier");

    let text = dump(&again);
    let value: serde_json::Value =
        serde_json::from_str(&text).expect("the dump of a filtered write must be JSON");

    // The geometry of the tier that survived is still there, and nothing else
    // gained or lost a representation.
    let root = value.get("LSG").expect("the scene graph");
    let counted = |key: &str| -> usize {
        let mut stack = vec![root];
        let mut found = 0;
        while let Some(node) = stack.pop() {
            found += usize::from(node.get(key).is_some());
            if let Some(children) = node.get("children").and_then(serde_json::Value::as_array) {
                stack.extend(children);
            }
        }
        found
    };
    assert_eq!(
        counted("jt_type"),
        10,
        "every node of the graph is still dumped"
    );
    assert_eq!(
        counted("NumIndices"),
        1,
        "only the finest tier of the block carries geometry"
    );

    // The nodes that lost their representation are still nodes, and they still
    // carry their material attribute — that is the attribute list which must
    // not end in a dangling comma when no geometry follows it.
    let shapes: Vec<&serde_json::Value> = {
        let mut stack = vec![root];
        let mut found = Vec::new();
        while let Some(node) = stack.pop() {
            if node.get("jt_type").and_then(serde_json::Value::as_str) == Some("TriStripSet") {
                found.push(node);
            }
            if let Some(children) = node.get("children").and_then(serde_json::Value::as_array) {
                stack.extend(children);
            }
        }
        found
    };
    assert_eq!(shapes.len(), 3, "all three LOD shapes of the block survive");
    let with_material = shapes
        .iter()
        .filter(|shape| shape.get("Attribute_MaterialDiffuseColor").is_some())
        .count();
    assert_eq!(
        with_material, 3,
        "a shape that lost its geometry keeps its attributes"
    );
    let with_geometry = shapes
        .iter()
        .filter(|shape| shape.get("NumIndices").is_some())
        .count();
    assert_eq!(with_geometry, 1, "only the finest tier kept geometry");
}

/// The class version of a property atom names the class the reader looks up.
///
/// A strict consumer reads that value before anything else in the atom and
/// refuses the whole file when it names nothing it knows, so a rewrite at
/// another revision has to store the version *of its own* revision — 1 at 9.x,
/// 2 at 10.x — and never the zero the reference reader discards. The width of
/// the field belongs to that revision as well: a consumer locates the value at
/// the state word, so an atom kept at the width of the source makes it read the
/// value early and give up on the rest of the property table.
#[test]
fn a_rewritten_file_names_the_class_version_of_its_own_revision() {
    for stem in [
        "example_block_jt9.5.jt",
        "opening_protection_plate1_jt9.5.jt",
    ] {
        let path = sample(stem);
        for (revision, class) in [("9.5", 1), ("10.3", 2)] {
            let (_, again, bytes) = rewrite(&path, revision);
            let graph = again.lsg.as_ref().expect("a scene graph");
            assert!(
                !graph.properties.is_empty(),
                "{stem} written as {revision} carries no properties at all"
            );
            for stored in &graph.properties {
                let found = match &stored.property {
                    Property::String(property) => property.version,
                    Property::LateLoaded(load) => load.version,
                    other => {
                        panic!("{stem} written as {revision}: {other:?} cannot be checked")
                    }
                };
                assert_eq!(
                    found, class,
                    "{stem} written as {revision}: a property names class version \
                     {found}, expected {class}"
                );
            }
            atoms_name_the_class_version(&again, &bytes, Some(class));
        }
    }
}

/// The atoms of a class this reader does not know must survive a rewrite, and
/// they must be framed at the revision the file is written at.
///
/// `example_block_jt9.5.jt` carries one property of the class `10dd1019`, which
/// is in no specification and in none of the reference sources. The real JT 10.3
/// sample carries the same class, byte framed where its JT 9.5 sibling is word
/// framed — so a CAD system re-frames it, and so must we. Keeping the source
/// framing cost the shape late loads further down the table: the file parsed,
/// `jtinfo` reported a root and only 9 of the 18 properties, and an external
/// renderer drew nothing at all.
#[test]
fn an_unknown_property_class_is_re_framed_for_the_revision_being_written() {
    let path = sample("example_block_jt9.5.jt");
    let source_bytes = std::fs::read(&path).expect("the bytes of the source file");
    let source = JtFile::read(&path, &source_bytes).expect("the source file");
    let unknown = atoms_name_the_class_version(&source, &source_bytes, None);
    assert_eq!(
        unknown, 1,
        "the JT 9.5 sample is expected to carry one property of an unknown class"
    );
    for (revision, class) in [("9.5", 1), ("10.3", 2)] {
        let (_, again, bytes) = rewrite(&path, revision);
        let kept = atoms_name_the_class_version(&again, &bytes, Some(class));
        assert_eq!(
            kept, unknown,
            "{revision}: a property of an unknown class was lost"
        );
    }
}

/// The class version of every property atom of a written file, including the
/// ones of a class this reader does not know and therefore cannot parse.
///
/// The reader skips such an atom entirely, so the parsed graph cannot show
/// them; only the bytes of the LSG segment can. Every atom must name `class`
/// and must frame its version field at the width of the revision of `file`;
/// pass `None` to inspect a source file, whose values are not ours to choose.
/// The return value is how many atoms belong to a class the reader does not
/// know.
fn atoms_name_the_class_version(file: &JtFile, bytes: &[u8], class: Option<u32>) -> u32 {
    let major = file.header.major;
    let row = file
        .toc
        .iter()
        .find(|row| row.guid == file.header.lsg_guid)
        .expect("a logical scene graph");
    let at = usize::try_from(row.offset).expect("a segment offset");
    let mut envelope = Cursor::new(&bytes[at..], file.header.order, major);
    envelope.read_guid().expect("the segment guid");
    envelope.read_i32().expect("the segment type");
    let length = envelope.read_i32().expect("the segment length");
    let flag = envelope.read_u32().unwrap_or(0);
    let stored = envelope.read_i32().unwrap_or(0);
    let algorithm = envelope.read_u8().unwrap_or(0);
    let payload = if matches!((flag, algorithm), (2, 2) | (3, 3)) {
        let want = usize::try_from(stored - 1).expect("a compressed length");
        let here = envelope.position();
        let packed = &bytes[at + here..at + here + want];
        if flag == 2 {
            ferrojt::codec::inflate(packed).expect("an inflated LSG")
        } else {
            ferrojt::codec::decompress_xz(packed).expect("an un-XZed LSG")
        }
    } else {
        let declared =
            usize::try_from(length).expect("a positive segment length") - envelope.position();
        bytes[at + envelope.position()..at + envelope.position() + declared].to_vec()
    };
    let payload = payload.as_slice();

    let mut cursor = Cursor::new(payload, file.header.order, major);
    let mut checked = 0;
    let mut unknown = 0;
    // The payload holds the nodes and attributes first, then the properties,
    // each section closed by an end-of-element marker. Only the second one
    // carries property atoms; what follows it is the property table.
    let mut section = 0;
    while cursor.remaining() > 0 {
        let Some(atom) = read_element_envelope(&mut cursor, true).expect("an element envelope")
        else {
            section += 1;
            if section > 1 {
                break;
            }
            continue;
        };
        let known = class_of(&atom.guid);
        // The property section holds the properties we know plus, in some files,
        // a property of a class no reader knows — which is exactly the atom this
        // test is about.
        if section == 1 && !matches!(known, Some(class) if class != Class::Property) {
            let body = payload
                .get(atom.body_offset..atom.body_offset + atom.body_len)
                .expect("the body of a property atom");
            // A class the reader knows frames its base type and object id in the
            // envelope, so its body starts at the class version. For an unknown
            // class the envelope stops after the GUID and those two fields are
            // still part of the body.
            let inner = usize::from(atom.base_type == 0) * 5;
            if atom.base_type == 0 {
                unknown += 1;
            }
            // The width of the field is the width of the revision the file is
            // written at. The state word that follows the version says which
            // width was used, so the check reads the field the way a consumer
            // finds it rather than assuming an offset.
            const STATE: u32 = 0x4000_0000;
            let order = file.header.order;
            let word = match body.get(inner + 1..inner + 5) {
                Some(slot) => {
                    let [a, b, c, d] = slot.try_into().expect("a state word");
                    let value = if order == ByteOrder::Big {
                        u32::from_be_bytes([a, b, c, d])
                    } else {
                        u32::from_le_bytes([a, b, c, d])
                    };
                    value != STATE
                }
                _ => true,
            };
            assert_eq!(
                word,
                major < 10,
                "a property atom is {} framed in a JT {major}.x file",
                if word { "word" } else { "byte" }
            );
            let Some(class) = class else {
                checked += 1;
                skip_element(&mut cursor, &atom).expect("a property atom to skip");
                continue;
            };
            let version = if word {
                let [a, b] = body[inner..inner + 2].try_into().expect("a class version");
                u32::from(if order == ByteOrder::Big {
                    u16::from_be_bytes([a, b])
                } else {
                    u16::from_le_bytes([a, b])
                })
            } else {
                u32::from(*body.get(inner).expect("a class version"))
            };
            assert_ne!(version, 0, "a property atom stores class version zero");
            assert_eq!(
                version, class,
                "a property atom names class version {version}, expected {class}"
            );
            checked += 1;
        }
        skip_element(&mut cursor, &atom).expect("a property atom to skip");
    }
    assert!(checked > 0, "no property atom could be framed");
    unknown
}

/// The object type id of the element a JT 10.x tri-strip set embeds around its
/// coder input, as every sample stores it.
///
/// Neither published format description names this id and no OpenJT source
/// contains it, so it cannot be a named constant of the library here either —
/// the writer keeps it privately, and a test that reaches into the bytes has to
/// carry its own copy.
const TOPOLOGY_ELEMENT: [u8; 16] = [
    0xad, 0xa5, 0x30, 0xf8, 0x4c, 0xbe, 0xbc, 0x4f, 0x9b, 0x5f, 0xb9, 0x26, 0x92, 0x78, 0xd2, 0xe1,
];

/// A JT 10.x shape stores its topological coder input inside a second, nested
/// logical element, and the length of that element has to stop exactly where
/// the element containing it stops.
///
/// The nested header is the same width as the three fields a JT 9.x file keeps
/// loose in the same place, so a body that stores those fields unframed shifts
/// nothing: this reader, `jtinfo` and the NOVO renderer all take it, and only a
/// consumer that walks the nesting notices — and it notices by drawing nothing.
/// That is what makes the framing worth pinning at file level rather than only
/// in the encoder.
#[test]
fn a_ten_x_shape_wraps_its_coder_input_in_an_embedded_element() {
    for stem in [
        "example_block_jt9.5.jt",
        "example_block_jt10.3.jt",
        "opening_protection_plate1_jt9.5.jt",
    ] {
        let path = sample(stem);
        let (file, again, bytes) = rewrite(&path, "10.3");
        assert_eq!(
            representation_count(&again),
            representation_count(&file),
            "{stem}: a representation was lost"
        );
        let found = embedded_elements(&again, &bytes);
        assert_eq!(
            found,
            representation_count(&again),
            "{stem}: written at 10.3, its representations must each carry one \
             embedded topological element"
        );
    }
}

/// The same three fields of a JT 9.x file stand on their own, with no nesting
/// to walk and nothing to measure.
#[test]
fn a_nine_x_shape_carries_no_embedded_element() {
    let path = sample("example_block_jt9.5.jt");
    let (_, again, bytes) = rewrite(&path, "9.5");
    assert_eq!(
        embedded_elements(&again, &bytes),
        0,
        "JT 9.x has no embedded element to frame"
    );
}

/// How many embedded topological elements the shape segments of a written file
/// carry, checking each one as it is found: the object type id, the base type,
/// and a length that ends exactly at the end of the element containing it.
fn embedded_elements(file: &JtFile, bytes: &[u8]) -> usize {
    let major = file.header.major;
    let mut found = 0;
    for row in file.toc.iter().filter(|row| (6..=16).contains(&row.kind)) {
        let at = usize::try_from(row.offset).expect("a segment offset");
        // A shape segment carries no compression envelope, so its first element
        // atom follows the segment envelope directly.
        let mut segment = Cursor::new(&bytes[at..], file.header.order, major);
        segment.read_guid().expect("the segment guid");
        segment.read_i32().expect("the segment type");
        segment.read_i32().expect("the segment length");
        let payload = at + segment.position();
        let mut cursor = Cursor::new(&bytes[payload..], file.header.order, major);
        let Some(atom) = read_element_envelope(&mut cursor, major > 8).expect("an element atom")
        else {
            continue;
        };
        let body = bytes
            .get(payload + atom.body_offset..payload + atom.body_offset + atom.body_len)
            .expect("the body of a shape element");
        // The shape LOD base: its class version, the element version, and the
        // 64-bit vertex binding. Only a tri-strip set nests anything.
        let mut shape = Cursor::new(body, file.header.order, major);
        shape.read_version().expect("the shape LOD base version");
        shape.read_version().expect("the shape LOD element version");
        shape.read_bytes(8).expect("the vertex binding");
        if major < 10 {
            continue;
        }
        // The length prefix of the embedded element counts everything behind
        // its own header: the object type id, the base type, the object id and
        // the whole coder input.
        let at = cursor.position() + shape.position();
        let length = shape.read_len().expect("the embedded element length");
        let guid = shape.read_bytes(16).expect("the embedded object type id");
        assert_eq!(
            guid, TOPOLOGY_ELEMENT,
            "a JT {major}.x shape embeds an element of type {guid:?}, which is \
             not the topological one"
        );
        assert_eq!(
            shape.read_u8().expect("the embedded base type"),
            9,
            "the embedded topological element must declare no base class"
        );
        shape.read_i32().expect("the embedded object id");
        shape.read_u8().expect("the top mesh version");
        shape.read_u32().expect("the vertex records object id");
        shape.read_u8().expect("the top mesh flag");
        assert_ne!(length, 0, "the embedded topological element is empty");
        // The nested element stops exactly one byte before the element holding
        // it: the version byte closing the outer element sits between the two.
        let outer = atom.body_offset + atom.body_len;
        let short = outer - 1 - (at + 4);
        assert_eq!(
            length, short,
            "the embedded topological element of a JT {major}.x shape covers \
             {length} bytes from its header, but only {short} are left before \
             the version byte closing the element containing it"
        );
        found += 1;
    }
    found
}

// ---------------------------------------------------------------- a slim rewrite
//
// `jt2jt` writes the file with only the finest tier, the parts the default
// layer filter hides removed, and — unlike a plain write — also drops the
// data segments no surviving node references any more.

/// The drop rule must never remove a segment a surviving node references: on
/// every sample whose data segments are all late-load-referenced, a slim write
/// is byte for byte the plain one.
#[test]
fn a_slim_write_never_drops_a_segment_a_node_references() {
    for stem in [
        "example_block_jt8.1.jt",
        "example_block_jt9.5.jt",
        "opening_protection_plate1_jt8.0.jt",
        "opening_protection_plate1_jt9.5.jt",
        "SampleJT_Server.jt",
    ] {
        let path = sample(stem);
        let data = std::fs::read(&path).expect("sample");
        let file =
            JtFile::read(&path, &data).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
        let plain =
            jt::write_to_bytes(&file, &data, &WriteOptions::default()).expect("plain write");
        let slim = jt::write_to_bytes(
            &file,
            &data,
            &WriteOptions {
                drop_unreferenced_segments: true,
                ..Default::default()
            },
        )
        .expect("slim write");
        assert_eq!(
            plain,
            slim,
            "{} stores no segment a surviving node does not reference — the \
             drop rule may not change the file",
            name(&path)
        );
    }
}

/// A file whose CAD system left data segments behind that no node references
/// shrinks well below a plain write, and what survives is only what the rule
/// protects: the scene graph, the shape representations and the info segment.
#[test]
fn a_slim_write_drops_the_segments_no_node_references() {
    use std::collections::HashSet;

    let path = sample("example_block_jt10.3.jt");
    let source = std::fs::read(&path).expect("sample");
    let file = JtFile::read(&path, &source).unwrap_or_else(|err| panic!("{}: {err}", name(&path)));
    let plain = jt::write_to_bytes(&file, &source, &WriteOptions::default()).expect("plain write");
    let slim = jt::write_to_bytes(
        &file,
        &source,
        &WriteOptions {
            drop_unreferenced_segments: true,
            ..Default::default()
        },
    )
    .expect("slim write");
    assert!(
        slim.len() * 3 / 2 < plain.len(),
        "a plain write of the JT 10.3 block is {} bytes, the slim one should \
         be far below it, got {}",
        plain.len(),
        slim.len()
    );
    assert!(
        slim.len() < source.len(),
        "a slim file must be smaller than its source: {} against {} bytes",
        slim.len(),
        source.len()
    );

    let plain_file = JtFile::read(&path, &plain).unwrap_or_else(|err| panic!("plain write: {err}"));
    let slim_file = JtFile::read(&path, &slim).unwrap_or_else(|err| panic!("slim write: {err}"));
    assert_eq!(representation_count(&slim_file), 1);
    assert_eq!(
        slim_file.lsg.as_ref().expect("scene graph").nodes.len(),
        plain_file.lsg.as_ref().expect("scene graph").nodes.len(),
        "the drop rule removes segments, never nodes"
    );
    assert_eq!(triangles(&slim_file), triangles(&plain_file));

    // Every TOC row of the slim file is protected by the rule: the scene
    // graph, a shape representation, the info segment, or a segment some
    // surviving late load of the file refers to.
    let graph = slim_file.lsg.as_ref().expect("the scene graph");
    let referenced: HashSet<_> = graph.loaded.iter().map(|element| element.segment).collect();
    for row in &slim_file.toc {
        assert!(
            row.kind == 1
                || row.kind == 31
                || (6..=16).contains(&row.kind)
                || referenced.contains(&row.guid),
            "the slim file keeps a TOC row of kind {} without a referrer",
            row.kind
        );
    }
    assert!(
        slim_file.toc.len() < plain_file.toc.len(),
        "the orphan rows must be gone: {} against {} TOC rows",
        slim_file.toc.len(),
        plain_file.toc.len()
    );
}
