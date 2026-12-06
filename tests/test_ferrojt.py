"""Tests for the Python bindings.

The samples under ``data/ExampleFiles`` and the reference dumps under
``data/Reference`` are the same fixtures the Rust test suite uses, so the
Python layer is checked against the very same oracle.
"""

from __future__ import annotations

import json
import struct
from pathlib import Path
from typing import Any

import pytest

import ferrojt

DATA = Path(__file__).resolve().parent.parent / "data"
SAMPLES = DATA / "ExampleFiles"
REFERENCES = DATA / "Reference"

#: A small JT 9.5 file with a reference dump next to it.
BLOCK_95 = SAMPLES / "example_block_jt9.5.jt"
BLOCK_95_REF = REFERENCES / "example_block_jt9.5.json"

needs_sample = pytest.mark.skipif(
    not BLOCK_95.is_file() or not BLOCK_95_REF.is_file(),
    reason="the sample JT files are not checked out",
)


def drop_file_names(value: object) -> object:
    """Remove every ``FileName`` key so paths do not have to match."""
    if isinstance(value, dict):
        value.pop("FileName", None)
        for item in value.values():
            drop_file_names(item)
    elif isinstance(value, list):
        for item in value:
            drop_file_names(item)
    return value


def parsed(text: str) -> object:
    """Parse a dump, ignoring the file name of every object in it."""
    return drop_file_names(json.loads(text))


def test_package_exports() -> None:
    assert ferrojt.__version__
    assert callable(ferrojt.open)
    assert callable(ferrojt.detect_format)
    assert callable(ferrojt.dump)
    assert ferrojt.JtFile is not None
    for name in ("JtLsg", "JtNode", "JtMesh", "JtArray"):
        assert getattr(ferrojt, name) is not None, name
    assert "glb" in ferrojt.formats()


@pytest.mark.parametrize(
    ("name", "expected"),
    [
        ("gear.jt", "jt"),
        ("gear.GLB", "glb"),
        ("gear.gltf", "gltf"),
        ("gear.usda", "usd"),
        ("no-extension", "jt"),
    ],
)
def test_detect_format(name: str, expected: str) -> None:
    assert ferrojt.detect_format(name) == expected


def test_open_reports_missing_file(tmp_path) -> None:
    missing = tmp_path / "does-not-exist.jt"
    with pytest.raises(OSError):
        ferrojt.open(str(missing))


def test_open_rejects_a_file_that_is_not_jt(tmp_path) -> None:
    empty = tmp_path / "empty.jt"
    empty.write_bytes(b"")
    with pytest.raises(ValueError):
        ferrojt.open(str(empty))


@needs_sample
def test_model_repr_and_counts() -> None:
    model = ferrojt.open(str(BLOCK_95))
    assert model.node_count > 0
    # The file holds three identical levels of detail of one cube; an export
    # carries only the finest one.
    assert model.mesh_count == 1
    assert model.triangle_count == 12
    assert model.vertex_count > 0
    assert repr(model).startswith("Model(nodes=")
    assert any("block" in name for name in model.node_names())


@needs_sample
def test_jt_file_open_and_close() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert not jt.is_open
    # Nothing has been read, so the dump helpers return the empty string.
    assert jt.json() == ""
    assert jt.toc() == ""

    assert jt.open() is True
    assert jt.is_open
    assert jt.FileName == str(BLOCK_95)
    assert jt.file_name == str(BLOCK_95)
    assert repr(jt).endswith("open=True)")

    jt.file_name = str(SAMPLES / "example_block_jt8.1.jt")
    assert jt.FileName == str(SAMPLES / "example_block_jt8.1.jt")


def test_jt_file_reports_an_unreadable_file(tmp_path) -> None:
    missing = tmp_path / "does-not-exist.jt"
    jt = ferrojt.JtFile(str(missing))
    assert jt.open() is False
    assert not jt.is_open
    with pytest.raises(RuntimeError):
        jt.model()


@needs_sample
def test_jt_file_json_matches_the_reference() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    want = json.loads(BLOCK_95_REF.read_text(encoding="utf-8-sig"))
    assert parsed(jt.json()) == drop_file_names(want)


def pairs() -> list[tuple[Path, Path]]:
    """Every sample that has a reference dump next to it."""
    if not SAMPLES.is_dir():
        return []
    found = []
    for sample in sorted(SAMPLES.glob("*.jt")):
        reference = REFERENCES / f"{sample.stem}.json"
        if reference.is_file():
            found.append((sample, reference))
    return found


@pytest.mark.parametrize(
    ("sample", "reference"),
    pairs(),
    ids=[sample.name for sample, _ in pairs()],
)
def test_every_sample_matches_its_reference(sample: Path, reference: Path) -> None:
    """The Python layer reproduces the reference dump of the C++ tool."""
    jt = ferrojt.JtFile(str(sample))
    assert jt.open(), f"{sample} could not be read"

    want = json.loads(reference.read_text(encoding="utf-8-sig"))
    assert parsed(jt.json()) == drop_file_names(want)


@needs_sample
def test_jt_file_toc_is_a_subset_of_the_dump() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    toc_text = jt.toc()
    toc = json.loads(toc_text)
    assert toc["MajorVersion"] == "9"
    assert toc["MinorVersion"] == "5"
    assert len(toc["TocTable"]) == 8

    # DUMP_TOC alone keeps the scene graph but leaves the index arrays empty,
    # DUMP_ALL fills them.
    assert '"Indices":[],' in toc_text
    assert '"Indices":[],' not in jt.json()


@needs_sample
def test_jt_file_dump_matches_the_cli_output() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    assert parsed(jt.json()) == parsed(ferrojt.dump(str(BLOCK_95)))


def test_dump_raises_for_an_unreadable_file(tmp_path) -> None:
    with pytest.raises(OSError):
        ferrojt.dump(str(tmp_path / "nope.jt"))


