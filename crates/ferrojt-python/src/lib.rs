//! Python bindings for FerroJT.
//!
//! The compiled extension module is named `_ferrojt`; the pure Python package
//! `ferrojt` re-exports it and adds the ergonomic helpers.
//!
//! [`JtFile`] mirrors the C++ `PyOpenJt` extension: a file object that is
//! constructed with a path, opened explicitly, and then asked for a JSON dump or
//! a glTF file. [`Model`] is the FerroJT side of the same thing and is what the
//! exporters consume.

use std::path::{Path, PathBuf};

use pyo3::exceptions::{PyNotImplementedError, PyOSError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;

mod array;
mod build;
mod lsg;
mod mesh;

use build::Builder;
use lsg::Lsg;
use mesh::{MeshArray, MeshBuffer};

/// Convert a FerroJT error into a Python exception.
///
/// A refusal of the caller's request — a format that cannot be written, a
/// revision that does not exist, a mesh the coder cannot hold — is a
/// `ValueError`, because that is what the caller can act on. Only a file that
/// is broken on disk stays a `RuntimeError`.
pub(crate) fn py_err(err: ferrojt::Error) -> PyErr {
    match err {
        ferrojt::Error::NotImplemented(what) => PyNotImplementedError::new_err(what),
        ferrojt::Error::Io(io) => PyOSError::new_err(io.to_string()),
        ferrojt::Error::Invalid { offset, message } => {
            PyValueError::new_err(format!("{message} at offset {offset}"))
        }
        ferrojt::Error::UnsupportedFormat(what) => {
            PyValueError::new_err(format!("format {what:?} is not supported"))
        }
        ferrojt::Error::Unsupported(what) => PyValueError::new_err(what),
        other => PyRuntimeError::new_err(other.to_string()),
    }
}

/// Open a CAD file and return a [`Model`].
///
/// The container is taken from the extension of `path`: `.jt` reads a JT
/// package, `.gltf` and `.glb` a glTF 2.0 asset. The layer keywords only apply
/// to JT, where `layer_filter` selects one of the named layer filters the file
/// declares and leaving it out applies the filter the file marks as active;
/// `all_layers` exports every part and ignores the filters of the file.
///
/// `flatten` merges every mesh of the file into one: the transforms of the
/// scene graph are baked into the vertex coordinates and an instantiated part
/// is repeated once per placement, so the result is a single mesh with one
/// material group per colour. See [`Model::merged_mesh`] for the raw arrays.
#[pyfunction]
#[pyo3(signature = (path, *, layer_filter = None, all_layers = false, flatten = false))]
fn open(
    path: &str,
    layer_filter: Option<&str>,
    all_layers: bool,
    flatten: bool,
) -> PyResult<Model> {
    let format = ferrojt::Format::detect(path);
    if !format.is_readable() {
        return Err(PyValueError::new_err(format!(
            "{format} files cannot be read by ferrojt"
        )));
    }
    let inner = if format != ferrojt::Format::Jt {
        if layer_filter.is_some() || all_layers {
            return Err(PyValueError::new_err(
                "layer_filter and all_layers only apply to JT files",
            ));
        }
        ferrojt::open_format(format, path).map_err(py_err)?
    } else {
        // A transfer needs only the representations the default layer filter
        // and the finest LOD tier draw, so parse the file lazily and let
        // `build_model_prepared` pull in exactly the segments the walk below
        // reaches.
        let mut file = ferrojt::jt::JtFile::open_lazy(path).map_err(py_err)?;
        build_model_prepared(&mut file, layer_filter, all_layers)?
    };
    Ok(Model {
        inner: if flatten { inner.flattened() } else { inner },
    })
}

/// Open a CAD file and return its geometry as one merged mesh of raw arrays.
///
/// The whole file becomes a single mesh: every placement of every shape is
/// baked into the coordinates, so an instanced part appears once per
/// placement. The arrays are handed to NumPy without a copy, which is what
/// makes a merged server assembly usable straight from Python:
///
/// ```python
/// import ferrojt, numpy
///
/// mesh = ferrojt.read_mesh("gear.jt")
/// numpy.asarray(mesh.vertices)   # (n, 3) float32 in world space
/// numpy.asarray(mesh.indices)    # (m,) int32, three per triangle
/// ```
///
/// The layer keywords follow [`open`].
#[pyfunction]
#[pyo3(signature = (path, *, layer_filter = None, all_layers = false))]
fn read_mesh(path: &str, layer_filter: Option<&str>, all_layers: bool) -> PyResult<MeshBuffer> {
    let model = open(path, layer_filter, all_layers, false)?;
    Ok(MeshBuffer::new(
        model.inner.flatten(),
        &model.inner.materials,
    ))
}

/// Return the container format detected for `path`.
#[pyfunction]
fn detect_format(path: &str) -> PyResult<String> {
    Ok(ferrojt::Format::detect(path).to_string())
}

/// The JT revision `text` names, or `None` for "whatever holds the model".
///
/// `None` is a distinct answer from an unparseable text: a caller has to tell
/// "pick the best revision" from "the caller named a revision that does not
/// exist", and pyo3 cannot express that tri-state in one keyword.
fn jt_version(text: Option<&str>) -> PyResult<Option<ferrojt::jt::JtVersion>> {
    match text {
        None => Ok(None),
        Some(text) => text
            .parse::<ferrojt::jt::JtVersion>()
            .map(Some)
            .map_err(py_err),
    }
}

/// The model to export: itself, or the merged single mesh `flatten` asked for.
///
/// The merged model is owned by the caller for the length of the call, so this
/// only picks which of the two to hand to the writers — nothing is copied.
fn model_or<'a>(
    model: &'a ferrojt::Model,
    merged: Option<&'a ferrojt::Model>,
) -> &'a ferrojt::Model {
    merged.unwrap_or(model)
}

