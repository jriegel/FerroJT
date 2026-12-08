"""Type stubs for the compiled FerroJT extension module."""

from __future__ import annotations

from collections.abc import Iterator

__version__: str


class Model:
    """A loaded scene: nodes, meshes, materials and their data."""

    @property
    def node_count(self) -> int: ...
    @property
    def mesh_count(self) -> int: ...
    @property
    def material_count(self) -> int: ...
    @property
    def vertex_count(self) -> int: ...
    @property
    def triangle_count(self) -> int: ...
    @property
    def unit(self) -> str | None: ...
    @property
    def up_axis(self) -> str | None: ...

    def node_names(self) -> list[str]: ...
    def to_bytes(
        self,
        format: str,
        *,
        version: str | None = ...,
        flatten: bool = ...,
    ) -> bytes: ...
    def save(
        self,
        path: str,
        format: str | None = None,
        *,
        version: str | None = ...,
        flatten: bool = ...,
    ) -> None: ...
    def to_json(self) -> str: ...
    def merged_mesh(self) -> MeshBuffer:
        """The whole scene as one merged :class:`MeshBuffer`.

        Every node transform is baked into the coordinates and an instanced
        part appears once per placement, so the result is a single triangle
        soup that shows the same picture as the scene graph.
        """


def open(
    path: str,
    *,
    layer_filter: str | None = ...,
    all_layers: bool = ...,
    flatten: bool = ...,
) -> Model:
    """Read a CAD file into a :class:`Model`.

    The container is taken from the extension of *path*: ``.jt`` reads a JT
    package, ``.gltf`` and ``.glb`` a glTF 2.0 asset.

    *layer_filter* selects one of the named layer filters the file declares.
    Leaving it out applies the filter the file marks as active, which drops the
    meshes of every part that is not on one of its layers. *all_layers* keeps
    every part and ignores the filters of the file. Both keywords only apply to
    JT files.

    *flatten* collapses what was read into a single mesh: the transforms of the
    scene graph are baked into the coordinates and an instantiated part is
    copied once per placement, so every later export writes one big mesh.
    """


def read_mesh(
    path: str,
    *,
    layer_filter: str | None = ...,
    all_layers: bool = ...,
) -> MeshBuffer:
    """Read a CAD file and return its single merged mesh as raw buffers.

    This is the flattened form of :func:`open` without the scene graph: the
    vertex, normal and index arrays of the merge, which ``numpy.asarray`` wraps
    without a copy. The level of detail and layer selection is the default one —
    the finest tier and the active layer filter — unless *layer_filter* or
    *all_layers* say otherwise.
    """


def detect_format(path: str) -> str: ...


class JtFile:
    """Object representing an open JT file.

    Constructed with a path; nothing is read until :meth:`open` is called.
    """

    def __init__(self, file_name: str) -> None: ...

    #: The path of the JT file, the name the original C++ extension uses.
    FileName: str
    #: Snake case alias of :attr:`FileName`.
    file_name: str

    @property
    def is_open(self) -> bool: ...

    def open(self) -> bool: ...
    @property
    def lsg(self) -> JtLsg | None: ...
    def root(self) -> JtNode | None: ...
    def meshes(self) -> list[JtMesh]: ...
    def json(self) -> str: ...
    def toc(self) -> str: ...
    def writeGlTf(
        self,
        path: str,
        *,
        layer_filter: str | None = ...,
        all_layers: bool = ...,
        flatten: bool = ...,
    ) -> bool: ...
    def write_gltf(
        self,
        path: str,
        *,
        layer_filter: str | None = ...,
        all_layers: bool = ...,
        flatten: bool = ...,
    ) -> bool: ...
    def write_jt(
        self,
        path: str,
        *,
        layer_filter: str | None = ...,
        all_layers: bool = ...,
        all_lods: bool = ...,
        compress: bool = ...,
        version: str | None = ...,
        flatten: bool = ...,
    ) -> bool: ...
    def jt2jt(
        self,
        path: str | None = ...,
        *,
        layer_filter: str | None = ...,
        all_layers: bool = ...,
        all_lods: bool = ...,
        compress: bool = ...,
        version: str | None = ...,
        keep_data_segments: bool = ...,
    ) -> bool: ...
    def model(
        self,
        *,
        layer_filter: str | None = ...,
        all_layers: bool = ...,
        flatten: bool = ...,
    ) -> Model: ...
    def layer_filters(self) -> list[str]: ...
    def active_layer_filter(self) -> str | None: ...
    def default_layer_filter(self, *, preferred: list[str] | None = ...) -> str | None: ...