@needs_sample
def test_jt_file_writes_gltf(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    assert jt.writeGlTf(str(tmp_path / "block")) is True
    assert (tmp_path / "block.gltf").is_file()

    # An extension that is already there is kept as it is.
    assert jt.write_gltf(str(tmp_path / "block.glb")) is True
    assert (tmp_path / "block.glb").is_file()

    document = json.loads((tmp_path / "block.gltf").read_text(encoding="utf-8"))
    assert document["asset"]["version"]
    assert document["meshes"]


@needs_sample
def test_jt_file_model_is_exportable(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    model = jt.model()
    assert model.triangle_count == 12
    data = model.to_bytes("glb")
    assert data[:4] == b"glTF"
    assert json.loads(model.to_json())["nodes"] == model.node_count

    out = tmp_path / "model.gltf"
    model.save(str(out))
    assert json.loads(out.read_text(encoding="utf-8"))["meshes"]

    usd = model.to_bytes("usd").decode("utf-8")
    assert usd.startswith("#usda 1.0\n(")
    assert "metersPerUnit = 0.001" in usd
    assert 'upAxis = "Z"' in usd

    usd_file = tmp_path / "model.usda"
    model.save(str(usd_file))
    text = usd_file.read_text(encoding="utf-8")
    # Each mesh is authored once in an invisible library and referenced by the
    # node that draws it.
    assert 'def Xform "FerroJT_Geometry"' in text
    assert 'token visibility = "invisible"' in text
    assert "point3f[] points" in text
    assert "prepend references = [</FerroJT_Geometry/GEOMETRY_0>]" in text
    assert text.count("point3f[] points") == model.mesh_count


@needs_sample
def test_usd_export_reuses_materials(tmp_path) -> None:
    """Two parts, two appearances: the plate file keeps both, the block file
    collapses its repeated colour attribute into one material."""
    for name, materials in (("example_block_jt9.5.jt", 1), ("opening_protection_plate1_jt9.5.jt", 2)):
        model = ferrojt.open(str(SAMPLES / name))
        text = model.to_bytes("usd").decode("utf-8")
        assert text.count('def Material "Material_') == materials
        assert text.count("def Xform \"GEOMETRY_") == model.mesh_count
        out = tmp_path / f"{name}.usda"
        model.save(str(out))
        assert out.read_text(encoding="utf-8") == text


#: The diffuse colours a sample paints its parts with, sorted, as its
#: reference dump states them. The plate files are the revealing ones: a grey
#: plate and a yellow-green screw, which is the appearance a viewer shows. The
#: 8.x writers round the cube colour differently from the 9.x ones.
COLOURS = {
    "example_block_jt10.3.jt": [[0.596063, 0.666667, 0.686259, 1.0]],
    "example_block_jt8.1.jt": [[0.6, 0.6, 0.6, 1.0]],
    "example_block_jt9.5.jt": [[0.596063, 0.666667, 0.686259, 1.0]],
    "opening_protection_plate1_jt8.0.jt": [
        [0.6, 0.6, 0.6, 1.0],
        [0.8, 1.0, 0.2, 1.0],
    ],
    "opening_protection_plate1_jt9.5.jt": [
        [0.6, 0.6, 0.6, 1.0],
        [0.8, 1.0, 0.2, 1.0],
    ],
}


def colour_ids() -> list[str]:
    return [name for name in COLOURS if (SAMPLES / name).is_file()]


def glb_json(data: bytes) -> dict:
    """Return the JSON document of a GLB blob.

    A GLB is a 12 byte header, then a chunk whose 4 byte length comes before
    its type, so the JSON itself starts at offset 20.
    """
    assert data[:4] == b"glTF", "not a GLB"
    (json_length,) = struct.unpack_from("<I", data, 12)
    return json.loads(data[20 : 20 + json_length])


@needs_sample
@pytest.mark.parametrize("name", colour_ids(), ids=colour_ids())
def test_the_colour_of_a_sample_reaches_the_gltf(name: str) -> None:
    """The colour of a JT part has to arrive as ``baseColorFactor``.

    ``Model.to_json()`` only reports counts, so the exported document is
    parsed to see the materials themselves.
    """
    model = ferrojt.read(str(SAMPLES / name))
    document = glb_json(model.to_bytes("glb"))

    materials = document["materials"]
    # A file repeats one appearance on every shape of a part, so the export
    # holds one material per distinct colour, not one per attribute.
    assert len(materials) == len(COLOURS[name]), f"{name}: materials were duplicated"

    got = sorted(
        material["pbrMetallicRoughness"]["baseColorFactor"] for material in materials
    )
    for colour, want in zip(got, sorted(COLOURS[name])):
        # The reference dumps print six significant digits, so compare loosely.
        assert all(abs(a - b) < 1e-5 for a, b in zip(colour, want)), name

    # The reference glTF writer pairs the colour with a matte, double sided
    # look. A roughness derived from the shininess exponent of a JT file would
    # make every part a mirror and blow the colour out to white.
    for material in materials:
        pbr = material["pbrMetallicRoughness"]
        assert pbr["metallicFactor"] == 0.2
        assert pbr["roughnessFactor"] == 0.8
        assert material["doubleSided"] is True
        # What a metallic/roughness workflow cannot express survives in
        # ``extras``, so a consumer does not have to re-read the JT file.
        assert set(material["extras"]) >= {
            "ambient",
            "specular",
            "shininess",
            "reflectivity",
        }, name

    # And every mesh has to point at one of those materials.
    for mesh in document["meshes"]:
        for primitive in mesh["primitives"]:
            assert primitive["material"] < len(materials), name


# ---------------------------------------------------------------------------
# The scene graph of a file: JtLsg, JtNode, JtMesh and JtArray.
#
# These handles expose the LSG of the JT file itself rather than the neutral
# model the exporters build, so every LOD tier of a file is visible and the
# representation id of a mesh is the identity that instancing shares.
# ---------------------------------------------------------------------------

PLATE_95 = SAMPLES / "opening_protection_plate1_jt9.5.jt"
PLATE_80 = SAMPLES / "opening_protection_plate1_jt8.0.jt"

needs_plate95 = pytest.mark.skipif(
    not PLATE_95.is_file(), reason="the plate sample is not checked out"
)
needs_plate80 = pytest.mark.skipif(
    not PLATE_80.is_file(), reason="the 8.0 plate sample is not checked out"
)


@needs_sample
def test_lsg_reports_the_scene_graph_of_a_file() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    graph = jt.lsg
    assert graph is not None
    assert graph.path.endswith("example_block_jt9.5.jt")

    # The block file is a Partition with one Meta Data child, one Part and
    # three LOD tiers of one shape.
    assert graph.node_count == 10
    assert graph.representation_count == 3
    assert len(graph.nodes()) == graph.node_count

    root = graph.root()
    assert root is not None and root == jt.root()
    assert root.class_name == "Partition"
    assert root.id == 0
    assert root.position == 0
    assert root.name == "example_block_nx8.5.asm"
    assert root.partition_file_name == "example_block_nx8_5.jt"
    assert root.up_axis == 0
    assert len(root) == root.child_count() == 1
    assert [child.class_name for child in root] == ["MetaData"]
    assert root[0] == root[-1] == graph.nodes()[1]
    assert len(root.descendants()) == graph.node_count - 1

    # A Partition carries neither transform nor properties.
    assert root.transform is None
    assert root.matrix is None
    assert root.properties() == {}
    assert root.attribute_names == []
    assert root.material() is None
    assert root.late_loads() == []

    classes = [node.class_name for node in graph.nodes()]
    assert classes[0] == "Partition"
    assert "Part" in classes and "Shape" in classes
    assert repr(graph).startswith("JtLsg(path=")


@needs_sample
def test_a_node_reports_its_own_jt_details() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    graph = jt.lsg

    part = graph.nodes()[2]
    assert part.class_name == "Part"
    assert part.name == "example_block_750.part"
    # The key/value stream of the late loads: the same pairs the dump prints.
    # Note that ``Name::`` is the property the translator wrote, which is not
    # always the object name of the node — the block file spells the one
    # without the extension and the other with it.
    properties = part.properties()
    assert properties["Name::"] == "example_block_750"
    assert properties["LAYER::"] == "1"
    assert properties["CAD_MASS::"]
    assert part.layers == [1]

    shape = next(node for node in graph.nodes() if node.class_name == "Shape")
    assert shape.bounds == [0.0, 0.0, 0.0, 100.0, 80.0, 60.0]
    assert shape.area == pytest.approx(37600.0)
    assert shape.is_tri_strip_set is True
    assert shape.attribute_names == ["Material"]
    material = shape.material()
    assert material is not None
    assert set(material) == {
        "ambient",
        "diffuse",
        "specular",
        "emission",
        "shininess",
        "reflectivity",
    }
    assert material["diffuse"] == pytest.approx(
        [0.596063, 0.666667, 0.686259, 1.0], abs=1e-5
    )
    # The shape itself has no transform attribute — the segment type of its
    # representation is the plain "Shape" of a JT 9.x file.
    assert shape.transform is None
    assert shape.mesh_ids == [4]
    assert shape.subtree_mesh_ids() == [4]
    assert [mesh.id for mesh in shape.meshes()] == [4]
    assert [mesh.id for mesh in shape.subtree_meshes()] == [4]


@needs_sample
def test_lsg_meshes_are_the_representations_of_the_file() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    graph = jt.lsg

    meshes = graph.meshes()
    assert [mesh.id for mesh in meshes] == [4, 5, 6]
    assert [mesh.id for mesh in jt.meshes()] == [4, 5, 6]
    for mesh in meshes:
        assert mesh.element_class == "JtElement_ShapeLOD_TriStripSet"
        assert mesh.segment_type_name == "Shape"
        assert mesh.segment
        assert mesh.index_count == 36
        assert mesh.vertex_count == 24
        assert mesh.normal_count == 24
        assert mesh.triangle_count == 12
        assert mesh.is_empty is False
        assert mesh.normal_binding is None
        assert mesh.array_names == ["indices", "vertices", "normals"]
        assert repr(mesh).startswith("JtMesh(id=")

    # JT 9.x stores one tier per "Shape" segment, so all three tiers of the
    # block are visible here even though the export keeps only the finest.
    assert sum(mesh.triangle_count for mesh in meshes) == 36

    assert graph.mesh(4) == meshes[0]
    assert hash(graph.mesh(4)) == hash(meshes[0])
    with pytest.raises(IndexError, match="no representation"):
        graph.mesh(0)
    with pytest.raises(IndexError, match="no representation"):
        graph.mesh(999)


@needs_plate95
def test_an_instance_shares_one_representation_instead_of_copying_it() -> None:
    """The plate file holds one screw and instantiates it twice.

    The two ``Instance`` nodes carry no geometry of their own; they point at
    one shared subtree, so both see the same representation ids.
    """
    jt = ferrojt.JtFile(str(PLATE_95))
    assert jt.open()
    graph = jt.lsg

    assert graph.node_count == 21
    assert graph.representation_count == 6
    assert [mesh.id for mesh in graph.meshes()] == [4, 5, 6, 11, 12, 13]

    instances = [node for node in graph.nodes() if node.is_instance]
    assert len(instances) == 2
    assert [node.name for node in instances] == ["shcs.asm", "shcs.asm"]
    assert [node.position for node in instances] == [10, 20]

    first, second = instances
    assert first.instance_target() == second.instance_target()
    target = first.instance_target()
    assert target is not None
    assert target.class_name == "MetaData"
    # The layer tag of the plate sits on that meta data, not on the part.
    assert target.layers == [20]
    assert target.properties()["LAYER::"] == "20"

    # An instance has no representation itself, only the subtree it targets.
    assert first.mesh_ids == [] and second.mesh_ids == []
    assert first.subtree_mesh_ids() == second.subtree_mesh_ids() == [11, 12, 13]
    assert [mesh.id for mesh in first.subtree_meshes()] == [11, 12, 13]

    # The two placements differ only by the translation of the instance.
    assert first.transform["translation"] == [0.0, -25.0, 15.0]
    assert second.transform["translation"] == [0.0, 25.0, 15.0]
    for node in (first, second):
        assert node.rotation == [0.0, 0.0, 0.0, 1.0]
        assert node.scale == [1.0, 1.0, 1.0]
        assert node.matrix is not None
    assert first.translation == [0.0, -25.0, 15.0]

    # One screw, two placements: the shared representations appear once each.
    screw = [mesh for mesh in graph.meshes() if mesh.id in (11, 12, 13)]
    assert len(screw) == 3


@needs_plate80
def test_an_8_x_file_names_its_lod_tiers_by_segment_type() -> None:
    """JT 8.x uses one segment type per tier, JT 9.x uses "Shape" for all."""
    jt = ferrojt.JtFile(str(PLATE_80))
    assert jt.open()
    graph = jt.lsg

    assert graph.node_count == 25
    assert graph.representation_count == 8
    meshes = graph.meshes()
    assert [mesh.id for mesh in meshes] == [4, 5, 6, 7, 11, 12, 13, 14]
    assert [mesh.segment_type_name for mesh in meshes] == [
        "Shape LOD0",
        "Shape LOD1",
        "Shape LOD2",
        "Shape LOD3",
        "Shape LOD0",
        "Shape LOD1",
        "Shape LOD2",
        "Shape LOD3",
    ]
    assert [mesh.segment_type for mesh in meshes] == [7, 8, 9, 10, 7, 8, 9, 10]
    # The 8.x writers store a per-vertex normal binding.
    assert {mesh.normal_binding for mesh in meshes} == {1}

    instances = [node for node in graph.nodes() if node.is_instance]
    assert [node.subtree_mesh_ids() for node in instances] == [
        [11, 12, 13, 14],
        [11, 12, 13, 14],
    ]


@needs_sample
def test_mesh_arrays_are_numpy_compatible_and_zero_copy() -> None:
    numpy = pytest.importorskip("numpy")
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    mesh = jt.lsg.mesh(4)

    arrays = mesh.arrays()
    assert list(arrays) == ["indices", "vertices", "normals"]

    indices = numpy.asarray(mesh.array("indices"))
    vertices = numpy.asarray(mesh.array("vertices"))
    normals = numpy.asarray(mesh.array("normals"))

    assert indices.dtype == numpy.int32
    assert indices.shape == (36,)
    assert vertices.dtype == numpy.float32
    assert vertices.shape == (24, 3)
    assert normals.shape == (24, 3)

    # Zero copy: NumPy borrows the decoded arrays of the file.
    assert indices.flags.owndata is False
    assert vertices.flags.owndata is False
    assert numpy.shares_memory(vertices, numpy.asarray(mesh.array("vertices")))
    assert numpy.shares_memory(vertices, numpy.asarray(memoryview(mesh.array("vertices"))))

    # The buffer itself is read-only and shaped like the channel.
    view = memoryview(mesh.array("vertices"))
    assert view.readonly is True
    assert view.ndim == 2
    assert view.shape == (24, 3)
    assert view.strides == (12, 4)
    assert view.format == "f"
    assert view.nbytes == 24 * 3 * 4
    with pytest.raises((TypeError, NotImplementedError)):
        view[0][0] = 1.0
    # NumPy sees the read-only flag and refuses to hand out a writable view.
    with pytest.raises(ValueError):
        numpy.asarray(mesh.array("vertices")).flags.writeable = True

    # The handle agrees with what NumPy sees.
    array = mesh.array("vertices")
    assert array.ndim == 2
    assert array.shape == [24, 3]
    assert array.itemsize == 4
    assert array.format == "f"
    assert array.mesh_id == 4
    assert len(array) == len(view) == len(vertices) == 24
    assert repr(array).startswith("JtArray(mesh=4")

    # The values are the ones the file holds: the block spans 100 x 80 x 60.
    assert vertices.min(axis=0).tolist() == [0.0, 0.0, 0.0]
    assert vertices.max(axis=0).tolist() == [100.0, 80.0, 60.0]
    assert indices.min() == 0
    assert indices.max() == 23

    with pytest.raises(ValueError, match="unknown array"):
        mesh.array("bogus")


@needs_sample
def test_node_handles_compare_by_position_in_the_graph() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    graph = jt.lsg

    assert graph.root() == jt.root() == graph.nodes()[0]
    assert hash(graph.root()) == hash(jt.root())
    assert graph.nodes()[0] != graph.nodes()[1]
    assert graph.root() != 7

    root = graph.root()
    with pytest.raises(IndexError, match="it has 1"):
        root[5]
    assert root[-1] is not None
    assert list(root) == [root[0]]
    assert iter(root).__class__.__name__ != "list"
    assert root.unresolved_children() == 0
    assert repr(root).startswith('JtNode(class="Partition"')


#: The layer filters each sample declares, and the one an export uses by
#: default. A JT 8.x file declares none at all, and every newer sample leaves
#: ``ACTIVELAYERFILTER::`` empty — so none of them filters anything, exactly as
#: the C++ exporter and a viewer such as NOVO treat such a file.
FILTERS = {
    "example_block_jt10.3.jt": (["ALL", "LAYCUR"], None),
    "example_block_jt8.1.jt": ([], None),
    "example_block_jt9.5.jt": (["ALL", "LAYCUR"], None),
    "opening_protection_plate1_jt8.0.jt": ([], None),
    "opening_protection_plate1_jt9.5.jt": (["ALL", "LAYCUR"], None),
}


def sample_ids() -> list[str]:
    return [name for name in FILTERS if (SAMPLES / name).is_file()]


@needs_sample
def test_the_declared_layer_filters_are_the_ones_of_the_reference() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    assert jt.layer_filters() == ["ALL", "LAYCUR"]
    assert jt.active_layer_filter() is None

    # The dump still shows every filter of the file, filtered export or not.
    assert "layer-filter" in jt.json()


def test_a_filter_that_is_not_active_hides_nothing() -> None:
    """A CAD system declares a dozen filters; only the named one may hide a part.

    Every sample leaves ``ACTIVELAYERFILTER::`` empty, so its own export keeps
    all the geometry — the way NOVO displays such a file.
    """
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    assert jt.active_layer_filter() is None
    assert jt.model().triangle_count == jt.model(all_layers=True).triangle_count


@pytest.mark.parametrize("name", sample_ids(), ids=sample_ids())
def test_layer_filters_of_a_sample(name: str) -> None:
    declared, default = FILTERS[name]
    jt = ferrojt.JtFile(str(SAMPLES / name))
    assert jt.open(), f"{name} could not be read"

    assert jt.layer_filters() == declared
    assert jt.active_layer_filter() == default


@pytest.mark.parametrize("name", sample_ids(), ids=sample_ids())
def test_no_sample_loses_a_part_to_its_own_filter(name: str) -> None:
    declared, _ = FILTERS[name]
    jt = ferrojt.JtFile(str(SAMPLES / name))
    assert jt.open(), f"{name} could not be read"

    filtered = jt.model()
    unfiltered = jt.model(all_layers=True)
    assert filtered.node_count == unfiltered.node_count
    assert filtered.triangle_count == unfiltered.triangle_count

    # Asking for a filter the file does not declare is an error, and the
    # message names the ones it does.
    if declared:
        with pytest.raises(ValueError, match=", ".join(declared)):
            jt.model(layer_filter="nope")
        assert jt.model(layer_filter=declared[-1]).triangle_count == filtered.triangle_count
    else:
        with pytest.raises(ValueError, match="no layer filters"):
            jt.model(layer_filter="nope")


@needs_sample
def test_layer_filter_and_all_layers_cannot_be_combined() -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    with pytest.raises(ValueError, match="cannot be combined"):
        jt.model(layer_filter="ALL", all_layers=True)
    with pytest.raises(ValueError, match="cannot be combined"):
        ferrojt.open(str(BLOCK_95), layer_filter="ALL", all_layers=True)


@needs_sample
def test_read_accepts_the_layer_keywords(tmp_path) -> None:
    model = ferrojt.read(str(BLOCK_95))
    assert model.triangle_count == 12

    # A file without layer information exports everything either way.
    other = ferrojt.read(str(SAMPLES / "example_block_jt8.1.jt"), all_layers=True)
    assert other.triangle_count > 0

    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    assert jt.write_gltf(str(tmp_path / "laycur"), layer_filter="LAYCUR") is True
    assert (tmp_path / "laycur.gltf").is_file()
    assert jt.writeGlTf(str(tmp_path / "all"), all_layers=True) is True
    assert (tmp_path / "all.gltf").is_file()


@needs_sample
def test_a_file_without_layer_information_has_no_default_filter() -> None:
    jt = ferrojt.JtFile(str(SAMPLES / "example_block_jt8.1.jt"))
    assert jt.open()

    assert jt.layer_filters() == []
    assert jt.active_layer_filter() is None
    assert jt.model().triangle_count == jt.model(all_layers=True).triangle_count


#: The one sample without a reference dump. It is also the biggest one: 2158
#: nodes, 106 shapes and a little over a million triangles.
SERVER = SAMPLES / "SampleJT_Server.jt"

needs_server = pytest.mark.skipif(
    not SERVER.is_file(), reason="the server sample is not checked out"
)


@needs_server
def test_every_primitive_of_the_export_has_a_position() -> None:
    """No shape of the biggest sample reaches the glTF writer without vertices.

    glTF requires a ``POSITION`` attribute in every primitive, and this file
    used to abort the whole document with "a primitive without a POSITION
    attribute cannot be exported to glTF": one of its shapes failed to decode,
    and the reader kept the node but had no geometry for it.
    """
    model = ferrojt.read(str(SERVER))
    assert model.node_count == 2158
    assert model.mesh_count == 106
    assert model.triangle_count == 129067

    document = glb_json(model.to_bytes("glb"))
    assert len(document["nodes"]) == model.node_count
    assert len(document["meshes"]) == model.mesh_count
    for mesh in document["meshes"]:
        for primitive in mesh["primitives"]:
            assert "POSITION" in primitive["attributes"], "a primitive has no POSITION"
            assert primitive["attributes"]["POSITION"] is not None


@needs_server
def test_the_file_view_decodes_every_representation_of_the_sample() -> None:
    """Every representation of the server sample holds real arrays.

    One of its shapes used to fail to decode, which left the shape it belongs to
    with an empty vertex array: the export dropped it, the file view kept it.
    The two views now agree on the geometry, and no ``JtArray`` of a decoded
    shape is empty.
    """
    numpy = pytest.importorskip("numpy")
    jt = ferrojt.JtFile(str(SERVER))
    assert jt.open()
    graph = jt.lsg

    assert graph.node_count == 2158
    assert len(graph.nodes()) == 2158
    assert len(graph.root().descendants()) == 2157

    meshes = list(graph.meshes())
    assert graph.representation_count == 106
    assert len(meshes) == 106
    assert [mesh.id for mesh in meshes if mesh.is_empty] == []
    assert sum(mesh.triangle_count for mesh in meshes) == 129067

    for mesh in meshes:
        assert "vertices" in mesh.array_names, mesh.id
        for name in mesh.array_names:
            array = mesh.array(name)
            assert len(array) == mesh.vertex_count or name == "indices"
            data = numpy.asarray(array)
            assert data.size > 0, (mesh.id, name)
            assert data.dtype == (numpy.int32 if name == "indices" else numpy.float32)


# ---------------------------------------------------------------------------
# Writing a file back out at the revision of the caller's choice.
#
# JT frames nearly everything by major version and stores its triangles in one
# of two representations: 8.x uses the vertex-based lossless one, 9.x and 10.x
# the topologically compressed coder. A rewrite therefore stays inside the
# family of the source, and inside a family it only moves the version gates.
# ---------------------------------------------------------------------------


def triangle_set(path: str) -> list[tuple[bytes, bytes, bytes]]:
    """Every triangle of a file as the bytes of its three corner positions.

    Each triangle is rotated to start at its smallest corner and the whole list
    is sorted, so the set does not depend on how a representation lays out its
    vertex table. That is the only comparison that survives a revision change:
    the topological coder of JT 9.x and 10.x keeps one vertex instance per
    triangle corner and orders them differently from the source.

    It walks *every* level of detail, so it is only comparable between files
    carrying the same tiers — [`finest_triangle_set`] is the one to use against
    a file written with only the finest one.
    """
    numpy = pytest.importorskip("numpy")
    jt = ferrojt.JtFile(path)
    assert jt.open()
    return _triangles(jt, jt.lsg.meshes())


def finest_triangle_set(path: str) -> list[tuple[bytes, bytes, bytes]]:
    """The triangles of the finest level of detail of a file.

    JT never stores a tier: it is the position of the group under its
    ``RangeLOD``, so the first group is the finest one. A file without an LOD
    node holds one tier and yields all of its geometry.
    """
    jt = ferrojt.JtFile(path)
    assert jt.open()
    for node in jt.lsg.nodes():
        if node.class_name in ("RangeLOD", "LOD"):
            return _triangles(jt, node.children()[0].subtree_meshes())
    return _triangles(jt, jt.lsg.meshes())


def _triangles(jt: ferrojt.JtFile, meshes: list) -> list[tuple[bytes, bytes, bytes]]:
    numpy = pytest.importorskip("numpy")
    out = []
    for mesh in meshes:
        if mesh.is_empty:
            continue
        vertices = numpy.asarray(mesh.array("vertices")).reshape(-1, 3)
        for triangle in numpy.asarray(mesh.array("indices")).reshape(-1, 3):
            corners = [vertices[index].tobytes() for index in triangle]
            start = min(range(3), key=lambda at: corners[at])
            out.append(tuple(corners[(start + at) % 3] for at in range(3)))
    return sorted(out)


def toc_of(path: str) -> dict[str, object]:
    """The version banner and the segment types of a file."""
    jt = ferrojt.JtFile(path)
    assert jt.open()
    return json.loads(jt.toc())


@needs_sample
def test_a_write_without_a_revision_keeps_the_revision_of_the_source(tmp_path) -> None:
    source = tmp_path / "block.jt"
    source.write_bytes(BLOCK_95.read_bytes())

    jt = ferrojt.JtFile(str(source))
    assert jt.open()
    target = tmp_path / "again.jt"
    assert jt.write_jt(str(target), all_lods=True, all_layers=True) is True

    toc = toc_of(str(target))
    assert (toc["MajorVersion"], toc["MinorVersion"]) == ("9", "5")
    assert len(toc["TocTable"]) == 8
    assert triangle_set(str(target)) == triangle_set(str(BLOCK_95))


@needs_sample
def test_a_write_without_a_revision_drops_the_coarse_levels_of_detail(
    tmp_path,
) -> None:
    """The default is the export view, not a copy.

    Leaving ``all_lods`` out keeps only the finest tier, which is what an
    exporter wants — and it is what makes the rewrite smaller than the source.
    The revision still stays at 9.5, because keeping it is what allows the
    segments in between to be copied byte for byte.
    """
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    target = tmp_path / "finest.jt"
    assert jt.write_jt(str(target)) is True

    toc = toc_of(str(target))
    assert (toc["MajorVersion"], toc["MinorVersion"]) == ("9", "5")
    assert len(toc["TocTable"]) == 6, "two shape segments less than the source"

    again = ferrojt.JtFile(str(target))
    assert again.open()
    assert again.lsg.node_count == 10, "no node is ever dropped"
    assert again.lsg.representation_count == 1
    assert again.model().triangle_count == 12
    # The nodes that lost their representation are still dumped, and their
    # attributes still close the object cleanly.
    assert json.loads(again.json())["LSG"] is not None


@needs_plate95
def test_a_file_can_be_written_at_another_revision(tmp_path) -> None:
    jt = ferrojt.JtFile(str(PLATE_95))
    assert jt.open()
    target = tmp_path / "plate10.jt"
    assert jt.write_jt(str(target), all_lods=True, all_layers=True, version="10.3") is True

    toc = toc_of(str(target))
    assert (toc["MajorVersion"], toc["MinorVersion"]) == ("10", "3")
    assert len(toc["TocTable"]) == 15
    # JT 10.x names its levels of detail by segment type 7, 8 and 9; the 9.5
    # source calls all six of them type 6.
    kinds = sorted(row[1] for row in toc["TocTable"])
    assert kinds == [1, 3, 3, 4, 4, 4, 4, 7, 7, 8, 8, 9, 9, 17, 17]

    again = ferrojt.JtFile(str(target))
    assert again.open()
    assert again.lsg.node_count == 21
    assert again.lsg.representation_count == 6
    assert sum(mesh.triangle_count for mesh in again.lsg.meshes()) == 922
    assert triangle_set(str(target)) == triangle_set(str(PLATE_95))


@needs_sample
def test_a_revision_change_explodes_the_vertex_table(tmp_path) -> None:
    numpy = pytest.importorskip("numpy")
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    target = tmp_path / "block10.jt"
    assert jt.write_jt(str(target), all_lods=True, all_layers=True, version="10.3") is True

    again = ferrojt.JtFile(str(target))
    assert again.open()
    before = sorted(mesh.index_count for mesh in jt.lsg.meshes())
    after = sorted(mesh.index_count for mesh in again.lsg.meshes())
    assert before == after, "the coder keeps the triangle count"

    # The vertex table is what the coder changes: a 24-corner cube comes back
    # as 36 instances per representation, because the dual walk keeps one
    # vertex instance per triangle corner. The index count, and therefore the
    # triangle count, is untouched.
    def tables(graph) -> list[int]:
        return sorted(mesh.vertex_count for mesh in graph.meshes())

    assert tables(jt.lsg) == [24, 24, 24]
    assert tables(again.lsg) == [36, 36, 36]
    assert numpy.asarray(again.lsg.meshes()[0].array("indices")).tolist() == list(range(36))


@needs_sample
def test_the_two_representation_families_cannot_be_exchanged(tmp_path) -> None:
    want = "only the coder of the revision of the source file"
    for name, revision in [
        ("example_block_jt8.1.jt", "10.3"),
        ("example_block_jt9.5.jt", "8.1"),
        ("opening_protection_plate1_jt8.0.jt", "9.5"),
    ]:
        jt = ferrojt.JtFile(str(SAMPLES / name))
        assert jt.open()
        with pytest.raises(ValueError, match=want):
            jt.write_jt(str(tmp_path / f"{name}-{revision}.jt"), version=revision)


@needs_server
def test_a_mesh_the_coder_cannot_hold_is_refused(tmp_path) -> None:
    """The topological coder needs a closed two-manifold.

    ``SampleJT_Server.jt`` is a real CAD assembly with open edges, so its
    shapes cannot be re-encoded — the write is refused rather than producing a
    file whose shapes come back empty.
    """
    jt = ferrojt.JtFile(str(SERVER))
    assert jt.open()
    with pytest.raises(ValueError, match="not a closed two-manifold"):
        jt.write_jt(str(tmp_path / "server10.jt"), version="10.3")

    # A segment whose framing depends on the revision cannot be copied either:
    # JT 10.x added the info segment, which no 9.x file can hold.
    block = ferrojt.JtFile(str(SAMPLES / "example_block_jt10.3.jt"))
    assert block.open()
    with pytest.raises(ValueError, match="segment type 31"):
        block.write_jt(str(tmp_path / "block95.jt"), version="9.5")


@needs_sample
def test_an_unsupported_revision_is_refused(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    with pytest.raises(ValueError, match="cannot be written"):
        jt.write_jt(str(tmp_path / "nope.jt"), version="11")
    with pytest.raises(ValueError, match="is not a JT version number"):
        jt.write_jt(str(tmp_path / "nope.jt"), version="nonsense")

    # A bare major picks the minor this crate writes for that revision.
    target = tmp_path / "bare.jt"
    assert jt.write_jt(str(target), version="9") is True
    assert toc_of(str(target))["MinorVersion"] == "5"


@needs_sample
def test_write_jt_rejects_an_impossible_layer_choice(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    with pytest.raises(ValueError, match="cannot be combined"):
        jt.write_jt(str(tmp_path / "clash.jt"), layer_filter="ALL", all_layers=True)
    with pytest.raises(ValueError, match="nope"):
        jt.write_jt(str(tmp_path / "nope.jt"), layer_filter="nope")
    assert not (tmp_path / "clash.jt").exists()
    assert not (tmp_path / "nope.jt").exists()


# ---------------------------------------------------------------------------
# ``jt2jt``: the slimming rewrite.
#
# The default applies the layer filter the file itself points at, keeps only
# LOD 0 and drops the data segments no surviving node references any more.
# What must never happen is losing anything a node still refers to, so on the
# samples whose segments are all referenced the file only shrinks by its
# coarse tiers — and only the JT 10.3 block carries orphans for the drop rule.
# ---------------------------------------------------------------------------

BLOCK_103 = SAMPLES / "example_block_jt10.3.jt"
needs_block103 = pytest.mark.skipif(
    not BLOCK_103.is_file(), reason="no JT 10.3 sample in data/ExampleFiles"
)


@needs_sample
def test_jt2jt_writes_a_smaller_file_with_only_lod_zero(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()
    target = tmp_path / "block.slim.jt"
    assert jt.jt2jt(str(target)) is True

    assert target.stat().st_size < BLOCK_95.stat().st_size
    slim = ferrojt.JtFile(str(target))
    assert slim.open()
    assert slim.lsg.node_count == 10, "nodes are never dropped"
    assert slim.lsg.representation_count == 1
    assert slim.model().triangle_count == 12
    assert json.loads(slim.json())["LSG"] is not None


@needs_sample
def test_jt2jt_names_the_default_output_after_the_input(tmp_path) -> None:
    source = tmp_path / "example_block_jt9.5.jt"
    source.write_bytes(BLOCK_95.read_bytes())
    jt = ferrojt.JtFile(str(source))
    assert jt.open()
    assert jt.jt2jt() is True

    assert (tmp_path / "example_block_jt9.5.slim.jt").is_file()


@needs_block103
def test_jt2jt_drops_the_segments_no_node_references(tmp_path) -> None:
    """The JT 10.3 block stores payloads no node of the file reads.

    Dropping them is what ``--keep-data-segments`` is the escape hatch for;
    keeping them reproduces the plain write, dropping them cuts the file to
    well below two thirds of it.
    """
    jt = ferrojt.JtFile(str(BLOCK_103))
    assert jt.open()
    kept = tmp_path / "kept.jt"
    slim = tmp_path / "slim.jt"
    assert jt.jt2jt(str(kept), keep_data_segments=True) is True
    assert jt.jt2jt(str(slim)) is True

    kept_rows = len(toc_of(str(kept))["TocTable"])
    slim_rows = len(toc_of(str(slim))["TocTable"])
    assert slim_rows < kept_rows, "the orphan TOC rows must be gone"
    assert slim.stat().st_size * 3 < kept.stat().st_size * 2

    back = ferrojt.JtFile(str(slim))
    assert back.open()
    assert back.lsg.representation_count == 1
    assert back.model().triangle_count == 12
    assert triangle_set(str(slim)) == triangle_set(str(kept))


@needs_sample
def test_jt2jt_rejects_an_impossible_layer_choice(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    with pytest.raises(ValueError, match="cannot be combined"):
        jt.jt2jt(str(tmp_path / "clash.jt"), layer_filter="ALL", all_layers=True)
    with pytest.raises(ValueError, match="nope"):
        jt.jt2jt(str(tmp_path / "nope.jt"), layer_filter="nope")
    assert not (tmp_path / "clash.jt").exists()
    assert not (tmp_path / "nope.jt").exists()


# ---------------------------------------------------------------------------
# Reading glTF and writing JT.
#
# ``open`` dispatches on the extension and ``save``/``to_bytes`` accept "jt",
# so a file can be moved between the two containers through the neutral model.
# That path is not a copy: the model is rebuilt from the glTF document and the
# JT file is built from nothing, so the scene graph gains the root partition of
# the builder and the revision is chosen by the writer, not inherited.
# ---------------------------------------------------------------------------


def banner(path: str) -> str:
    """The JT banner of a file, the first 14 bytes of its ASCII header."""
    return Path(path).read_bytes()[:14].decode("ascii")


@needs_sample
def test_a_glb_file_opens_as_a_model(tmp_path) -> None:
    """``open`` reads a glTF asset, not only a JT package."""
    source = ferrojt.open(str(BLOCK_95))
    glb = tmp_path / "block.glb"
    source.save(str(glb))

    assert ferrojt.detect_format(str(glb)) == "glb"
    back = ferrojt.open(str(glb))
    assert back.mesh_count == source.mesh_count
    assert back.triangle_count == source.triangle_count
    assert back.material_count == source.material_count
    assert back.node_count == source.node_count

    text = tmp_path / "block.gltf"
    source.save(str(text))
    assert json.loads(text.read_text(encoding="utf-8"))["asset"]["version"] == "2.0"
    assert ferrojt.open(str(text)).triangle_count == source.triangle_count


@needs_sample
def test_a_glb_file_writes_back_out_as_jt(tmp_path) -> None:
    """The whole chain: JT, glTF, model, JT, read again."""
    source = ferrojt.open(str(BLOCK_95))
    glb = tmp_path / "block.glb"
    source.save(str(glb))

    target = tmp_path / "block.jt"
    ferrojt.open(str(glb)).save(str(target))
    assert banner(str(target)).startswith("Version 10.3")

    again = ferrojt.open(str(target))
    # The builder adds its root partition, and a graph that came out of glTF
    # gains the chain a consumer walks down to a part — meta data, instance,
    # part, level-of-detail span and tier group — so the graph is six nodes
    # deeper than the glTF document it was built from.
    assert again.node_count == source.node_count + 6
    assert again.mesh_count == source.mesh_count
    assert again.triangle_count == source.triangle_count
    # The export keeps only the finest tier, so that is the tier to compare.
    # The three tiers of the source are *not* identical — they are the same
    # cube at three quantisations — so the full set of the file cannot match.
    assert finest_triangle_set(str(target)) == finest_triangle_set(str(BLOCK_95))


@needs_sample
def test_a_converted_file_wraps_its_graph_in_the_classes_a_consumer_walks(
    tmp_path,
) -> None:
    """A glTF conversion gains the chain of a CAD file.

    A consumer that builds a scene graph of its own walks from the root
    partition down to a part and reads the geometry under the level-of-detail
    span of that part. Shapes straight under the partition leave that walk with
    nothing, which reads as a file that will not load. So the writer mirrors the
    chain of the samples, with the instance *referring* to the part rather than
    containing it, and one tier in the span because a neutral model has one
    level of detail.
    """
    source = ferrojt.open(str(BLOCK_95))
    glb = tmp_path / "block.glb"
    source.save(str(glb))

    target = tmp_path / "chain.jt"
    ferrojt.open(str(glb)).save(str(target))

    file = ferrojt.JtFile(str(target))
    assert file.open()
    graph = file.lsg
    assert graph is not None

    chain: list[str] = []
    node = graph.root()
    assert node is not None
    while True:
        chain.append(node.class_name)
        if node.class_name == "RangeLOD":
            break
        node = (
            node.instance_target()
            if node.is_instance
            else node.children()[0]
        )
    assert chain == ["Partition", "MetaData", "Instance", "Part", "RangeLOD"], (
        "the classes from the root down to the level-of-detail span"
    )

    # The instance refers to the part instead of holding it as a child.
    instance = next(n for n in graph.nodes() if n.is_instance)
    assert instance.instance_target().class_name == "Part"
    assert instance.child_count() == 0, "an instance holds no child"
    assert instance.name == "chain.part", "the instance is named after the file"

    # The span holds exactly one tier — the finest, and the only one a neutral
    # model has — and the geometry hangs under it.
    spans = [n for n in graph.nodes() if n.class_name == "RangeLOD"]
    assert len(spans) == 1, "the wrapper adds exactly one level-of-detail span"
    tiers = spans[0].children()
    assert len(tiers) == 1, "one level of detail, because the model has one"
    assert tiers[0].class_name == "Group", "a tier of a range span is a group"
    assert graph.representation_count == source.mesh_count
    assert sum(mesh.triangle_count for mesh in graph.meshes()) == source.triangle_count


@needs_sample
def test_a_written_file_names_its_root_partition(tmp_path) -> None:
    """The root partition of a written file names the file it is in.

    This is not decoration: a consumer that builds a scene graph of its own
    creates the root node from that name and refuses a file whose partition is
    unnamed, which reads as "Unable in find root node". A file written to a path
    knows its own name; :meth:`Model.to_bytes` cannot know a destination and
    names the root after the file the model was read from instead.
    """
    model = ferrojt.open(str(BLOCK_95))

    target = tmp_path / "assembly.jt"
    model.save(str(target))
    file = ferrojt.JtFile(str(target))
    file.open()
    root = file.lsg.root()
    assert root is not None
    assert root.class_name == "Partition"
    assert root.name == "assembly.jt"

    # Bytes have no destination, so the name of the source is kept — including
    # the dot inside its stem, which is why the extension is read off the last
    # dot rather than the first.
    (tmp_path / "sourced.jt").write_bytes(model.to_bytes("jt"))
    file = ferrojt.JtFile(str(tmp_path / "sourced.jt"))
    file.open()
    assert file.lsg.root().name == "example_block_jt9.5.jt"


@needs_sample
def test_a_written_file_stacks_its_classes_only_once(tmp_path) -> None:
    """A file written from a model owns exactly one partition, no deeper than the source.

    A model read from JT already carries a root partition, and the writer used to
    build a second one of its own and hang the model's under it. The file parsed,
    a consumer reported a root, and then nothing was ever drawn — the part ended
    up one level deeper than the walk a viewer performs reaches. So the check is
    structural rather than a picture: one partition, and a part no further down
    than in the file the model came from.
    """
    def depth_of(graph: Any, class_name: str) -> int | None:
        """The shortest path from the root to a node of that class."""
        best: int | None = None

        def walk(node: Any, depth: int) -> None:
            nonlocal best
            if best is not None and depth >= best:
                return
            if node.class_name == class_name:
                best = depth
                return
            for child in node.children():
                walk(child, depth + 1)

        root = graph.root()
        if root is not None:
            walk(root, 0)
        return best

    source = ferrojt.JtFile(str(BLOCK_95))
    source.open()
    model = ferrojt.open(str(BLOCK_95))

    target = tmp_path / "again.jt"
    model.save(str(target))
    written = ferrojt.JtFile(str(target))
    written.open()

    partitions = [n for n in written.lsg.nodes() if n.class_name == "Partition"]
    assert len(partitions) == 1, "the file owns a single root partition"

    want = depth_of(source.lsg, "Part")
    got = depth_of(written.lsg, "Part")
    assert got is not None and want is not None
    assert got <= want, f"the part sits at depth {got}, the source has it at {want}"

    assert written.lsg.representation_count == model.mesh_count
    assert sum(m.triangle_count for m in written.lsg.meshes()) == model.triangle_count


@needs_sample
def test_to_bytes_names_the_revision_of_a_jt_export(tmp_path) -> None:
    model = ferrojt.open(str(BLOCK_95))

    data = model.to_bytes("jt")
    assert data[:14].decode("ascii").startswith("Version 10.3")
    for text, want in (("9.5", "Version 9.5"), ("8", "Version 8.1"), ("9", "Version 9.5")):
        named = model.to_bytes("jt", version=text)
        assert named[: len(want)].decode("ascii") == want, text

    target = tmp_path / "block95.jt"
    model.save(str(target), version="9.5")
    assert banner(str(target)).startswith("Version 9.5")
    assert ferrojt.open(str(target)).triangle_count == model.triangle_count

    with pytest.raises(ValueError, match="is not a JT version number"):
        model.to_bytes("jt", version="nonsense")
    with pytest.raises(ValueError, match="cannot be written"):
        model.to_bytes("jt", version="11")
    # A revision is a JT option, so naming one for another format is a mistake.
    with pytest.raises(ValueError, match="only applies to the JT format"):
        model.to_bytes("glb", version="9.5")


@needs_server
def test_a_model_falls_back_to_the_revision_that_holds_its_meshes(tmp_path) -> None:
    """A mesh the coder cannot hold moves the whole file to JT 8.x.

    ``SampleJT_Server.jt`` is a real CAD assembly with open edges, so the
    topological coder of JT 9.x and 10.x refuses it. Writing it through the
    neutral model does not fail: the vertex based representation of JT 8.x has
    no such rule and holds the mesh, so the writer drops to that revision.
    Naming a revision suppresses the fallback and is a clean refusal instead.
    """
    model = ferrojt.open(str(SERVER))

    target = tmp_path / "server.jt"
    model.save(str(target))
    assert banner(str(target)).startswith("Version 8.1")
    again = ferrojt.open(str(target))
    assert again.mesh_count == model.mesh_count
    assert again.triangle_count == model.triangle_count

    with pytest.raises(ValueError, match="not a closed two-manifold"):
        model.to_bytes("jt", version="10.3")


@needs_sample
def test_every_reader_declares_the_frame_of_its_model(tmp_path) -> None:
    """A model states the unit and up axis it was read in.

    JT stores neither in its scene graph — the root partition has no axis
    indicator in the element the format defines — so the reader declares the
    frame the format prescribes, which the samples confirm with
    ``JT_PROP_MEASUREMENT_UNITS:: = "millimeters"``. glTF does declare metres
    and +Y, and that declaration is what makes the writer insert the root
    transform that converts to millimetres and +Z.
    """
    jt_model = ferrojt.open(str(BLOCK_95))
    assert jt_model.unit == "millimeter"
    assert jt_model.up_axis == "+Z"
    assert json.loads(jt_model.to_json())["unit"] == "millimeter"

    glb = tmp_path / "block.glb"
    jt_model.save(str(glb))
    gltf = ferrojt.open(str(glb))
    assert gltf.unit == "meter"
    assert gltf.up_axis == "+Y"

    # Reading a JT file and writing it again needs no conversion at all, and the
    # partition the model carries becomes the root partition of the file rather
    # than hanging under a second one — a root partition holding another
    # partition puts the part one level deeper than a consumer walk reaches, and
    # such a file parses but never renders. So the graph comes back exactly as
    # deep as it went in.
    target = tmp_path / "frame.jt"
    jt_model.save(str(target))
    assert ferrojt.open(str(target)).node_count == jt_model.node_count


@needs_sample
def test_the_layer_keywords_only_apply_to_jt_files(tmp_path) -> None:
    source = ferrojt.open(str(BLOCK_95))
    glb = tmp_path / "block.glb"
    source.save(str(glb))

    with pytest.raises(ValueError, match="only apply to JT"):
        ferrojt.open(str(glb), all_layers=True)
    with pytest.raises(ValueError, match="only apply to JT"):
        ferrojt.read(str(glb), layer_filter="ALL")
    with pytest.raises(ValueError, match="cannot be combined"):
        ferrojt.open(str(BLOCK_95), layer_filter="ALL", all_layers=True)


def test_a_format_without_a_reader_is_refused(tmp_path) -> None:
    usd = tmp_path / "model.usda"
    usd.write_text("#usda 1.0\n", encoding="utf-8")
    with pytest.raises(ValueError, match="cannot be read"):
        ferrojt.open(str(usd))


# ---------------------------------------------------------------------------
# flatten: the whole file as one merged mesh
# ---------------------------------------------------------------------------

#: What flattening a sample produces: vertex slots, triangles and material runs
#: of the merged mesh. The triangle count counts every *placement*, so it is
#: larger than ``triangle_count`` of the scene graph whenever a part of the file
#: is instantiated more than once.
FLATTENED = {
    "example_block_jt8.1.jt": (24, 12, 1),
    "example_block_jt9.5.jt": (24, 12, 1),
    "example_block_jt10.3.jt": (24, 12, 1),
    "opening_protection_plate1_jt8.0.jt": (1084, 1012, 2),
    "opening_protection_plate1_jt9.5.jt": (923, 800, 2),
    # Nine of this file's vertices stop welding together now that the attribute
    # mask of a context-7 face is cut at 30 bits, the way a JT 9.5 file frames it:
    # two of its faces (33 and 35 corners) carry their third mask bit in the
    # *auxiliary* word, and only that cut puts it on a corner that exists, so the
    # face's normal lands where the file meant it (see AGENTS.md). Triangles
    # unchanged; it was 1_145_199 when the mask was cut at 32 bits.
    "SampleJT_Server.jt": (1_145_208, 1_193_657, 592),
}


def flattened_names() -> list[str]:
    return [name for name in FLATTENED if (SAMPLES / name).is_file()]


@needs_sample
@pytest.mark.parametrize("name", flattened_names())
def test_flatten_leaves_one_mesh_and_one_node(name: str) -> None:
    """Every export path of a flattened file sees a single mesh."""
    vertices, triangles, groups = FLATTENED[name]
    whole = ferrojt.open(str(SAMPLES / name))
    model = ferrojt.open(str(SAMPLES / name), flatten=True)

    assert model.mesh_count == 1
    assert model.node_count == 1
    assert model.triangle_count == triangles
    assert whole.triangle_count <= triangles

    merged = model.merged_mesh()
    assert merged.vertex_count == vertices
    assert merged.triangle_count == triangles
    assert merged.index_count == 3 * triangles
    assert merged.group_count == groups
    assert len(merged.groups()) == groups


@needs_sample
def test_flatten_copies_an_instanced_part_once_per_placement() -> None:
    """The plate holds one screw and instantiates it twice; both copies land in
    the merged mesh, which is why it holds more triangles than the graph."""
    whole = ferrojt.open(str(PLATE_95))
    model = ferrojt.open(str(PLATE_95), flatten=True)

    assert whole.mesh_count == 2
    assert whole.node_count == 21
    assert whole.triangle_count == 486
    assert model.mesh_count == 1
    assert model.triangle_count == 800


@needs_sample
def test_read_mesh_and_merged_mesh_hand_out_the_same_arrays() -> None:
    """The raw-buffer entry point and ``Model.merged_mesh`` agree exactly."""
    numpy = pytest.importorskip("numpy")
    direct = ferrojt.read_mesh(str(PLATE_95))
    merged = ferrojt.open(str(PLATE_95)).merged_mesh()

    assert direct.vertex_count == merged.vertex_count
    assert direct.index_count == merged.index_count
    assert direct.group_count == merged.group_count
    for name in ("indices", "vertices", "normals"):
        first = numpy.asarray(direct.array(name))
        second = numpy.asarray(merged.array(name))
        assert first.shape == second.shape
        assert numpy.array_equal(first, second)

    # A model that was already flattened merges to the same geometry.
    again = ferrojt.open(str(PLATE_95), flatten=True).merged_mesh()
    assert numpy.allclose(
        numpy.asarray(again.array("vertices")), numpy.asarray(direct.array("vertices"))
    )


@needs_sample
def test_a_merged_mesh_is_numpy_compatible_and_zero_copy() -> None:
    numpy = pytest.importorskip("numpy")
    mesh = ferrojt.read_mesh(str(PLATE_95))

    vertices = numpy.asarray(mesh.array("vertices"))
    indices = numpy.asarray(mesh.indices)
    normals = numpy.asarray(mesh.normals)

    assert vertices.shape == (mesh.vertex_count, 3)
    assert vertices.dtype == numpy.float32
    assert indices.shape == (mesh.index_count,)
    assert indices.dtype == numpy.int32
    assert normals.shape == (mesh.vertex_count, 3)
    assert mesh.array("indices").format == mesh.indices.format == "i"
    assert mesh.array("vertices").format == "f"
    assert len(mesh.array("vertices")) == mesh.vertex_count

    # Zero copy: NumPy borrows the merged arrays of the buffer.
    assert vertices.flags.owndata is False
    assert numpy.shares_memory(vertices, numpy.asarray(mesh.vertices))
    assert numpy.shares_memory(vertices, numpy.asarray(memoryview(mesh.vertices)))

    # The buffers are read-only, and the geometry is self-consistent.
    with pytest.raises(ValueError):
        numpy.asarray(mesh.vertices).flags.writeable = True
    assert indices.max() < mesh.vertex_count
    lengths = (normals ** 2).sum(axis=1)
    assert 0.0 < lengths.min() and lengths.max() <= 1.0 + 1e-3

    # The bounds of the merge are the bounds of its points.
    assert mesh.bounds is not None
    low, high = mesh.bounds[:3], mesh.bounds[3:]
    assert [round(value, 6) for value in low] == [
        round(value, 6) for value in vertices.min(axis=0)
    ]
    assert [round(value, 6) for value in high] == [
        round(value, 6) for value in vertices.max(axis=0)
    ]


@needs_sample
def test_a_merged_mesh_keeps_the_materials_of_the_file() -> None:
    """The runs of the merge carry the colours of the parts they came from."""
    mesh = ferrojt.read_mesh(str(PLATE_95))
    groups = mesh.groups()

    assert len(groups) == 2
    assert set(groups[0]) == {
        "material",
        "color",
        "metallic",
        "roughness",
        "emissive",
        "vertices",
        "triangles",
    }
    assert sum(group["triangles"] for group in groups) == mesh.triangle_count
    assert sum(group["vertices"] for group in groups) == mesh.vertex_count
    colours = sorted(tuple(group["color"]) for group in groups)
    assert colours == [pytest.approx(colour) for colour in COLOURS["opening_protection_plate1_jt9.5.jt"]]


@needs_sample
def test_flatten_reaches_the_gltf_and_usd_export(tmp_path) -> None:
    model = ferrojt.open(str(PLATE_95), flatten=True)

    document = json.loads(model.to_bytes("gltf").decode("utf-8"))
    assert len(document["meshes"]) == 1
    assert len(document["nodes"]) == 1
    assert len(document["meshes"][0]["primitives"]) == 2
    assert document["accessors"][document["meshes"][0]["primitives"][0]["attributes"]["POSITION"]][
        "count"
    ] < model.vertex_count

    text = model.to_bytes("usd").decode("utf-8")
    assert text.count('def Xform "GEOMETRY_') == 1
    assert text.count("point3f[] points") == 2
    assert text.count('def Material "Material_') == 2
    # The two runs of one mesh bind their material on the primitive.
    assert text.count("rel material:binding = ") == 2

    out = tmp_path / "flat.usda"
    model.save(str(out), "usd")
    assert out.read_text(encoding="utf-8") == text


@needs_sample
def test_a_flattened_file_can_be_written_back_as_jt(tmp_path) -> None:
    jt = ferrojt.JtFile(str(BLOCK_95))
    assert jt.open()

    assert jt.write_gltf(str(tmp_path / "flat.glb"), flatten=True) is True
    assert (tmp_path / "flat.glb").read_bytes()[:4] == b"glTF"

    out = tmp_path / "flat.jt"
    assert jt.write_jt(str(out), flatten=True, version="10.3") is True
    again = ferrojt.open(str(out))
    assert again.mesh_count == 1
    assert again.triangle_count == 12

    # The file still carries the wrapper chain a consumer walks, but only one
    # shape: every mesh of the source ended up inside it.
    written = ferrojt.JtFile(str(out))
    assert written.open()
    assert written.lsg.representation_count == 1


@needs_sample
def test_flatten_combines_with_the_layer_keywords() -> None:
    """No sample marks a filter active, so the default and ``all_layers`` merge
    the same geometry."""
    default = ferrojt.read_mesh(str(PLATE_95))
    every = ferrojt.read_mesh(str(PLATE_95), all_layers=True)
    assert (every.vertex_count, every.triangle_count, every.group_count) == (
        default.vertex_count,
        default.triangle_count,
        default.group_count,
    )
    assert ferrojt.open(str(PLATE_95), flatten=True, all_layers=True).triangle_count == (
        default.triangle_count
    )

    with pytest.raises(ValueError, match="cannot be combined"):
        ferrojt.read_mesh(str(PLATE_95), layer_filter="ALL", all_layers=True)