/// Serialize `model` to `format`, honouring the JT revision `version`.
///
/// JT cannot go through [`ferrojt::export::to_format`] for a requested revision:
/// that entry point has no version to write at and always lets the writer pick.
fn jt_bytes(
    format: ferrojt::Format,
    model: &ferrojt::Model,
    version: Option<&str>,
) -> PyResult<Vec<u8>> {
    if format == ferrojt::Format::Jt {
        return ferrojt::jt::model_to_bytes(model, jt_version(version)?).map_err(py_err);
    }
    if version.is_some() {
        return Err(PyValueError::new_err(
            "version only applies to the JT format",
        ));
    }
    ferrojt::export::to_format(format, model).map_err(py_err)
}

/// A loaded scene.
#[pyclass(name = "Model")]
pub struct Model {
    inner: ferrojt::Model,
}

#[pymethods]
impl Model {
    /// Number of scene graph nodes.
    #[getter]
    fn node_count(&self) -> usize {
        self.inner.nodes.len()
    }

    /// Number of meshes.
    #[getter]
    fn mesh_count(&self) -> usize {
        self.inner.meshes.len()
    }

    /// Number of materials.
    #[getter]
    fn material_count(&self) -> usize {
        self.inner.materials.len()
    }

    /// Total vertices across all primitives.
    #[getter]
    fn vertex_count(&self) -> usize {
        self.inner.vertex_count()
    }

    /// Total triangles across all primitives.
    #[getter]
    fn triangle_count(&self) -> usize {
        self.inner.triangle_count()
    }

    /// Node names, in scene order.
    fn node_names(&self) -> Vec<String> {
        self.inner
            .nodes
            .iter()
            .map(|n| n.name.clone().unwrap_or_default())
            .collect()
    }

    /// The unit the model is declared in, e.g. `"millimeter"` for a JT file or
    /// `"meter"` for a glTF one. `None` when the source declares nothing.
    #[getter]
    fn unit(&self) -> Option<&str> {
        self.inner.unit.as_deref()
    }