class JtLsg:
    """The logical scene graph of one open JT file.

    The parsed file lives here, so every :class:`JtNode`, :class:`JtMesh` and
    :class:`JtArray` of the file keeps this object alive: a handle stays valid
    on its own, and the arrays of a :class:`JtMesh` can be handed to NumPy
    without a copy.
    """

    @property
    def path(self) -> str: ...
    @property
    def node_count(self) -> int: ...
    @property
    def representation_count(self) -> int: ...

    def root(self) -> JtNode | None: ...
    def nodes(self) -> list[JtNode]: ...
    def meshes(self) -> list[JtMesh]: ...
    def mesh(self, id: int) -> JtMesh: ...


class JtNode:
    """One node of the logical scene graph.

    A handle is a position in the graph of its file, so it stays valid as long
    as the file object it came from is open, and two handles pointing at the
    same node compare equal. Iterating a node or indexing it yields its direct
    children; a child reference that does not resolve to a node is ``None``.
    """

    @property
    def class_name(self) -> str: ...
    @property
    def id(self) -> int | None: ...
    @property
    def position(self) -> int: ...
    @property
    def name(self) -> str: ...
    @property
    def version(self) -> int: ...
    @property
    def flags(self) -> int: ...
    @property
    def is_tri_strip_set(self) -> bool: ...
    @property
    def is_instance(self) -> bool: ...
    @property
    def mesh_ids(self) -> list[int]: ...
    @property
    def layers(self) -> list[int]: ...
    @property
    def attribute_names(self) -> list[str]: ...
    @property
    def matrix(self) -> list[float] | None: ...
    @property
    def transform(self) -> dict[str, object] | None: ...
    @property
    def translation(self) -> tuple[float, float, float] | None: ...
    @property
    def rotation(self) -> tuple[float, float, float, float] | None: ...
    @property
    def scale(self) -> tuple[float, float, float] | None: ...
    @property
    def bounds(self) -> tuple[float, ...] | None: ...
    @property
    def area(self) -> float | None: ...
    @property
    def lod_limits(self) -> list[float] | None: ...
    @property
    def lod_signal(self) -> float | None: ...
    @property
    def lod_center(self) -> tuple[float, float, float] | None: ...
    @property
    def up_axis(self) -> int | None: ...
    @property
    def partition_file_name(self) -> str | None: ...

    def child_count(self) -> int: ...
    def children(self) -> list[JtNode]: ...
    def unresolved_children(self) -> int: ...
    def instance_target(self) -> JtNode | None: ...
    def descendants(self) -> list[JtNode]: ...
    def subtree_mesh_ids(self) -> list[int]: ...
    def meshes(self) -> list[JtMesh]: ...
    def subtree_meshes(self) -> list[JtMesh]: ...
    def properties(self) -> dict[str, str]: ...
    def material(self) -> dict[str, object] | None: ...
    def late_loads(self) -> list[tuple[int, str, int, str, int]]: ...

    def __len__(self) -> int: ...
    def __getitem__(self, index: int) -> JtNode | None: ...
    def __iter__(self) -> Iterator[JtNode | None]: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...


class JtMesh:
    """One representation of a JT file: the geometry a shape node late-loads.

    The id is the position of the representation in the file, so every handle
    for the same representation has the same id and the geometry of an
    instantiated part is loaded exactly once.
    """

    @property
    def id(self) -> int: ...
    @property
    def name(self) -> str: ...
    @property
    def element_class(self) -> str | None: ...
    @property
    def segment(self) -> str | None: ...
    @property
    def segment_type(self) -> int | None: ...
    @property
    def segment_type_name(self) -> str | None: ...
    @property
    def index_count(self) -> int: ...
    @property
    def vertex_count(self) -> int: ...
    @property
    def normal_count(self) -> int: ...
    @property
    def triangle_count(self) -> int: ...
    @property
    def is_empty(self) -> bool: ...
    @property
    def normal_binding(self) -> int | None: ...
    @property
    def array_names(self) -> list[str]: ...

    def array(self, name: str) -> JtArray: ...
    def arrays(self) -> dict[str, JtArray]: ...

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...


class JtArray:
    """One array of a representation, exposed through the buffer protocol.

    ``memoryview`` and ``numpy.asarray`` wrap it **without a copy**: the view
    points straight at the decoded buffers of the file and keeps this object
    alive, which in turn keeps the file alive. The view is read-only, because
    the arrays of a JT file are what the file says they are.
    """

    @property
    def name(self) -> str: ...
    @property
    def mesh_id(self) -> int: ...
    @property
    def ndim(self) -> int: ...
    @property
    def shape(self) -> list[int]: ...
    @property
    def itemsize(self) -> int: ...
    @property
    def format(self) -> str: ...

    def __len__(self) -> int:
        """Number of rows: indices for the index channel, points for the others."""