    /// The up axis the model is declared with, e.g. `"+Z"` for a JT file or
    /// `"+Y"` for a glTF one. `None` when the source declares nothing.
    #[getter]
    fn up_axis(&self) -> Option<&str> {
        self.inner.up_axis.as_deref()
    }

    /// Serialize the model to `format` (`"jt"`, `"gltf"`, `"glb"` or `"usd"`)
    /// and return the bytes.
    ///
    /// `version` picks the JT revision to write at: `"8.0"`, `"8.1"`, `"9.5"`
    /// or `"10.3"`, where a bare major fills in the minor that revision
    /// implies. Leaving it out writes JT 10.3 unless a mesh of the model is not
    /// a closed two-manifold, in which case the file falls back to JT 8.1 — the
    /// only revision that can hold such a shape. Naming a revision suppresses
    /// that fallback and raises `ValueError` instead.
    ///
    /// `flatten` exports the model as its single merged mesh instead of its
    /// scene graph; see [`Model::merged_mesh`] for what that means and note
    /// that a JT shape node carries exactly one material, so a flattened JT
    /// file keeps the colour of the first material group only.
    #[pyo3(signature = (format, *, version = None, flatten = false))]
    fn to_bytes(
        &self,
        format: &str,
        version: Option<&str>,
        flatten: bool,
    ) -> PyResult<Py<PyBytes>> {
        let format = format.parse::<ferrojt::Format>().map_err(py_err)?;
        let merged = flatten.then(|| self.inner.flattened());
        let bytes = jt_bytes(format, model_or(&self.inner, merged.as_ref()), version)?;
        Python::attach(|py| Ok(PyBytes::new(py, &bytes).unbind()))
    }

    /// Serialize the model to `format` and write it to `path`.
    ///
    /// When `format` is omitted it is taken from the extension of `path`.
    /// `version` is the JT revision to write at, see [`Model::to_bytes`];
    /// `flatten` writes the single merged mesh of the model, see
    /// [`Model::merged_mesh`].
    ///
    /// A JT file names its root partition after `path`; a consumer that builds
    /// its own scene graph keys the root node on that name, so it is not
    /// decoration. [`Model::to_bytes`] cannot know a destination and names the
    /// root after the file the model was read from instead.
    #[pyo3(signature = (path, format = None, *, version = None, flatten = false))]
    fn save(
        &self,
        path: &str,
        format: Option<&str>,
        version: Option<&str>,
        flatten: bool,
    ) -> PyResult<()> {
        let format = match format {
            Some(f) => f.parse::<ferrojt::Format>().map_err(py_err)?,
            None => ferrojt::Format::detect(path),
        };
        if version.is_some() && format != ferrojt::Format::Jt {
            return Err(PyValueError::new_err(
                "version only applies to the JT format",
            ));
        }
        let merged = flatten.then(|| self.inner.flattened());
        let model = model_or(&self.inner, merged.as_ref());
        if format == ferrojt::Format::Jt {
            return ferrojt::jt::model_to_file(model, Path::new(path), jt_version(version)?)
                .map_err(py_err);
        }
        let bytes = ferrojt::export::to_format(format, model).map_err(py_err)?;
        std::fs::write(path, bytes)
            .map_err(ferrojt::Error::from)
            .map_err(py_err)
    }

    /// The whole model as one merged mesh of raw arrays.
    ///
    /// Every mesh of the model is copied into one coordinate array with the
    /// transforms of the scene graph already applied, so a part the file
    /// instantiates twice appears twice. The colours survive as one material
    /// group per run of the merge. The arrays are the very buffers of the
    /// result: `numpy.asarray` wraps them without a copy and keeps them alive.
    fn merged_mesh(&self) -> MeshBuffer {
        MeshBuffer::new(self.inner.flatten(), &self.inner.materials)
    }

    /// A JSON summary of the model, useful for debugging.
    fn to_json(&self) -> PyResult<String> {
        serde_json_summary(&self.inner).map_err(py_err)
    }

    fn __repr__(&self) -> String {
        format!(
            "Model(nodes={}, meshes={}, materials={}, vertices={}, triangles={})",
            self.node_count(),
            self.mesh_count(),
            self.material_count(),
            self.vertex_count(),
            self.triangle_count()
        )
    }
}

/// JSON summary helper kept out of `#[pymethods]` so serde stays a Rust-only detail.
fn serde_json_summary(model: &ferrojt::Model) -> ferrojt::Result<String> {
    let summary = serde_json::json!({
        "nodes": model.nodes.len(),
        "meshes": model.meshes.len(),
        "materials": model.materials.len(),
        "unit": model.unit,
        "up_axis": model.up_axis,
        "source": model.source,
    });
    Ok(serde_json::to_string_pretty(&summary)?)
}

/// Object representing an open JT file.
///
/// The object is created with a path and nothing is read until [`JtFile::open`]
/// is called, which mirrors the C++ `PyOpenJt.JtFile` class:
///
/// ```python
/// import ferrojt
///
/// jt = ferrojt.JtFile("gear.jt")
/// if jt.open():
///     print(jt.json())
///     jt.writeGlTf("gear")
/// ```
///
/// Once it is open, [`JtFile::lsg`] hands out the logical scene graph of the
/// file as a `JtLsg`, and `root()` walks it — see [`lsg::Lsg`], [`lsg::JtNode`],
/// [`lsg::JtMesh`] and [`lsg::JtArray`].
#[pyclass(name = "JtFile")]
pub struct JtFile {
    file_name: String,
    /// The parsed file, kept alive inside the [`Lsg`] object every node handle
    /// refers to, so that opening a file never copies its geometry.
    lsg: Option<Py<Lsg>>,
}

#[pymethods]
impl JtFile {
    /// Create a file object for `file_name`; nothing is read yet.
    #[new]
    fn new(file_name: String) -> Self {
        JtFile {
            file_name,
            lsg: None,
        }
    }

    /// The path of the JT file, the attribute name the C++ extension uses.
    #[getter]
    #[pyo3(name = "FileName")]
    fn file_name(&self) -> &str {
        &self.file_name
    }

    #[setter]
    #[pyo3(name = "FileName")]
    fn set_file_name(&mut self, value: String) {
        self.file_name = value;
    }

    /// Snake case alias of the `FileName` attribute.
    #[getter]
    #[pyo3(name = "file_name")]
    fn file_name_snake(&self) -> &str {
        &self.file_name
    }

    #[setter]
    #[pyo3(name = "file_name")]
    fn set_file_name_snake(&mut self, value: String) {
        self.file_name = value;
    }

    /// Read the header, the TOC and the logical scene graph.
    ///
    /// Returns `True` on success and `False` when the file cannot be read,
    /// exactly like the C++ extension does.
    fn open(&mut self, py: Python<'_>) -> PyResult<bool> {
        let name = self.file_name.clone();
        let loaded = py.detach(|| ferrojt::jt::JtFile::open(&name).ok());
        self.lsg = match loaded {
            Some(file) => Some(Py::new(py, Lsg::new(file))?),
            None => None,
        };
        Ok(self.lsg.is_some())
    }

    /// `True` once the file has been read successfully.
    #[getter]
    fn is_open(&self) -> bool {
        self.lsg.is_some()
    }

    /// The logical scene graph of the file as a `JtLsg`, or `None` while the
    /// file is closed.
    ///
    /// Every `JtNode`, `JtMesh` and `JtArray` of the file keeps this object
    /// alive, so a handle stays valid on its own and the arrays of a `JtMesh`
    /// can be handed to NumPy without a copy.
    #[getter]
    fn lsg(&self, py: Python<'_>) -> Option<Py<Lsg>> {
        self.lsg.as_ref().map(|graph| graph.clone_ref(py))
    }

    /// The root node of the logical scene graph, `None` while the file is
    /// closed or when it has no LSG segment.
    ///
    /// Shorthand for `file.lsg.root()`.
    fn root(&self, py: Python<'_>) -> PyResult<Option<Py<lsg::JtNode>>> {
        match self.lsg.as_ref() {
            Some(graph) => Lsg::root(graph.clone_ref(py), py),
            None => Ok(None),
        }
    }