class MeshBuffer:
    """The single mesh a whole file merges into, as raw arrays.

    Built by :func:`read_mesh`, :meth:`Model.merged_mesh` or any ``flatten=True``
    export. The transforms of the scene graph are already baked into the
    coordinates, so an instantiated part sits at each of its placements. The
    channels are handed out as :class:`MeshArray` objects, which ``numpy`` wraps
    without a copy.
    """

    @property
    def vertex_count(self) -> int: ...
    @property
    def index_count(self) -> int: ...
    @property
    def triangle_count(self) -> int: ...
    @property
    def has_normals(self) -> bool: ...
    @property
    def group_count(self) -> int: ...
    @property
    def material_names(self) -> list[str | None]: ...
    @property
    def bounds(self) -> tuple[float, ...] | None: ...
    @property
    def vertices(self) -> MeshArray:
        """``(n, 3)`` ``float32`` world-space positions."""

    @property
    def normals(self) -> MeshArray:
        """``(n, 3)`` ``float32`` unit normals; empty when the file had none."""

    @property
    def indices(self) -> MeshArray:
        """``(m,)`` ``int32`` triangle corners, three per triangle."""

    def groups(self) -> list[dict[str, object]]:
        """The material runs of the merge, in order.

        Each dict carries ``"material"`` (a name or ``None``), ``"color"``
        (an RGBA tuple), ``"metallic"``, ``"roughness"``, ``"emissive"`` (an
        RGB tuple), ``"vertices"`` and ``"triangles"``. Consecutive placements
        that share a colour are one run, and the runs add up to the whole mesh.
        """

    def array(self, name: str) -> MeshArray:
        """One channel: ``"indices"``, ``"vertices"`` or ``"normals"``."""

    def arrays(self) -> dict[str, MeshArray]:
        """All three channels, keyed by name."""


class MeshArray:
    """One channel of a merged mesh, exposed through the buffer protocol.

    ``memoryview`` and ``numpy.asarray`` wrap it **without a copy**: the view
    points straight at the merged arrays and keeps the :class:`MeshBuffer` that
    owns them alive. The view is read-only.
    """

    @property
    def name(self) -> str: ...
    @property
    def ndim(self) -> int: ...
    @property
    def shape(self) -> list[int]: ...
    @property
    def itemsize(self) -> int: ...
    @property
    def format(self) -> str: ...

    def __len__(self) -> int:
        """Number of rows: indices for the index channel, points for the others."""


class MeshData:
    """A triangle mesh to put into a JT file.

    ``vertices`` is a flat list of triples and ``indices`` a flat list of
    triangle corners. Without ``normals`` the normal of each face is computed.
    """

    def __init__(
        self,
        vertices: list[float] = ...,
        indices: list[int] = ...,
        normals: list[float] | None = ...,
    ) -> None: ...

    @property
    def vertices(self) -> list[float]: ...
    @property
    def normals(self) -> list[float]: ...
    @property
    def indices(self) -> list[int]: ...
    @property
    def vertex_count(self) -> int: ...
    @property
    def triangle_count(self) -> int: ...
    @property
    def bounds(self) -> tuple[float, ...] | None: ...

    def validate(self) -> None: ...


class MaterialData:
    """The shading of a node, written as a JT material attribute."""

    def __init__(
        self,
        ambient: list[float] | None = ...,
        diffuse: list[float] | None = ...,
        specular: list[float] | None = ...,
        emission: list[float] | None = ...,
        shininess: float | None = ...,
        reflectivity: float | None = ...,
    ) -> None: ...

    @property
    def ambient(self) -> list[float]: ...
    @ambient.setter
    def ambient(self, value: list[float]) -> None: ...
    @property
    def diffuse(self) -> list[float]: ...
    @diffuse.setter
    def diffuse(self, value: list[float]) -> None: ...
    @property
    def specular(self) -> list[float]: ...
    @specular.setter
    def specular(self, value: list[float]) -> None: ...
    @property
    def emission(self) -> list[float]: ...
    @emission.setter
    def emission(self, value: list[float]) -> None: ...
    @property
    def shininess(self) -> float: ...
    @shininess.setter
    def shininess(self, value: float) -> None: ...
    @property
    def reflectivity(self) -> float: ...
    @reflectivity.setter
    def reflectivity(self, value: float) -> None: ...


class NodeHandle:
    """A node of a graph under construction.

    A handle is a token: it names one node of one :class:`JtBuilder`, and every
    operation on it goes back through that builder. A handle from another
    builder is rejected.
    """

    @property
    def index(self) -> int: ...
    @property
    def class_name(self) -> str | None: ...
    @property
    def name(self) -> str | None: ...

    def children(self) -> list[NodeHandle]: ...
    def instance_target(self) -> NodeHandle | None: ...

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...


class MeshHandle:
    """A mesh of a graph under construction."""

    @property
    def index(self) -> int: ...
    @property
    def vertex_count(self) -> int: ...
    @property
    def triangle_count(self) -> int: ...

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...


class JtBuilder:
    """A new JT file: an empty scene graph that can be filled and written.

    The graph starts as a root ``Partition``; add nodes with :meth:`add_node`,
    shapes with :meth:`add_shape`, and share a subtree with
    :meth:`instance_of`. :meth:`save` writes the file at the revision of
    :attr:`version`, which is JT 10.3 until it is changed, and names the root
    partition after the path unless :meth:`set_file_name` said otherwise.
    """

    def __init__(self) -> None: ...

    @property
    def node_count(self) -> int: ...
    @property
    def mesh_count(self) -> int: ...
    @property
    def compress(self) -> bool: ...
    @compress.setter
    def compress(self, value: bool) -> None: ...
    @property
    def file_name(self) -> str | None:
        """The name the root partition of the file carries.

        ``None`` while none was set, in which case :meth:`save` takes the name
        of the path it writes to and :meth:`to_bytes` falls back to
        ``"model.jt"``. A consumer that builds its own scene graph keys the root
        node on that name and refuses a file whose partition is unnamed.
        """
    def version(self) -> str:
        """The JT revision the file is written at, as ``"major.minor"``."""
    @version.setter
    def version(self, value: str) -> None: ...
    def set_version(self, value: str) -> None:
        """Write the file at revision `value`: ``"8.0"``, ``"8.1"``, ``"9.5"``
        or ``"10.3"``, or a bare major for the default minor of that revision.

        A mesh of a 9.x or 10.x file has to be a closed two-manifold, since
        that is the only thing the topologically compressed coder accepts; a
        mesh that is not can still be written as 8.x.
        """

    def set_file_name(self, value: str) -> None:
        """Name the root partition of the file `value`, e.g. ``"assembly.jt"``.

        An empty string clears the name again and lets the writer fall back.
        """

    def root(self) -> NodeHandle: ...
    def add_node(
        self, parent: NodeHandle, class_name: str, name: str | None = ...
    ) -> NodeHandle:
        """Add a node of `class_name` under `parent`.

        `class_name` is a JT class name: ``Partition``, ``Part``, ``MetaData``,
        ``Group``, ``Shape``, ``Instance`` or ``RangeLOD``. A ``Shape`` or
        ``Instance`` node cannot have children.
        """
    def add_detached_node(
        self, class_name: str, name: str | None = ...
    ) -> NodeHandle:
        """Add a node that no parent refers to.

        Such a node only reaches the file through :meth:`instance_of`, which is
        how a JT file shares a subtree: an instance names its target instead of
        holding it as a child, so the target must not hang under the root as
        well.
        """
    def add_shape(
        self, parent: NodeHandle, mesh: MeshData, *, name: str | None = ...
    ) -> NodeHandle: ...
    def instance_of(self, parent: NodeHandle, target: NodeHandle) -> NodeHandle: ...
    def add_mesh(self, mesh: MeshData) -> MeshHandle: ...
    def set_mesh(self, node: NodeHandle, mesh: MeshHandle) -> None: ...
    def set_transform(self, node: NodeHandle, matrix: list[float]) -> None:
        """Set the transform matrix, column major, 16 values.

        Element (row, column) is at index ``4 * column + row`` and the
        translation is the last column, which is how JT stores a matrix.
        """
    def set_translation(self, node: NodeHandle, translation: list[float]) -> None: ...
    def set_placement(
        self,
        node: NodeHandle,
        translation: list[float],
        rotation: list[float],
        scale: list[float],
    ) -> None:
        """Set a translation, a rotation quaternion ``(x, y, z, w)`` and a scale."""
    def set_material(self, node: NodeHandle, material: MaterialData) -> None: ...
    def set_name(self, node: NodeHandle, name: str) -> None: ...
    def children(self, node: NodeHandle) -> list[NodeHandle]: ...
    def class_of(self, node: NodeHandle) -> str | None: ...
    def name(self, node: NodeHandle) -> str | None: ...
    def instance_target(self, node: NodeHandle) -> NodeHandle | None: ...
    def to_bytes(self) -> bytes: ...
    def save(self, path: str) -> None: ...