    /// Every representation of the file as a `JtMesh`, ordered by id.
    ///
    /// Shorthand for `file.lsg.meshes()`; empty while the file is closed.
    fn meshes(&self, py: Python<'_>) -> PyResult<Vec<Py<lsg::JtMesh>>> {
        match self.lsg.as_ref() {
            Some(graph) => Lsg::meshes(graph.clone_ref(py), py),
            None => Ok(Vec::new()),
        }
    }

    /// The whole file as a JSON string, in the layout the JT tooling uses.
    ///
    /// Returns the empty string while the file is closed.
    fn json(&self, py: Python<'_>) -> PyResult<String> {
        let Some(file) = self.parsed() else {
            return Ok(String::new());
        };
        let text = py
            .detach(|| ferrojt::jt::dump(file, ferrojt::jt::DUMP_ALL, 1))
            .map_err(py_err)?;
        Ok(text)
    }

    /// The header and TOC table as a JSON string. Returns the empty string
    /// while the file is closed.
    fn toc(&self, py: Python<'_>) -> PyResult<String> {
        let Some(file) = self.parsed() else {
            return Ok(String::new());
        };
        let text = py
            .detach(|| ferrojt::jt::dump(file, ferrojt::jt::DUMP_TOC, 1))
            .map_err(py_err)?;
        Ok(text)
    }

    /// Write the file as glTF and return `True`, or return `False` while the
    /// file is closed.
    ///
    /// Like the C++ extension, `path` is a name without an extension: `.gltf`
    /// is appended unless the name already ends in `.gltf` or `.glb`.
    ///
    /// `layer_filter` and `all_layers` follow [`JtFile::model`]; `flatten`
    /// writes the single merged mesh of the file instead of its scene graph,
    /// so the colours of the file become one material group each.
    #[pyo3(name = "writeGlTf", signature = (path, *, layer_filter = None, all_layers = false,
                                           flatten = false))]
    fn write_gl_tf(
        &self,
        py: Python<'_>,
        path: &str,
        layer_filter: Option<&str>,
        all_layers: bool,
        flatten: bool,
    ) -> PyResult<bool> {
        let Some(file) = self.parsed() else {
            return Ok(false);
        };
        let target = gltf_target(path);
        let inner = build_model(file, layer_filter, all_layers)?;
        let merged = flatten.then(|| inner.flattened());
        let model = model_or(&inner, merged.as_ref());
        let format = ferrojt::Format::detect(&target);
        py.detach(|| ferrojt::export::write_to_file(format, model, &target))
            .map_err(py_err)?;
        Ok(true)
    }

    /// Snake case alias of [`JtFile::write_gl_tf`].
    #[pyo3(name = "write_gltf", signature = (path, *, layer_filter = None, all_layers = false,
                                            flatten = false))]
    fn write_gltf(
        &self,
        py: Python<'_>,
        path: &str,
        layer_filter: Option<&str>,
        all_layers: bool,
        flatten: bool,
    ) -> PyResult<bool> {
        self.write_gl_tf(py, path, layer_filter, all_layers, flatten)
    }

    /// Write the file back out as JT and return `True`, or `False` while the
    /// file is closed.
    ///
    /// Only the finest tier of a range LOD is kept unless `all_lods` is set, and
    /// the layer filters of the file are applied unless `all_layers` is set —
    /// the same selection [`JtFile::model`] makes. The scene graph is DEFLATE
    /// compressed unless `compress` is turned off; a strict consumer refuses a
    /// scene graph stored raw, so leaving it on is what makes the file readable.
    ///
    /// `version` asks for another JT revision, `"8.0"`, `"8.1"`, `"9.5"` or
    /// `"10.3"`; leaving it out keeps the revision of the source file, which is
    /// what makes the rewrite lossless. Only revisions of the same representation
    /// family can be exchanged — JT 8.x stores its triangles in the vertex based
    /// representation and JT 9.x/10.x in the topologically compressed one — and a
    /// revision change re-encodes every shape, which a mesh that is not a closed
    /// two-manifold does not survive. Such a rewrite raises `ValueError` rather
    /// than writing a file whose shapes come back empty.
    ///
    /// `flatten` writes the file as its single merged mesh instead of rewriting
    /// it. That is a different writer: the result is built from the merged model,
    /// so the segments the source carries (PMI, B-rep, meta data) are not copied,
    /// `compress` does not apply, and only the colour of the first material
    /// group survives, because a JT shape node holds exactly one material. The
    /// merge itself keeps the finest level of detail the layer filter leaves.
    #[pyo3(signature = (path, *, layer_filter = None, all_layers = false, all_lods = false,
                        compress = true, version = None, flatten = false))]
    #[allow(clippy::too_many_arguments)]
    fn write_jt(
        &self,
        path: &str,
        layer_filter: Option<&str>,
        all_layers: bool,
        all_lods: bool,
        compress: bool,
        version: Option<&str>,
        flatten: bool,
    ) -> PyResult<bool> {
        let Some(file) = self.parsed() else {
            return Ok(false);
        };
        if layer_filter.is_some() && all_layers {
            return Err(PyValueError::new_err(
                "layer_filter and all_layers cannot be combined",
            ));
        }
        let target = Path::new(path);
        let revision = jt_version(version)?;
        if flatten {
            let model = build_model(file, layer_filter, all_layers)?.flattened();
            Python::attach(|py| py.detach(|| ferrojt::jt::model_to_file(&model, target, revision)))
                .map_err(py_err)?;
            return Ok(true);
        }
        let options = ferrojt::jt::WriteOptions {
            all_lods,
            no_layer_filter: all_layers,
            layer_filter: layer_filter.map(str::to_string),
            drop_unreferenced_segments: false,
            compress,
            version: revision,
        };
        Python::attach(|py| py.detach(|| ferrojt::jt::write_to_file(file, target, &options)))
            .map_err(py_err)?;
        Ok(true)
    }

    /// Write the file back out slimmed down and return `True`, or `False`
    /// while the file is closed.
    ///
    /// This is the shrinking command: the geometry the file's default layer
    /// filter hides never reaches the output, only the finest level of detail
    /// (LOD 0) is kept, and the data segments no node of the file references —
    /// the NX B-rep payloads (`XT B-Rep`, `MultiXT B-Rep`, `STT`) and
    /// wireframes a CAD system attaches for its own re-import — are dropped as
    /// well. A CAD export then comes out way smaller than its source, because
    /// the solid model those segments hold outweighs the tessellation. The
    /// tessellated scene itself survives untouched.
    ///
    /// The filter default is what a JT viewer shows
    /// ([`JtFile::default_layer_filter`]): the active filter, or the first
    /// name of the preferred list (built-in `FINAL_PART`) that the file
    /// declares, or the first declared one; `all_layers=True` opts out, and
    /// every part is kept. `all_lods=True` keeps every tier instead of only
    /// LOD 0, and `keep_data_segments=True` keeps the unreferenced segments.
    /// The `compress` and `version` keywords behave as in [`JtFile::write_jt`].
    /// Combining `layer_filter` with `all_layers` raises `ValueError`.
    ///
    /// `path` names the output file; left unset it is the input name with its
    /// extension replaced by `.slim.jt`.
    #[pyo3(signature = (path = None, *, layer_filter = None, all_layers = false,
                        all_lods = false, compress = true, version = None,
                        keep_data_segments = false))]
    #[allow(clippy::too_many_arguments)]
    fn jt2jt(
        &self,
        path: Option<&str>,
        layer_filter: Option<&str>,
        all_layers: bool,
        all_lods: bool,
        compress: bool,
        version: Option<&str>,
        keep_data_segments: bool,
    ) -> PyResult<bool> {
        let Some(file) = self.parsed() else {
            return Ok(false);
        };
        if layer_filter.is_some() && all_layers {
            return Err(PyValueError::new_err(
                "layer_filter and all_layers cannot be combined",
            ));
        }
        let target = match path {
            Some(path) => Path::new(path).to_path_buf(),
            None => slim_output(&self.file_name),
        };
        let revision = jt_version(version)?;
        // The same default `ferrojt-cli jt2jt` applies: the filter the file
        // points at itself, not the stricter export rule.
        let applied = if all_layers {
            None
        } else {
            layer_filter
                .map(str::to_string)
                .or_else(|| file.default_layer_filter_with(ferrojt::jt::DEFAULT_PREFERRED_FILTERS))
        };
        let options = ferrojt::jt::WriteOptions {
            all_lods,
            no_layer_filter: all_layers,
            layer_filter: applied,
            drop_unreferenced_segments: !keep_data_segments,
            compress,
            version: revision,
        };
        Python::attach(|py| py.detach(|| ferrojt::jt::write_to_file(file, &target, &options)))
            .map_err(py_err)?;
        Ok(true)
    }

    /// The scene as a [`Model`], which is what the exporters consume.
    ///
    /// Only the finest level of detail of a range LOD is turned into a mesh.
    ///
    /// `layer_filter` selects one of the named filters the file declares; see
    /// [`JtFile::layer_filters`]. Leaving it out applies the filter the file
    /// marks as active, and `all_layers=True` keeps every part.
    ///
    /// `flatten` merges every mesh of the file into one, baking the transforms
    /// of the scene graph into the coordinates and repeating an instantiated
    /// part once per placement; see [`Model::merged_mesh`].
    ///
    /// Raises `RuntimeError` while the file is closed.
    #[pyo3(signature = (*, layer_filter = None, all_layers = false, flatten = false))]
    fn model(
        &self,
        layer_filter: Option<&str>,
        all_layers: bool,
        flatten: bool,
    ) -> PyResult<Model> {
        let Some(file) = self.parsed() else {
            return Err(PyRuntimeError::new_err(format!(
                "{} is not open",
                self.file_name
            )));
        };
        let inner = build_model(file, layer_filter, all_layers)?;
        Ok(Model {
            inner: if flatten { inner.flattened() } else { inner },
        })
    }

    /// The names of the layer filters the file declares, in name order.
    /// Returns an empty list while the file is closed or when it declares none.
    fn layer_filters(&self) -> Vec<String> {
        let Some(file) = self.parsed() else {
            return Vec::new();
        };
        file.lsg
            .as_ref()
            .and_then(|graph| graph.layer_info())
            .map(|info| info.filters.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The filter an export uses when none is asked for: the one the file
    /// names in `ACTIVELAYERFILTER::`, or `None` when the file carries no
    /// layer information or names no active filter.
    fn active_layer_filter(&self) -> Option<String> {
        self.parsed()
            .and_then(|file| file.layer_filter(None).ok())
            .flatten()
            .and_then(|filter| filter.name)
    }

    /// The filter a JT viewer opens the file with: the one named by
    /// `ACTIVELAYERFILTER::` when it is declared, otherwise the first name
    /// of the preferred list the file declares, and failing that the first
    /// **declared** filter (the lowest `LAYERFILTERnnn::` number); `None`
    /// when the file declares no filters at all — then everything is visible.
    ///
    /// The preferred list is `["FINAL_PART"]` unless `preferred` overrides it;
    /// it is consulted only when `ACTIVELAYERFILTER::` is missing or empty.
    #[pyo3(signature = (*, preferred = None))]
    fn default_layer_filter(&self, preferred: Option<Vec<String>>) -> Option<String> {
        let file = self.parsed()?;
        match preferred {
            Some(list) => {
                file.default_layer_filter_with(&list.iter().map(String::as_str).collect::<Vec<_>>())
            }
            None => file.default_layer_filter(),
        }
    }

    fn __repr__(&self) -> String {
        if self.lsg.is_some() {
            format!("JtFile({:?}, open=True)", self.file_name)
        } else {
            format!("JtFile({:?}, open=False)", self.file_name)
        }
    }
}

impl JtFile {
    /// The parsed file behind the [`Lsg`] handle, `None` while the file is
    /// closed. Borrowed, never copied — a server assembly holds about a million
    /// triangles and cloning them per call is not acceptable.
    fn parsed(&self) -> Option<&ferrojt::jt::JtFile> {
        self.lsg.as_ref().map(|graph| graph.get().file())
    }
}

/// `<stem>.slim.jt` for the name `name`: the default output of
/// [`JtFile::jt2jt`]. The stem is the name without its **last** extension —
/// the samples are named `example_block_jt9.5.jt`, and an extension split at
/// the first dot would cut the stem apart.
fn slim_output(name: &str) -> PathBuf {
    let path = Path::new(name);
    match path.file_stem().and_then(|stem| stem.to_str()) {
        Some(stem) => path.with_file_name(format!("{stem}.slim.jt")),
        None => PathBuf::from(format!("{name}.slim.jt")),
    }
}

/// The C++ writer appends `.gltf` to whatever name it is given; FerroJT keeps
/// that behaviour but honours an extension that is already there.
fn gltf_target(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".gltf") || lower.ends_with(".glb") {
        path.to_string()
    } else {
        format!("{path}.gltf")
    }
}

/// Apply the layer filter keywords of the Python API to a file.
///
/// * neither keyword – the filter the file declares as active
/// * `all_layers`    – every part, the filters of the file are ignored
/// * `layer_filter`  – that filter, or `ValueError` when the file has none
fn build_model(
    file: &ferrojt::jt::JtFile,
    layer_filter: Option<&str>,
    all_layers: bool,
) -> PyResult<ferrojt::Model> {
    match (layer_filter, all_layers) {
        (Some(_), true) => Err(PyValueError::new_err(
            "layer_filter and all_layers cannot be combined",
        )),
        (Some(name), false) => file.to_model_with_filter(name).map_err(py_err),
        (None, true) => Ok(file.to_model_unfiltered()),
        (None, false) => Ok(file.to_model()),
    }
}

/// [`build_model`] on a file that may have been opened lazily: read the
/// key/value streams holding the filter table, then exactly the
/// representations this model draws. An eagerly opened file loads nothing
/// in the preparation and behaves exactly like [`build_model`] alone.
fn build_model_prepared(
    file: &mut ferrojt::jt::JtFile,
    layer_filter: Option<&str>,
    all_layers: bool,
) -> PyResult<ferrojt::Model> {
    if layer_filter.is_some() && all_layers {
        return Err(PyValueError::new_err(
            "layer_filter and all_layers cannot be combined",
        ));
    }
    if all_layers {
        file.prepare_transfer(None, true);
    } else {
        file.prepare_export(layer_filter, false).map_err(py_err)?;
    }
    build_model(file, layer_filter, all_layers)
}

/// FerroJT: read OpenJT and glTF files and convert them to JT / glTF / USD.
#[pymodule]
fn _ferrojt(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(pyo3::wrap_pyfunction!(open, module)?)?;
    module.add_function(pyo3::wrap_pyfunction!(read_mesh, module)?)?;
    module.add_function(pyo3::wrap_pyfunction!(detect_format, module)?)?;
    module.add_class::<Model>()?;
    module.add_class::<JtFile>()?;
    module.add_class::<MeshBuffer>()?;
    module.add_class::<MeshArray>()?;
    module.add_class::<Lsg>()?;
    module.add_class::<lsg::JtNode>()?;
    module.add_class::<lsg::JtMesh>()?;
    module.add_class::<lsg::JtArray>()?;
    module.add_class::<Builder>()?;
    module.add_class::<build::NodeHandle>()?;
    module.add_class::<build::MeshHandle>()?;
    module.add_class::<build::MeshData>()?;
    module.add_class::<build::MaterialData>()?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
