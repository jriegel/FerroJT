//! The model loader: TOC, segments, the logical scene graph and its tables.
//!
//! This mirrors the reference pipeline one to one. The fixed header points at a
//! TOC table, the TOC points at the logical scene graph segment, and that
//! segment holds node and attribute atoms, then property atoms, then a property
//! table tying the two together. Representation data lives in other segments
//! and is pulled in through late-load properties.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use crate::error::{Error, Result};
use crate::jt::dump::{
    DEFAULT_PREFERRED_FILTERS, LayerInfo, handle_late_loads_meta, key_value_pairs, scan_for_layer,
    scan_for_layer_filter,
};
use crate::jt::guid::Guid;
use crate::jt::object::{
    Attribute, Class, Element, LateLoad, LodGeometry, Material, Node, Property, class_of,
    element_stores_object_id, read_element_envelope, skip_element,
};
use crate::jt::reader::Cursor;
use crate::jt::segment::{self, FileHeader, TocEntry};
use crate::model::{
    self, Aabb, Attribute as GeometryAttribute, Channel, ComponentType, Material as PbrMaterial,
    Mesh, Model, Primitive, Topology, Transform,
};

/// Property key whose value carries an object's display name.
const NAME_KEY: &str = "JT_PROP_NAME";

/// What an object id of a segment table refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectRef {
    /// Index into [`SceneGraph::nodes`].
    Node(usize),
    /// Index into [`SceneGraph::attributes`].
    Attribute(usize),
}

/// A node together with the id it is stored under.
#[derive(Clone, Debug)]
pub struct StoredNode {
    /// Object id as stored in the segment.
    pub id: i32,
    /// The node.
    pub node: Node,
}

/// An attribute together with the id it is stored under.
#[derive(Clone, Debug)]
pub struct StoredAttribute {
    /// Object id as stored in the segment.
    pub id: i32,
    /// The attribute.
    pub attribute: Attribute,
}

/// A property together with the id it is stored under.
#[derive(Clone, Debug)]
pub struct StoredProperty {
    /// Object id as stored in the segment.
    pub id: i32,
    /// The property.
    pub property: Property,
}

/// An element that a late-load property pulled in from its own segment.
#[derive(Clone, Debug)]
pub struct LoadedElement {
    /// Object id of the property the element was loaded for.
    pub property_id: i32,
    /// GUID of the segment the element came from.
    pub segment: Guid,
    /// Segment type of that segment.
    pub segment_type: i32,
    /// The element.
    pub element: Element,
}

/// The layer filter an export applies to the parts of a scene graph.
///
/// A JT file declares its named filters in the key/value stream of a meta data
/// node and tags each part with the layers it belongs to. The filter decides
/// which of those parts are drawn; it never removes a node from the scene
/// graph, only the geometry of the part it rejects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerFilter {
    /// Name of the filter, `None` when the file declares none.
    pub name: Option<String>,
    /// Layer numbers the filter selects.
    pub layers: Vec<u32>,
}

impl LayerFilter {
    /// `true` when the filter selects layers, i.e. when parts have to be
    /// checked against it at all.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.layers.is_empty()
    }

    /// Does a part tagged with `layers` survive this filter?
    ///
    /// A part that carries no layer tag at all is not affected by a filter and
    /// is kept, which is what the classic JT viewer does for an untagged part.
    #[must_use]
    pub fn keeps(&self, layers: &[u32]) -> bool {
        if !self.is_active() || layers.is_empty() {
            return true;
        }
        layers.iter().any(|layer| self.layers.contains(layer))
    }
}

/// The file bytes a lazily opened scene graph can still read from.
///
/// [`JtFile::read_lazy`] keeps these around so that
/// [`JtFile::prepare_transfer`] can pull in single late-loaded segments on
/// demand instead of parsing every one of them up front.
#[derive(Clone, Debug)]
struct SegmentSource {
    /// The whole file, shared so that cloning the graph stays cheap.
    data: Arc<[u8]>,
    /// Header of that file, needed to read its segments.
    header: FileHeader,
    /// GUID to segment offset, same table as [`JtFile::offsets`].
    offsets: HashMap<Guid, u64>,
}

/// The logical scene graph of one JT file.
#[derive(Clone, Debug, Default)]
pub struct SceneGraph {
    /// Every node atom of the segment, in file order.
    pub nodes: Vec<StoredNode>,
    /// Every attribute atom of the segment, in file order.
    pub attributes: Vec<StoredAttribute>,
    /// Every property atom of the segment, in file order.
    pub properties: Vec<StoredProperty>,
    /// Elements reached through a late-load property, in load order.
    pub loaded: Vec<LoadedElement>,
    /// Index of the root node inside [`SceneGraph::nodes`].
    pub root: Option<usize>,
    objects: HashMap<i32, ObjectRef>,
    property_ids: HashMap<i32, usize>,
    loaded_ids: HashMap<i32, usize>,
    /// Set when the graph was opened with [`JtFile::read_lazy`]: the file
    /// bytes that [`JtFile::prepare_transfer`] can still read segments from.
    /// A graph read eagerly has none, and nothing there needs loading later.
    source: Option<SegmentSource>,
}

impl SceneGraph {
    /// Resolve an object id of the segment table.
    #[must_use]
    pub fn object(&self, id: i32) -> Option<ObjectRef> {
        self.objects.get(&id).copied()
    }

    /// The root node, when the segment had one.
    #[must_use]
    pub fn root(&self) -> Option<&Node> {
        self.root
            .and_then(|pos| self.nodes.get(pos))
            .map(|stored| &stored.node)
    }

    /// Position of the node with a given object id.
    #[must_use]
    pub fn node_pos(&self, id: i32) -> Option<usize> {
        match self.object(id)? {
            ObjectRef::Node(pos) => Some(pos),
            ObjectRef::Attribute(_) => None,
        }
    }

    /// Look a node up by its object id.
    #[must_use]
    pub fn node(&self, id: i32) -> Option<&Node> {
        self.node_pos(id)
            .and_then(|pos| self.nodes.get(pos))
            .map(|stored| &stored.node)
    }

    /// Look a node up by its position in [`SceneGraph::nodes`].
    #[must_use]
    pub fn node_at(&self, pos: usize) -> Option<&Node> {
        self.nodes.get(pos).map(|stored| &stored.node)
    }

    /// Look a property up by its object id.
    #[must_use]
    pub fn property(&self, id: i32) -> Option<&Property> {
        self.property_ids
            .get(&id)
            .and_then(|pos| self.properties.get(*pos))
            .map(|stored| &stored.property)
    }

    /// Resolve the attributes a node refers to.
    ///
    /// Ids that do not resolve, or that resolve to something which is not an
    /// attribute, are dropped — the reference drops them when its
    /// `dynamic_pointer_cast` fails.
    #[must_use]
    pub fn attributes_of(&self, node: &Node) -> Vec<&Attribute> {
        node.attributes()
            .iter()
            .filter_map(|deferred| match self.object(deferred.object_id)? {
                ObjectRef::Attribute(pos) => Some(&self.attributes.get(pos)?.attribute),
                ObjectRef::Node(_) => None,
            })
            .collect()
    }

    /// Resolve the children of any node that has children.
    ///
    /// Unresolved references stay `None` so that a writer can render the empty
    /// object the reference renders for them.
    #[must_use]
    pub fn children_of(&self, node: &Node) -> Vec<Option<usize>> {
        node.children()
            .iter()
            .map(|deferred| self.node_pos(deferred.object_id))
            .collect()
    }

    /// The node an instance refers to.
    #[must_use]
    pub fn instance_target(&self, node: &Node) -> Option<usize> {
        match node {
            Node::Instance(instance) => self.node_pos(instance.target.object_id),
            _ => None,
        }
    }

    /// The element a late-load property refers to.
    #[must_use]
    pub fn loaded_element(&self, load: &LateLoad) -> Option<&Element> {
        self.loaded_pos(load)
            .and_then(|pos| self.loaded.get(pos))
            .map(|stored| &stored.element)
    }

    /// Position of the loaded element a late-load property refers to.
    ///
    /// That position is the identity of a representation inside the file: it is
    /// stable for the lifetime of the graph, and every node that draws the same
    /// representation — an `Instance` and the shape it instantiates — resolves
    /// to the same one.
    #[must_use]
    pub fn loaded_pos(&self, load: &LateLoad) -> Option<usize> {
        self.loaded_ids.get(&load.property_id).copied()
    }

    /// Geometry of the representation a late-load property refers to.
    #[must_use]
    pub fn geometry_for(&self, load: &LateLoad) -> Option<&LodGeometry> {
        self.loaded_element(load)?.geometry()
    }

    /// The named layer filters declared by the meta data nodes of the graph.
    ///
    /// A file can spread its meta data over several nodes; the first one that
    /// declares filters wins, in file order, which is what the classic JT
    /// viewer stores and puts in its filter box.
    #[must_use]
    pub fn layer_info(&self) -> Option<LayerInfo> {
        for stored in &self.nodes {
            if !matches!(stored.node, Node::MetaData(_)) {
                continue;
            }
            let stream = handle_late_loads_meta(self, stored.node.late_loads());
            if stream.is_empty() {
                continue;
            }
            let info = scan_for_layer_filter(&stream);
            if !info.filters.is_empty() {
                return Some(info);
            }
        }
        None
    }

    /// The layer numbers a part node is tagged with.
    ///
    /// A part that has no key/value stream, or one without a `LAYER::` key, is
    /// not tagged and answers with an empty vector.
    #[must_use]
    pub fn layers_of(&self, node: &Node) -> Vec<u32> {
        let stream = handle_late_loads_meta(self, node.late_loads());
        if stream.is_empty() {
            return Vec::new();
        }
        scan_for_layer(&stream)
    }

    /// `true` when the graph was opened lazily and segments arrive on demand.
    #[must_use]
    pub(crate) fn is_lazy(&self) -> bool {
        self.source.is_some()
    }

    /// Read and store the one segment a late load points at.
    ///
    /// Already-loaded elements and eagerly read files are a no-op. A segment
    /// that cannot be read is reported and skipped, exactly as
    /// [`load_late_loads`] does for the eager path.
    fn ensure_loaded(&mut self, load: &LateLoad) {
        if self.loaded_ids.contains_key(&load.property_id) {
            return;
        }
        let Some(source) = self.source.as_ref() else {
            return;
        };
        let Some(offset) = source.offsets.get(&load.guid).copied() else {
            tracing::warn!(guid = %load.guid, "the segment of a late load is not in the TOC");
            return;
        };
        let Ok(Some(element)) = read_element_of_segment(&source.data, offset, &source.header)
        else {
            return;
        };
        let pos = self.loaded.len();
        self.loaded.push(LoadedElement {
            property_id: load.property_id,
            segment: load.guid,
            segment_type: load.segment_type,
            element,
        });
        self.loaded_ids.insert(load.property_id, pos);
    }

    /// Read every late load that is not a shape representation, skipping the
    /// formats no [`Model`] transfer ever consults (B-reps, PMI, wireframes).
    ///
    /// The key/value streams live here: the layer filter table, the `LAYER::`
    /// tags of a part and the node properties must all be present before the
    /// walk can decide which parts it keeps.
    fn load_meta_streams(&mut self) {
        let pending: Vec<LateLoad> = self
            .nodes
            .iter()
            .flat_map(|stored| stored.node.late_loads().iter().copied())
            .filter(|load| !is_shape_segment_type(load.segment_type))
            .filter(|load| !is_skipped_segment_type(load.segment_type))
            .collect();
        for load in pending {
            self.ensure_loaded(&load);
        }
    }

    /// Read the representations of `loads` and answer with how many of them
    /// actually carry vertices.
    ///
    /// That count is what [`build_node`] would report through its `kept`
    /// counter for the same node, which is how a level of detail span learns
    /// whether this tier had anything to draw.
    fn load_geometry(&mut self, loads: &[LateLoad]) -> usize {
        let mut produced = 0;
        for load in loads
            .iter()
            .filter(|load| !is_skipped_segment_type(load.segment_type))
        {
            self.ensure_loaded(load);
            if self
                .geometry_for(load)
                .is_some_and(|geometry| !geometry.vertices.is_empty())
            {
                produced += 1;
            }
        }
        produced
    }

    fn bind_name(&mut self, id: i32, name: &str) {
        let Some(pos) = self.node_pos(id) else {
            return;
        };
        if let Some(stored) = self.nodes.get_mut(pos) {
            stored.node.bind_name(name);
        }
    }

    fn set_late_loads(&mut self, id: i32, loads: Vec<LateLoad>) {
        let Some(pos) = self.node_pos(id) else {
            return;
        };
        let Some(stored) = self.nodes.get_mut(pos) else {
            return;
        };
        if let Some(slot) = stored.node.late_loads_mut() {
            *slot = loads;
        }
    }
}

/// A JT file that has been read into memory.
#[derive(Clone, Debug)]
pub struct JtFile {
    /// Path the file was read from.
    pub path: PathBuf,
    /// Fixed header of the file.
    pub header: FileHeader,
    /// TOC table, in file order.
    pub toc: Vec<TocEntry>,
    /// The logical scene graph, absent when the file has no LSG segment.
    pub lsg: Option<SceneGraph>,
    offsets: HashMap<Guid, u64>,
}

impl JtFile {
    /// Read a JT file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        Self::read(path, &data)
    }

    /// Parse an in-memory JT file. `path` is only used for diagnostics.
    pub fn read(path: &Path, data: &[u8]) -> Result<Self> {
        let header = segment::read_header(data)?;
        let toc = segment::read_toc(data, header.toc_offset, &header)?;
        let mut offsets = HashMap::new();
        for entry in &toc {
            offsets.insert(entry.guid, entry.offset);
        }

        let lsg = match offsets.get(&header.lsg_guid).copied() {
            Some(offset) => Some(read_scene_graph(data, offset, &header, &offsets, true)?),
            None => {
                tracing::warn!(path = %path.display(), "the file has no logical scene graph segment");
                None
            }
        };

        Ok(JtFile {
            path: path.to_path_buf(),
            header,
            toc,
            lsg,
            offsets,
        })
    }

    /// Read a JT file without parsing the segments its late loads point at.
    ///
    /// A transfer to a [`Model`] — an export to glTF, USD or JT — draws only
    /// the finest level of detail of the parts its layer filter accepts, but
    /// [`JtFile::read`] parses every representation of every node: coarse
    /// tiers, hidden parts, B-reps and PMI alike. Reading such a file through
    /// this entry point and then calling [`JtFile::prepare_transfer`] loads
    /// only the segments that the following `to_model*` call consults.
    ///
    /// A lazily opened graph is incomplete until prepared: consumers that
    /// want the whole file — [`jt::dump`](crate::jt::dump), the JT rewriter,
    /// the Python file view — must keep using [`JtFile::open`].
    pub fn open_lazy(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        Self::read_lazy(path, &data)
    }

    /// Parse an in-memory JT file without its late-loaded segments.
    ///
    /// See [`JtFile::open_lazy`] for when to use this over [`JtFile::read`].
    pub fn read_lazy(path: &Path, data: &[u8]) -> Result<Self> {
        let header = segment::read_header(data)?;
        let toc = segment::read_toc(data, header.toc_offset, &header)?;
        let mut offsets = HashMap::new();
        for entry in &toc {
            offsets.insert(entry.guid, entry.offset);
        }

        let mut lsg = match offsets.get(&header.lsg_guid).copied() {
            Some(offset) => Some(read_scene_graph(data, offset, &header, &offsets, false)?),
            None => {
                tracing::warn!(path = %path.display(), "the file has no logical scene graph segment");
                None
            }
        };
        if let Some(graph) = lsg.as_mut() {
            graph.source = Some(SegmentSource {
                data: Arc::from(data),
                header: header.clone(),
                offsets: offsets.clone(),
            });
        }

        Ok(JtFile {
            path: path.to_path_buf(),
            header,
            toc,
            lsg,
            offsets,
        })
    }

    /// Look a segment up by GUID.
    #[must_use]
    pub fn segment_offset(&self, guid: &Guid) -> Option<u64> {
        self.offsets.get(guid).copied()
    }

    /// Translate the file into the format agnostic [`Model`] used by exporters.
    ///
    /// A range LOD holds the same shape at several levels of detail. Only the
    /// highest one is turned into a mesh, so an export does not repeat the
    /// geometry of a part once per tier. Every node of the scene graph is
    /// still translated, and [`Mesh::lod_level`] records which tier a mesh
    /// came from.
    ///
    /// When the file names an active layer filter, it also decides which
    /// parts contribute geometry; see [`JtFile::layer_filter`].
    #[must_use]
    pub fn to_model(&self) -> Model {
        self.build_model(self.layer_filter(None).ok().flatten().as_ref(), false)
    }

    /// Translate the file into a [`Model`] that keeps every level of detail.
    ///
    /// A range LOD holds the same shape at several tiers and
    /// [`JtFile::to_model`] exports only the finest one, because an export
    /// should not repeat the geometry of a part once per tier. A viewer that
    /// picks a tier by how large a part appears on screen needs them all, so
    /// this keeps every tier. The scene graph itself does not change: the tiers
    /// are the children of the range LOD node exactly as the file lists them,
    /// and [`Mesh::lod_level`] says which tier a mesh came from.
    ///
    /// The layer filters of the file apply as they do to [`JtFile::to_model`].
    #[must_use]
    pub fn to_model_with_all_lods(&self) -> Model {
        self.build_model(self.layer_filter(None).ok().flatten().as_ref(), true)
    }

    /// Translate the file into a [`Model`] that contains every part.
    ///
    /// The layer filters of the file are ignored, which is what the JSON dump
    /// shows and what `ferrojt convert --no-layer-filter` writes.
    #[must_use]
    pub fn to_model_unfiltered(&self) -> Model {
        self.build_model(None, false)
    }

    /// Translate the file into a [`Model`] that keeps every part and every
    /// level of detail.
    ///
    /// This combines [`JtFile::to_model_unfiltered`] and
    /// [`JtFile::to_model_with_all_lods`]: no part loses its geometry and no
    /// range LOD loses a tier. A viewer that lets the user switch the layer
    /// filter at run time needs this, because a part the current filter hides
    /// must still carry the geometry that makes it show up again when another
    /// filter is selected.
    #[must_use]
    pub fn to_model_unfiltered_with_all_lods(&self) -> Model {
        self.build_model(None, true)
    }

    /// Translate the file into a [`Model`] with one named layer filter.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] is returned when `name` is not a filter of this
    /// file, and the message lists the filters that are available.
    pub fn to_model_with_filter(&self, name: &str) -> Result<Model> {
        let filter = self.layer_filter(Some(name))?;
        Ok(self.build_model(filter.as_ref(), false))
    }

    /// The filter a viewer opens this file with, by name.
    ///
    /// This is [`LayerInfo::default_filter`] of the graph: the filter named by
    /// `ACTIVELAYERFILTER::` when the file declares it, else the first filter
    /// from the preference list of [`DEFAULT_PREFERRED_FILTERS`] the file
    /// declares, and otherwise the first declared filter. `None` when the file
    /// declares no filter at all.
    ///
    /// Note that this is not the filter [`JtFile::to_model`] applies — an export
    /// filters nothing when no active filter is named, see
    /// [`JtFile::layer_filter`]. A viewer and the command line default to this
    /// one so that they show what the JT viewers of the CAD world show.
    #[must_use]
    pub fn default_layer_filter(&self) -> Option<String> {
        self.default_layer_filter_with(DEFAULT_PREFERRED_FILTERS)
    }

    /// The filter a viewer opens this file with, preferring `preferred` in
    /// place of the built-in list of [`DEFAULT_PREFERRED_FILTERS`]; see
    /// [`JtFile::default_layer_filter`] for the rule.
    #[must_use]
    pub fn default_layer_filter_with(&self, preferred: &[&str]) -> Option<String> {
        self.lsg
            .as_ref()
            .and_then(|graph| graph.layer_info())
            .and_then(|info| info.default_filter_with(preferred).map(str::to_owned))
    }

    /// The filter an export uses, `None` when nothing is to be filtered.
    ///
    /// `name` selects one of the filters the file declares. `None` asks for
    /// the default one, which is the filter named by `ACTIVELAYERFILTER::` —
    /// and no filter at all when the file leaves that key empty or names
    /// nothing, as most writers do. Only a filter that is actually in effect
    /// hides a part, which is how the C++ exporter reads the same keys
    /// (`if (layerInfo.ActiveLayerFilter.size() != 0)` in `JtGltfMesh.cpp`)
    /// and how a viewer such as NOVO displays the file. Picking an arbitrary
    /// declared filter instead would drop the geometry of a Teamcenter export
    /// whose active filter happens to be a drawing or publication layer.
    ///
    /// # Errors
    ///
    /// See [`JtFile::to_model_with_filter`].
    pub fn layer_filter(&self, name: Option<&str>) -> Result<Option<LayerFilter>> {
        let Some(graph) = self.lsg.as_ref() else {
            return Ok(None);
        };
        let Some(info) = graph.layer_info() else {
            if name.is_some() {
                return Err(Error::invalid(0, "this file declares no layer filters"));
            }
            return Ok(None);
        };
        let chosen = match name {
            Some(name) => {
                let layers = info.filters.get(name).ok_or_else(|| {
                    let available = info
                        .filters
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    Error::invalid(0, format!("there is no layer filter {name:?}; {available}"))
                })?;
                Some(LayerFilter {
                    name: Some(name.to_owned()),
                    layers: layers.clone(),
                })
            }
            None => {
                // An empty `ACTIVELAYERFILTER::` means nothing is in effect.
                // The filters are merely declared, and a CAD system such as
                // Teamcenter declares a dozen of them while showing all the
                // geometry; only the named one may hide a part.
                let active = info
                    .filters
                    .get_key_value(&info.active)
                    .map(|(name, _)| name);
                let Some(active) = active else {
                    return Ok(None);
                };
                Some(LayerFilter {
                    name: Some(active.clone()),
                    layers: info.filters.get(active).cloned().unwrap_or_default(),
                })
            }
        };
        Ok(chosen)
    }

    /// Read the key/value streams so that the layer filter table of a lazily
    /// opened file becomes available.
    ///
    /// [`JtFile::layer_filter`] and [`JtFile::default_layer_filter`] answer
    /// from those streams, and a file from [`JtFile::open_lazy`] has not read
    /// them yet. An eagerly opened file is a no-op.
    pub fn prepare_layers(&mut self) {
        if let Some(graph) = self.lsg.as_mut() {
            if graph.is_lazy() {
                graph.load_meta_streams();
            }
        }
    }

    /// Read the segments a [`Model`] transfer actually draws.
    ///
    /// An eagerly opened file already has everything and loads nothing here.
    /// A file from [`JtFile::open_lazy`] first reads the key/value streams —
    /// they carry the `LAYER::` tags the filter consults — and then walks the
    /// graph exactly like the model builder does, the same memo for shared
    /// subtrees, the same layer filter, the same rule for level of detail
    /// spans: inside a range LOD only the tiers down to the first one that
    /// really has vertices are read, unless `all_lods`. B-reps, PMI and the
    /// other formats a transfer never consults are never read at all.
    ///
    /// Pass the very `filter` the following `to_model*` call will apply,
    /// resolved with [`JtFile::layer_filter`], so that both sides agree on
    /// which parts are drawn.
    pub fn prepare_transfer(&mut self, filter: Option<&LayerFilter>, all_lods: bool) {
        let Some(graph) = self.lsg.as_mut() else {
            return;
        };
        if !graph.is_lazy() {
            return;
        }
        graph.load_meta_streams();
        let Some(root) = graph.root else {
            return;
        };
        plan_walk(
            graph,
            root,
            &mut Built {
                all_lods,
                ..Built::default()
            },
            LodWalk::ROOT,
            filter,
        );
    }

    /// Resolve the layer filter `name` selects, prepare for a transfer with
    /// it, and answer with the filter.
    ///
    /// `name` of `None` is the file's export default, per
    /// [`JtFile::layer_filter`]. Use this before [`JtFile::to_model`] or
    /// [`JtFile::to_model_with_filter`] on a file from [`JtFile::open_lazy`].
    ///
    /// # Errors
    ///
    /// See [`JtFile::to_model_with_filter`].
    pub fn prepare_export(
        &mut self,
        name: Option<&str>,
        all_lods: bool,
    ) -> Result<Option<LayerFilter>> {
        self.prepare_layers();
        let filter = self.layer_filter(name)?;
        self.prepare_transfer(filter.as_ref(), all_lods);
        Ok(filter)
    }

    /// Walk the scene graph into a [`Model`], drawing only the parts the given
    /// filter accepts and keeping either the finest or every level of detail.
    ///
    /// The model is declared as millimetres and +Z up. JT stores no unit and no
    /// up axis in the scene graph — the axis indicator of the root partition is
    /// not part of the element the format defines — so this is the convention
    /// the format prescribes, and every sample confirms it by carrying
    /// `JT_PROP_MEASUREMENT_UNITS:: = "millimeters"` in its meta data.
    #[must_use]
    fn build_model(&self, filter: Option<&LayerFilter>, all_lods: bool) -> Model {
        let mut model = Model::new();
        model.source = Some(self.path.display().to_string());
        model.unit = Some("millimeter".to_owned());
        model.up_axis = Some("+Z".to_owned());
        let mut extras = json!({
            "format": "JT",
            "version": self.header.version_text(),
            "segments": self.toc.len(),
        });
        if let Some(filter) = filter {
            extras["layer_filter"] = json!({
                "name": filter.name,
                "layers": filter.layers,
            });
        }
        model.extras = Some(extras);
        let Some(graph) = &self.lsg else {
            return model;
        };
        let Some(root) = graph.root else {
            return model;
        };
        let index = build_node(
            graph,
            &mut model,
            root,
            &mut Built {
                all_lods,
                ..Built::default()
            },
            LodWalk::ROOT,
            filter,
        );
        model.default_scene_mut().roots = vec![index];
        model.bounds = model.nodes.get(index).and_then(|node| node.bounds);
        model
    }
}

/// Read the whole content of an LSG segment.
///
/// `late_loads` decides whether every late-loaded segment is pulled in as
/// well; [`JtFile::read_lazy`] turns that off and reads them on demand.
fn read_scene_graph(
    data: &[u8],
    offset: u64,
    header: &FileHeader,
    offsets: &HashMap<Guid, u64>,
    late_loads: bool,
) -> Result<SceneGraph> {
    let segment = segment::read_segment(data, offset, header)?;
    let mut cursor = Cursor::new(&segment.body, header.order, header.major);
    let mut graph = SceneGraph::default();

    // Node and attribute atoms share one id table, exactly as in the reference.
    read_node_atoms(&mut cursor, &mut graph)?;
    read_property_atoms(&mut cursor, &mut graph)?;
    read_property_table(&mut cursor, &mut graph)?;
    segment.check_length(cursor.position())?;

    if late_loads {
        load_late_loads(data, header, offsets, &mut graph)?;
    }
    Ok(graph)
}

/// Read node and attribute atoms until the end-of-element marker.
fn read_node_atoms(cursor: &mut Cursor<'_>, graph: &mut SceneGraph) -> Result<()> {
    while let Some(element) = read_element_envelope(cursor, true)? {
        if let Some(class) = class_of(&element.guid) {
            cursor.seek(element.body_offset)?;
            match class {
                Class::Node => {
                    let node = Node::read(&element.guid, cursor)?;
                    let pos = graph.nodes.len();
                    graph.nodes.push(StoredNode {
                        id: element.object_id,
                        node,
                    });
                    graph
                        .objects
                        .insert(element.object_id, ObjectRef::Node(pos));
                    if graph.root.is_none() {
                        graph.root = Some(pos);
                    }
                }
                Class::Attribute => {
                    let attribute = Attribute::read(&element.guid, cursor)?;
                    let pos = graph.attributes.len();
                    graph.attributes.push(StoredAttribute {
                        id: element.object_id,
                        attribute,
                    });
                    graph
                        .objects
                        .insert(element.object_id, ObjectRef::Attribute(pos));
                }
                Class::Property | Class::Element => {}
            }
        }
        finish_element(cursor, &element)?;
    }
    Ok(())
}

/// Read property atoms until the end-of-element marker.
fn read_property_atoms(cursor: &mut Cursor<'_>, graph: &mut SceneGraph) -> Result<()> {
    while let Some(element) = read_element_envelope(cursor, true)? {
        if class_of(&element.guid) == Some(Class::Property) {
            cursor.seek(element.body_offset)?;
            let property = Property::read(&element.guid, cursor)?;
            let pos = graph.properties.len();
            graph.properties.push(StoredProperty {
                id: element.object_id,
                property,
            });
            graph.property_ids.insert(element.object_id, pos);
        }
        finish_element(cursor, &element)?;
    }
    Ok(())
}

/// Mirror the reference length check of a single element.
fn finish_element(cursor: &mut Cursor<'_>, element: &crate::jt::RawElement) -> Result<()> {
    let end = element
        .body_offset
        .checked_add(element.body_len)
        .ok_or_else(|| cursor.error("element length overflow"))?;
    if cursor.position() > end {
        return Err(cursor.error("element body read past its declared end"));
    }
    if cursor.position() < end {
        tracing::warn!(
            "{} element bytes remained after reading, corrected",
            end - cursor.position()
        );
        skip_element(cursor, element)?;
    }
    Ok(())
}

/// Read the property table that ties properties to objects.
fn read_property_table(cursor: &mut Cursor<'_>, graph: &mut SceneGraph) -> Result<()> {
    let _table_version = cursor.read_i16()?;
    let length = cursor.read_i32()?;
    for _ in 0..length {
        let object_id = cursor.read_i32()?;
        let mut late_loads: Vec<LateLoad> = Vec::new();
        let mut name: Option<String> = None;
        loop {
            let key = cursor.read_i32()?;
            if key == 0 {
                break;
            }
            let value = cursor.read_i32()?;
            let Some(property) = graph.property(value) else {
                continue;
            };
            match property {
                Property::LateLoaded(property) => {
                    late_loads.push(LateLoad::from_property(value, property));
                }
                Property::String(text) => {
                    // The name of a property is itself a string property, so the
                    // key has to be resolved before it can be recognised.
                    let key_is_name = graph
                        .property(key)
                        .and_then(Property::string_value)
                        .is_some_and(|key_text| key_text == NAME_KEY);
                    if key_is_name {
                        name = Some(text.value.clone());
                    }
                }
                Property::Unsupported { .. } => {}
            }
        }
        if let Some(name) = name {
            graph.bind_name(object_id, &name);
        }
        if !late_loads.is_empty() {
            graph.set_late_loads(object_id, late_loads);
        }
    }
    Ok(())
}

/// Pull in every segment a late-load property points at.
///
/// Each property loads its own copy, as the reference caches per property. A
/// segment that cannot be read is reported and skipped: the reference keeps
/// going when its `Load()` fails, and so do we.
fn load_late_loads(
    data: &[u8],
    header: &FileHeader,
    offsets: &HashMap<Guid, u64>,
    graph: &mut SceneGraph,
) -> Result<()> {
    let pending: Vec<LateLoad> = graph
        .nodes
        .iter()
        .flat_map(|stored| stored.node.late_loads().iter().copied())
        .collect();
    for load in pending {
        let Some(offset) = offsets.get(&load.guid).copied() else {
            tracing::warn!(guid = %load.guid, "the segment of a late load is not in the TOC");
            continue;
        };
        let element = match read_element_of_segment(data, offset, header) {
            Ok(element) => element,
            Err(err) => {
                tracing::warn!(guid = %load.guid, error = %err, "failed to read a late loaded segment");
                continue;
            }
        };
        let Some(element) = element else {
            continue;
        };
        let pos = graph.loaded.len();
        graph.loaded.push(LoadedElement {
            property_id: load.property_id,
            segment: load.guid,
            segment_type: load.segment_type,
            element,
        });
        graph.loaded_ids.insert(load.property_id, pos);
    }
    Ok(())
}

/// Segment types that hold a shape representation: the plain "Shape" type JT
/// 9.x files use for every tier, and the "Shape LOD" types 7..16 that JT 8.x
/// and 10.x files use for tiers 0..9.
fn is_shape_segment_type(kind: i32) -> bool {
    (6..=16).contains(&kind)
}

/// Segment types that hold data no [`Model`] transfer ever reads — B-reps,
/// PMI, wireframes and similar — so the lazy path never loads them. Everything
/// not listed here (meta data, shape attributes, unknown kinds) stays loaded,
/// because only the shape elements themselves carry geometry and a consumer
/// should not have to know every segment a future revision invents.
fn is_skipped_segment_type(kind: i32) -> bool {
    matches!(kind, 2 | 3 | 17 | 18 | 20 | 23 | 24 | 30 | 32 | 33)
}

/// Read the first object of a non-LSG segment, like `ReadSegment` does.
///
/// A segment that fails to read yields no object rather than an error, exactly
/// as the reference does: `readSegment` reports the failure and returns a null
/// object, and the late load that asked for it simply resolves to nothing. A
/// malformed segment therefore never invalidates the rest of the file.
fn read_element_of_segment(
    data: &[u8],
    offset: u64,
    header: &FileHeader,
) -> Result<Option<Element>> {
    match read_element_of_segment_impl(data, offset, header) {
        Ok(element) => Ok(element),
        Err(err) => {
            tracing::warn!(
                offset,
                error = %err,
                "failed to read a segment, its content is ignored"
            );
            Ok(None)
        }
    }
}

fn read_element_of_segment_impl(
    data: &[u8],
    offset: u64,
    header: &FileHeader,
) -> Result<Option<Element>> {
    let segment = segment::read_segment(data, offset, header)?;
    let mut cursor = Cursor::new(&segment.body, header.order, header.major);
    let mut first = None;
    // The reference reads exactly one element here, then checks the length. Its
    // envelope carries an object id from JT 9.x on, exactly as the late load
    // that points at it does.
    let store_object_id = element_stores_object_id(header.major);
    if let Some(element) = read_element_envelope(&mut cursor, store_object_id)? {
        if class_of(&element.guid).is_some() {
            cursor.seek(element.body_offset)?;
            first = Some(Element::read(&element.guid, &mut cursor)?);
        }
        finish_element(&mut cursor, &element)?;
    }
    segment.check_length(cursor.position())?;
    Ok(first)
}

/// Append the geometry of a representation as a mesh, returning its index.
fn push_mesh(
    model: &mut Model,
    geometry: &LodGeometry,
    material: Option<usize>,
    name: Option<String>,
    lod_level: Option<u32>,
) -> usize {
    let mut primitive = Primitive {
        topology: Topology::TriangleList,
        material,
        bounds: bounds_of_positions(&geometry.vertices),
        ..Primitive::default()
    };

    if !geometry.indices.is_empty() {
        let bytes: Vec<u8> = geometry
            .indices
            .iter()
            .inspect(|index| {
                if **index < 0 {
                    tracing::warn!("an index of the representation is negative");
                }
            })
            .flat_map(|index| u32::try_from(*index).unwrap_or(0).to_le_bytes())
            .collect();
        let buffer = model.accessors.push_buffer(bytes);
        primitive.indices = Some(model.accessors.push_attribute(GeometryAttribute {
            name: "indices".to_owned(),
            buffer,
            offset: 0,
            count: geometry.indices.len(),
            components: 1,
            component_type: ComponentType::U32,
            normalized: false,
            min: None,
            max: None,
        }));
    }

    for (attribute_name, values) in [
        ("POSITION", &geometry.vertices),
        ("NORMAL", &geometry.normals),
    ] {
        if values.is_empty() {
            continue;
        }
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let buffer = model.accessors.push_buffer(bytes);
        let (min, max) = if attribute_name == "POSITION" {
            position_range(values)
        } else {
            (None, None)
        };
        primitive
            .attributes
            .push(model.accessors.push_attribute(GeometryAttribute {
                name: attribute_name.to_owned(),
                buffer,
                offset: 0,
                count: values.len() / 3,
                components: 3,
                component_type: ComponentType::F32,
                normalized: false,
                min,
                max,
            }));
    }

    model.push_mesh(Mesh {
        name,
        primitives: vec![primitive],
        bounds: bounds_of_positions(&geometry.vertices),
        lod_level,
        extras: None,
    })
}

/// Component wise min/max of a flat position buffer.
fn position_range(values: &[f32]) -> (Option<Vec<f64>>, Option<Vec<f64>>) {
    let Some(bounds) = bounds_of_positions(values) else {
        return (None, None);
    };
    (
        Some(bounds.min.iter().map(|v| f64::from(*v)).collect()),
        Some(bounds.max.iter().map(|v| f64::from(*v)).collect()),
    )
}

/// Bounds of a flat position buffer.
fn bounds_of_positions(values: &[f32]) -> Option<Aabb> {
    if values.len() < 3 {
        return None;
    }
    let mut bounds = Aabb::EMPTY;
    for point in values.chunks_exact(3) {
        bounds.push_point([point[0], point[1], point[2]]);
    }
    (!bounds.is_empty()).then_some(bounds)
}

/// What has been translated from the scene graph so far.
///
/// An instance node points at a subtree that is shared rather than copied: the
/// reference reader walks that subtree once per instance, and a viewer expects
/// to see the instantiated shape as many times as the file instantiates it.
/// Every graph position is still translated exactly once, so the shared
/// subtree appears as one [`model::Node`] that both instances refer to — which
/// is also what glTF encodes as a node listed by two parents.
#[derive(Default)]
struct Built {
    /// Graph position to the model node built for it.
    ///
    /// Recorded before the children are walked, so a reference cycle — or a
    /// subtree reached twice — resolves to the node already under way instead
    /// of recursing forever.
    done: HashMap<usize, usize>,
    /// Keep every tier of a range LOD instead of only the finest one.
    all_lods: bool,
    /// How many representations have been added to the model so far.
    ///
    /// A range span compares this before and after walking one of its tiers to
    /// learn whether that tier had anything to draw.
    kept: usize,
}

/// Recursively translate one graph node into a [`model::Node`].
///
/// A part whose layers are rejected by `filter` keeps its node — the graph
/// keeps its shape — but neither its attributes, its geometry nor its children
/// are translated, which is what the reference glTF writer skips as well.
fn build_node(
    graph: &SceneGraph,
    model: &mut Model,
    pos: usize,
    built: &mut Built,
    lod: LodWalk,
    filter: Option<&LayerFilter>,
) -> usize {
    if let Some(&index) = built.done.get(&pos) {
        return index;
    }
    let Some(node) = graph.nodes.get(pos).map(|stored| &stored.node) else {
        return model.push_node(model::Node::default());
    };
    let name = (!node.name().is_empty()).then(|| node.name().to_owned());
    let material = material_of(graph, model, node);

    let mut out = model::Node {
        name: name.clone(),
        kind: Some(node.class_name().to_owned()),
        transform: transform_of(graph, node),
        bounds: node
            .bounds()
            .map(|b| Aabb::new([b[0], b[1], b[2]], [b[3], b[4], b[5]])),
        ..model::Node::default()
    };

    // The key/value stream the late loads of a node point at is where a JT
    // file keeps its metadata: `Name::`, `CAD_MASS::`, `LAYER::`, the layer
    // filters and whatever else the CAD system wrote. `jt::dump` prints that
    // object for parts and meta data only; the viewer shows it for every node,
    // so it travels in `extras` and no exporter emits it. The parsed layer
    // numbers travel next to the raw `LAYER::` string so that a consumer does
    // not have to re-scan the stream to apply a layer filter.
    out.extras = node_extras(graph, node);

    let drawn = match (node, filter) {
        (Node::Part(_), Some(filter)) => filter.keeps(&graph.layers_of(node)),
        _ => true,
    };
    if drawn && (lod.keeps_geometry() || built.all_lods) {
        let level = lod.level();
        for load in node.late_loads() {
            if let Some(geometry) = graph.geometry_for(load) {
                if geometry.vertices.is_empty() {
                    // A file can hand over a representation with no vertices at
                    // all: either it really declares none, or its symbol streams
                    // could not be decoded. The node stays, there is simply
                    // nothing to draw, and a primitive without positions is not
                    // expressible in glTF.
                    tracing::debug!(
                        node = node.name(),
                        "a representation declares no vertices and is left out"
                    );
                    continue;
                }
                let mesh = push_mesh(model, geometry, material, name.clone(), level);
                built.kept += 1;
                out.instances.push(model::Instance {
                    mesh,
                    material,
                    lod_bias: 1.0,
                });
            }
        }
    }

    let index = model.push_node(out);
    built.done.insert(pos, index);
    if !drawn {
        return index;
    }

    let mut children = Vec::new();
    let span = matches!(node, Node::RangeLod(_));
    let mut walk = if span { LodWalk::FIRST } else { lod };
    for child in graph.children_of(node).into_iter().flatten() {
        let before = built.kept;
        children.push(build_node(
            graph,
            model,
            child,
            built,
            walk.for_child(),
            filter,
        ));
        let class_name = graph
            .nodes
            .get(child)
            .map_or("", |stored| stored.node.class_name());
        // A tier contributes when it is the finest one of its span that really
        // has geometry: a CAD file may leave LOD0 empty and store the shape in
        // the next tier, and a consumer displays the part from there.
        walk.next_tier(class_name, built.kept > before);
    }
    if let Some(target) = graph.instance_target(node) {
        children.push(build_node(
            graph,
            model,
            target,
            built,
            walk.for_child(),
            filter,
        ));
    }
    model.nodes[index].children = children;
    index
}

/// Decide which representations a [`build_node`] walk would draw, and load them.
///
/// This mirrors the walk node by node — the same memo for shared subtrees,
/// the same layer filter, the same level of detail rule — but instead of
/// building the model it reads in the shape segments the walk wants to see.
/// The `kept` counter here counts representations that carry vertices, where
/// `build_node` counts the meshes it pushed: the same number, and the same
/// signal a range span uses to learn whether its finest tier had geometry.
///
/// Everything the walk needs from a node is copied out before the graph is
/// mutated, because loading appends to the very table the node lives beside.
fn plan_walk(
    graph: &mut SceneGraph,
    pos: usize,
    built: &mut Built,
    lod: LodWalk,
    filter: Option<&LayerFilter>,
) {
    if built.done.contains_key(&pos) {
        return;
    }
    let Some(node) = graph.nodes.get(pos).map(|stored| &stored.node) else {
        return;
    };
    let drawn = match (node, filter) {
        (Node::Part(_), Some(filter)) => filter.keeps(&graph.layers_of(node)),
        _ => true,
    };
    let loads: Vec<LateLoad> = node.late_loads().to_vec();
    let span = matches!(node, Node::RangeLod(_));
    let children: Vec<usize> = graph.children_of(node).into_iter().flatten().collect();
    let target = graph.instance_target(node);
    built.done.insert(pos, pos);
    if drawn && (lod.keeps_geometry() || built.all_lods) {
        built.kept += graph.load_geometry(&loads);
    }
    if !drawn {
        return;
    }
    let mut walk = if span { LodWalk::FIRST } else { lod };
    for child in children {
        let before = built.kept;
        plan_walk(graph, child, built, walk.for_child(), filter);
        let class_name = graph
            .nodes
            .get(child)
            .map_or("", |stored| stored.node.class_name());
        walk.next_tier(class_name, built.kept > before);
    }
    if let Some(target) = target {
        plan_walk(graph, target, built, walk.for_child(), filter);
    }
}

/// The key/value metadata of a node, as `{"properties": {…}, "layers": […]}`.
///
/// A node without late loads — or whose late loads point at PMI or shape
/// segments rather than meta data — has no properties at all and yields `None`,
/// which keeps the extras of the many plain nodes of a large assembly empty.
/// The pairs are sorted by key so that the same file always produces the same
/// document; `serde_json` is built without `preserve_order` anyway. The
/// `layers` member is only present when the stream carries a `LAYER::` tag,
/// holding the same numbers [`SceneGraph::layers_of`] answers with.
fn node_extras(graph: &SceneGraph, node: &Node) -> Option<serde_json::Value> {
    if node.late_loads().is_empty() {
        return None;
    }
    let stream = handle_late_loads_meta(graph, node.late_loads());
    if stream.is_empty() {
        return None;
    }
    let pairs = key_value_pairs(&stream);
    if pairs.is_empty() {
        return None;
    }
    let properties: BTreeMap<String, String> = pairs.into_iter().collect();
    let mut extras = serde_json::Map::new();
    extras.insert("properties".to_owned(), json!(properties));
    let layers = scan_for_layer(&stream);
    if !layers.is_empty() {
        extras.insert("layers".to_owned(), json!(layers));
    }
    Some(serde_json::Value::Object(extras))
}

/// Where a node sits in the level of detail stack of a range LOD.
///
/// JT does not store the tier of a representation: a range LOD simply lists
/// its children from the finest to the coarsest one. The reference glTF
/// writer numbers them while walking, starting at zero and moving on at every
/// group of that subtree, and drops the shape of anything that is not tier
/// zero. This mirrors that, with one refinement: a coarser tier is kept when
/// no finer tier of the same span had geometry at all, because that is what a
/// consumer displays for such a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LodWalk {
    /// Set below a range LOD, where the tier of a branch matters.
    inside: bool,
    /// Tier of the branch currently being walked.
    level: u32,
    /// Set while the children being walked are the tiers of a range span.
    tiers: bool,
    /// `true` when the representations of this branch belong in the model.
    ///
    /// Tier zero always qualifies, and a coarser one does when no finer tier
    /// of the same span had any geometry to offer. A CAD system may leave the
    /// finest shape of a span empty — the CLA export writes a placeholder LOD0
    /// and puts the tesselation into LOD1 — and a consumer still draws such a
    /// part from its next tier, so dropping it would export nothing.
    keep: bool,
}

impl LodWalk {
    /// Outside of any range LOD, where every representation is kept.
    pub(crate) const ROOT: Self = Self {
        inside: false,
        level: 0,
        tiers: false,
        keep: true,
    };

    /// The first child of a range LOD.
    pub(crate) const FIRST: Self = Self {
        inside: true,
        level: 0,
        tiers: true,
        keep: true,
    };

    /// `true` when the representations of this branch belong in the model.
    #[must_use]
    pub(crate) fn keeps_geometry(self) -> bool {
        self.keep
    }

    /// The tier to record on a mesh, if a range LOD defines one.
    #[must_use]
    pub(crate) fn level(self) -> Option<u32> {
        self.inside.then_some(self.level)
    }

    /// The walk to hand to a child of the node being walked.
    ///
    /// Only the direct children of a range span are its tiers, so a walk stops
    /// counting tiers as soon as it descends into one of them. The reference
    /// counts a group at any depth below the span, which is invisible in every
    /// sample — each of their spans holds a group per tier and a shape under
    /// that group — but it would read a file whose span wraps a whole assembly,
    /// as this library writes one, as an assembly of nothing but coarse tiers.
    #[must_use]
    pub(crate) fn for_child(self) -> Self {
        Self {
            tiers: false,
            ..self
        }
    }

    /// Move past a child of a range span. Only a group counts as a tier, and
    /// only a direct child of the span is one.
    ///
    /// `produced` says whether the tier that was just walked had geometry to
    /// offer. The first tier that does decides for the rest of the span: the
    /// coarser ones are dropped, while an empty tier leaves the next one in.
    pub(crate) fn next_tier(&mut self, class_name: &str, produced: bool) {
        if !self.tiers {
            return;
        }
        if produced {
            self.keep = false;
        }
        if class_name == "Group" {
            self.level += 1;
        }
    }
}

/// The transform described by a node's geometric transform attribute.
///
/// A node without that attribute answers with the identity.
#[must_use]
pub fn transform_of(graph: &SceneGraph, node: &Node) -> Transform {
    graph
        .attributes_of(node)
        .iter()
        .find_map(|attribute| match attribute {
            Attribute::GeometricTransform(attribute) => {
                Some(decompose_transform(&attribute.matrix))
            }
            _ => None,
        })
        .unwrap_or(Transform::IDENTITY)
}

/// The material described by a node's material attribute, appended on demand.
///
/// A file repeats the same colour set on every shape of a part, so an
/// identical material is reused rather than appended again: the plate samples
/// carry the attribute nine or twelve times but describe only two materials.
fn material_of(graph: &SceneGraph, model: &mut Model, node: &Node) -> Option<usize> {
    let source = graph
        .attributes_of(node)
        .iter()
        .find_map(|attribute| match attribute {
            Attribute::Material(attribute) => Some(attribute.clone()),
            _ => None,
        })?;
    Some(model.add_material(to_material(&source)))
}

/// Translate a JT material attribute into a [`PbrMaterial`].
///
/// JT stores a fixed-function colour set rather than a metallic/roughness
/// workflow, so only the diffuse and emissive colours carry over directly. The
/// reference glTF writer pairs them with a fixed metal-free plastic look and
/// double sided geometry, which is what a CAD viewer expects; the shininess it
/// cannot express is kept in [`extras`](PbrMaterial::extras) for a consumer
/// that wants it.
fn to_material(source: &Material) -> PbrMaterial {
    PbrMaterial {
        base_color: Channel::constant(source.diffuse),
        metallic: Channel::constant([METALLIC_FACTOR; 4]),
        roughness: Channel::constant([ROUGHNESS_FACTOR; 4]),
        emissive: Channel::constant(source.emission),
        double_sided: true,
        extras: Some(json!({
            "ambient": source.ambient,
            "specular": source.specular,
            "shininess": source.shininess,
            "reflectivity": source.reflectivity,
        })),
        ..PbrMaterial::default()
    }
}

/// Metallic factor of a JT material, as in the reference glTF writer.
const METALLIC_FACTOR: f32 = 0.2;

/// Roughness factor of a JT material, as in the reference glTF writer.
///
/// The shininess exponent of a JT file cannot be mapped onto roughness
/// directly: the samples all carry a highlight exponent of 128, which as a
/// glTF roughness would be a near mirror and blows the colour out to white
/// under the default lighting of a viewer.
const ROUGHNESS_FACTOR: f32 = 0.8;

/// Split a column-major 4x4 matrix into translation, rotation and scale.
///
/// JT stores the matrix **column major**: the translation lives in the last
/// *column*, at flat indices 12..14, and the element of row `r`, column `c`
/// is at `matrix[4 * c + r]`. Reading the array row major instead yields the
/// transpose, i.e. the inverse rotation — which is why positions still look
/// right while every rotated part spins the wrong way.
#[must_use]
pub fn decompose_transform(matrix: &[f64; 16]) -> Transform {
    let column = |axis: usize| [matrix[4 * axis], matrix[4 * axis + 1], matrix[4 * axis + 2]];
    let length = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();

    let scales = [length(column(0)), length(column(1)), length(column(2))];
    let translation = [matrix[12] as f32, matrix[13] as f32, matrix[14] as f32];
    if scales.contains(&0.0) {
        return Transform {
            translation,
            ..Transform::IDENTITY
        };
    }

    let inverse = [1.0 / scales[0], 1.0 / scales[1], 1.0 / scales[2]];
    let rotation = [
        [
            column(0)[0] * inverse[0],
            column(1)[0] * inverse[1],
            column(2)[0] * inverse[2],
        ],
        [
            column(0)[1] * inverse[0],
            column(1)[1] * inverse[1],
            column(2)[1] * inverse[2],
        ],
        [
            column(0)[2] * inverse[0],
            column(1)[2] * inverse[1],
            column(2)[2] * inverse[2],
        ],
    ];

    Transform {
        translation,
        rotation: to_quaternion(rotation),
        scale: [scales[0] as f32, scales[1] as f32, scales[2] as f32],
    }
}

/// Convert a rotation matrix to an `x, y, z, w` quaternion.
///
/// The result is unit length, which the glTF writer also insists on: a
/// non-normalised quaternion silently scales the geometry it rotates.
fn to_quaternion(m: [[f64; 3]; 3]) -> [f32; 4] {
    let trace = m[0][0] + m[1][1] + m[2][2];
    let (x, y, z, w) = if trace > 0.0 {
        let s = 0.5 / (trace + 1.0).sqrt();
        (
            (m[2][1] - m[1][2]) * s,
            (m[0][2] - m[2][0]) * s,
            (m[1][0] - m[0][1]) * s,
            0.25 / s,
        )
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = 2.0 * (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt();
        (
            0.25 * s,
            (m[0][1] + m[1][0]) / s,
            (m[0][2] + m[2][0]) / s,
            (m[2][1] - m[1][2]) / s,
        )
    } else if m[1][1] > m[2][2] {
        let s = 2.0 * (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt();
        (
            (m[0][1] + m[1][0]) / s,
            0.25 * s,
            (m[1][2] + m[2][1]) / s,
            (m[0][2] - m[2][0]) / s,
        )
    } else {
        let s = 2.0 * (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt();
        (
            (m[0][2] + m[2][0]) / s,
            (m[1][2] + m[2][1]) / s,
            0.25 * s,
            (m[1][0] - m[0][1]) / s,
        )
    };
    [x as f32, y as f32, z as f32, w as f32]
}

#[cfg(test)]
mod tests {
    use super::decompose_transform as decompose;
    use super::*;
    use crate::codec::ByteOrder;
    use crate::jt::object::{
        Deferred, Group, Lod, MetaData, NodeBase, Part, Partition, ProxyMetaData, RangeLod,
        ShapeLodVertex,
    };

    /// The filters of the fixture: `ALL` (declared at slot 001) covers layer 1,
    /// `LAYCUR` (slot 000, so it is the first DECLARED one) only layer 20, and
    /// the file leaves the active one unset.
    const FILTERS: &[u8] = b"LAYERFILTER001::\x00ALL=1,2,256\x00LAYERFILTER000::\x00LAYCUR=20\x00ACTIVELAYERFILTER::\x00\x00";

    /// The same filters, but with one of them named as the active one.
    const ACTIVE_FILTERS: &[u8] =
        b"LAYERFILTER001::\x00ALL=1,2,256\x00LAYERFILTER000::\x00LAYCUR=20\x00ACTIVELAYERFILTER::\x00LAYCUR\x00";

    /// The layer tag of the tagged part of the fixture.
    const TAG: &[u8] = b"LAYER::\x001\x00";

    /// One triangle, enough to make a part contribute a mesh.
    fn geometry() -> LodGeometry {
        LodGeometry {
            indices: vec![0, 1, 2],
            vertices: vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            vertex_count: 3,
            ..LodGeometry::default()
        }
    }

    /// Register the element a late-load property refers to.
    fn register(graph: &mut SceneGraph, property_id: i32, element: Element) {
        graph.loaded_ids.insert(property_id, graph.loaded.len());
        graph.loaded.push(LoadedElement {
            property_id,
            segment: Guid::default(),
            segment_type: 3,
            element,
        });
    }

    /// A hand built scene graph: a root that holds a meta data node, a part
    /// tagged with layer 1 which in turn holds a group, and a part that carries
    /// no layer tag at all.
    ///
    /// `filters` and `tag` are the key/value streams of the meta data node and
    /// of the tagged part; `None` stands for a node without such a stream,
    /// which is how a file with no layer information at all looks.
    fn fixture(filters: Option<&[u8]>, tag: Option<&[u8]>) -> JtFile {
        let mut graph = SceneGraph::default();

        let kids = vec![
            Deferred { object_id: 1 },
            Deferred { object_id: 2 },
            Deferred { object_id: 3 },
        ];
        let root = Partition {
            base: Group {
                children: kids.clone(),
                name: "root".to_owned(),
                ..Group::default()
            },
            file_name: "fixture.jt".to_owned(),
            up_axis: 0,
            flags: 0,
            bounds: [0.0; 6],
            area: 0.0,
            counts: [0; 6],
            untransformed_bounds: None,
            name: "root".to_owned(),
            children: kids,
        };
        graph.nodes.push(StoredNode {
            id: 0,
            node: Node::Partition(root),
        });
        graph.objects.insert(0, ObjectRef::Node(0));

        let mut meta = MetaData {
            name: "MetaData".to_owned(),
            ..MetaData::default()
        };
        if let Some(stream) = filters {
            meta.base.base.late_loads.push(LateLoad {
                property_id: 11,
                guid: Guid::default(),
                segment_type: 3,
                object_id: 1,
            });
            register(
                &mut graph,
                11,
                Element::ProxyMetaData(ProxyMetaData {
                    stream: stream.to_vec(),
                }),
            );
        }
        graph.nodes.push(StoredNode {
            id: 1,
            node: Node::MetaData(meta),
        });
        graph.objects.insert(1, ObjectRef::Node(1));

        let mut tagged = Part {
            name: "tagged.part".to_owned(),
            ..Part::default()
        };
        tagged.base.base.children = vec![Deferred { object_id: 4 }];
        if let Some(stream) = tag {
            tagged.base.base.base.late_loads.push(LateLoad {
                property_id: 12,
                guid: Guid::default(),
                segment_type: 3,
                object_id: 1,
            });
            register(
                &mut graph,
                12,
                Element::ProxyMetaData(ProxyMetaData {
                    stream: stream.to_vec(),
                }),
            );
        }
        tagged.base.base.base.late_loads.push(LateLoad {
            property_id: 13,
            guid: Guid::default(),
            segment_type: 3,
            object_id: 1,
        });
        register(
            &mut graph,
            13,
            Element::ShapeLodVertex(ShapeLodVertex {
                geometry: geometry(),
            }),
        );
        graph.nodes.push(StoredNode {
            id: 2,
            node: Node::Part(tagged),
        });
        graph.objects.insert(2, ObjectRef::Node(2));

        let mut plain = Part {
            name: "plain.part".to_owned(),
            ..Part::default()
        };
        plain.base.base.base.late_loads.push(LateLoad {
            property_id: 14,
            guid: Guid::default(),
            segment_type: 3,
            object_id: 1,
        });
        register(
            &mut graph,
            14,
            Element::ShapeLodVertex(ShapeLodVertex {
                geometry: geometry(),
            }),
        );
        graph.nodes.push(StoredNode {
            id: 3,
            node: Node::Part(plain),
        });
        graph.objects.insert(3, ObjectRef::Node(3));

        graph.nodes.push(StoredNode {
            id: 4,
            node: Node::Group(Group {
                name: "child.group".to_owned(),
                ..Group::default()
            }),
        });
        graph.objects.insert(4, ObjectRef::Node(4));

        graph.root = Some(0);
        JtFile {
            path: PathBuf::from("fixture.jt"),
            header: FileHeader {
                major: 9,
                minor: 5,
                order: ByteOrder::Little,
                toc_offset: 0,
                lsg_guid: Guid::default(),
            },
            toc: Vec::new(),
            lsg: Some(graph),
            offsets: HashMap::new(),
        }
    }

    /// Position of the model node with a given name.
    fn node_index(model: &Model, name: &str) -> usize {
        model
            .nodes
            .iter()
            .position(|node| node.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("the model has no node {name:?}"))
    }

    #[test]
    fn a_filter_only_rejects_parts_that_carry_a_layer_tag() {
        let filter = LayerFilter {
            name: None,
            layers: vec![7],
        };
        assert!(filter.is_active());
        assert!(filter.keeps(&[]), "an untagged part is not affected");
        assert!(filter.keeps(&[7]));
        assert!(!filter.keeps(&[8]));
        assert!(
            LayerFilter::default().keeps(&[8]),
            "an empty filter selects nothing to check"
        );
    }

    /// A file that declares filters but names none of them as the active one
    /// hides nothing — the common Teamcenter case, where the declared filters
    /// are drawing, mass-properties or publication layers.
    #[test]
    fn a_file_that_names_no_active_filter_applies_none() {
        let file = fixture(Some(FILTERS), Some(TAG));
        assert_eq!(
            file.layer_filter(None).expect("the fixture resolves"),
            None,
            "an empty ACTIVELAYERFILTER:: filters nothing"
        );

        let model = file.to_model();
        assert_eq!(model.meshes.len(), 2, "every part survives");
        let extras = model.extras.expect("the model carries extras");
        assert!(
            extras.get("layer_filter").is_none(),
            "no filter means nothing to record"
        );

        // Any of the declared filters can still be asked for by name.
        let all = file
            .layer_filter(Some("ALL"))
            .expect("ALL is declared")
            .expect("ALL is a filter");
        assert_eq!(all.layers, vec![1, 2, 256]);
        let extras = file
            .to_model_with_filter("ALL")
            .expect("ALL is declared")
            .extras
            .expect("extras");
        assert_eq!(extras["layer_filter"]["name"], "ALL");
        assert_eq!(extras["layer_filter"]["layers"], json!([1, 2, 256]));
    }

    /// A file that *does* name an active filter gets exactly that filter, and
    /// the parts it rejects lose their geometry.
    #[test]
    fn the_active_filter_named_by_the_file_drives_the_default() {
        let file = fixture(Some(ACTIVE_FILTERS), Some(TAG));
        let filter = file
            .layer_filter(None)
            .expect("the fixture resolves")
            .expect("the fixture names an active filter");
        assert_eq!(filter.name.as_deref(), Some("LAYCUR"));
        assert_eq!(filter.layers, vec![20]);

        let model = file.to_model();
        assert_eq!(model.meshes.len(), 1, "the tagged part is filtered out");
        let extras = model.extras.expect("the model carries extras");
        assert_eq!(extras["layer_filter"]["name"], "LAYCUR");
        assert_eq!(extras["layer_filter"]["layers"], json!([20]));
    }

    /// The filter an interactive viewer opens the file with is not the filter an
    /// export applies: without an active name the viewer lands on the first
    /// **declared** filter — `LAYERFILTER000`, here `LAYCUR` even though `ALL`
    /// sorts first — while an export keeps every part.
    #[test]
    fn a_viewer_falls_back_to_the_first_declared_filter() {
        let file = fixture(Some(FILTERS), Some(TAG));
        assert_eq!(file.default_layer_filter().as_deref(), Some("LAYCUR"));
        assert_eq!(
            file.layer_filter(None).expect("the fixture resolves"),
            None,
            "the export default still filters nothing"
        );

        let named = fixture(Some(ACTIVE_FILTERS), Some(TAG));
        assert_eq!(named.default_layer_filter().as_deref(), Some("LAYCUR"));

        let bare = fixture(None, Some(TAG));
        assert_eq!(
            bare.default_layer_filter(),
            None,
            "a file without filters has nothing to select"
        );
    }

    /// A CAD export declares its filters, leaves `ACTIVELAYERFILTER::` empty and
    /// names no preferred filter — the viewer default follows the preference
    /// list and picks the declared `FINAL_PART` even though another filter is
    /// declared first, while the export default stays unfiltered as always.
    #[test]
    fn a_preferred_filter_is_the_viewer_default() {
        const PREFERRED: &[u8] = b"LAYERFILTER000::\x00CUTTING_GEO=1,2,256\x00\
                                    LAYERFILTER001::\x00FINAL_PART=20\x00\
                                    ACTIVELAYERFILTER::\x00\x00";

        let file = fixture(Some(PREFERRED), Some(TAG));
        assert_eq!(file.default_layer_filter().as_deref(), Some("FINAL_PART"));
        assert_eq!(
            file.layer_filter(None).expect("the fixture resolves"),
            None,
            "the preference list is a display rule, it never filters an export"
        );

        // The caller can replace the built-in list.
        assert_eq!(
            file.default_layer_filter_with(&["CUTTING_GEO"]).as_deref(),
            Some("CUTTING_GEO")
        );
        assert_eq!(
            file.default_layer_filter_with(&[]).as_deref(),
            Some("CUTTING_GEO"),
            "an empty list keeps the declaration order"
        );
    }

    #[test]
    fn a_filter_drops_the_geometry_of_the_parts_it_rejects() {
        let file = fixture(Some(FILTERS), Some(TAG));
        let model = file
            .to_model_with_filter("LAYCUR")
            .expect("LAYCUR is declared");
        assert_eq!(model.meshes.len(), 1, "only the untagged part is left");

        // The rejected part keeps its node, but loses its mesh and its subtree.
        let dropped = node_index(&model, "tagged.part");
        assert!(model.nodes[dropped].instances.is_empty());
        assert!(model.nodes[dropped].children.is_empty());
        assert_eq!(model.nodes.len(), 4, "the child of that part is gone");

        let all = file.to_model();
        assert_eq!(all.nodes.len(), 5, "the graph keeps its shape");
        let kept = node_index(&all, "tagged.part");
        assert_eq!(all.nodes[kept].instances.len(), 1);
        assert_eq!(all.nodes[kept].children.len(), 1);
    }

    /// A real export declares a dozen filters — publication, wireframe,
    /// mass-properties — and names exactly one of them. Only the named one may
    /// drop a part, no matter which one sorts first.
    #[test]
    fn only_the_filter_named_active_drops_a_part() {
        const TC_FILTERS: &[u8] = b"LAYERFILTER000::\x00Additional Publications=259,260\x00LAYERFILTER001::\x00DMU=257\x00ACTIVELAYERFILTER::\x00DMU\x00";
        let tag: Option<&[u8]> = Some(b"LAYER::\x00257\x00");

        let file = fixture(Some(TC_FILTERS), tag);
        let filter = file
            .layer_filter(None)
            .expect("the fixture resolves")
            .expect("the fixture names DMU active");
        assert_eq!(filter.name.as_deref(), Some("DMU"));
        assert_eq!(
            file.to_model().meshes.len(),
            2,
            "the active filter covers the part"
        );
        assert_eq!(
            file.to_model_with_filter("Additional Publications")
                .expect("the publication filter is declared")
                .meshes
                .len(),
            1,
            "a part on a layer nobody shows loses its geometry"
        );

        // The same file without an active filter keeps everything.
        const NO_ACTIVE: &[u8] = b"LAYERFILTER000::\x00Additional Publications=259,260\x00LAYERFILTER001::\x00DMU=257\x00";
        assert_eq!(
            fixture(Some(NO_ACTIVE), tag).to_model().meshes.len(),
            2,
            "a declared filter that is not active hides nothing"
        );
    }

    #[test]
    fn an_unknown_filter_names_the_ones_that_exist() {
        let file = fixture(Some(FILTERS), Some(TAG));
        let error = file
            .to_model_with_filter("nope")
            .expect_err("nope is not declared");
        let message = error.to_string();
        assert!(
            message.contains("ALL, LAYCUR"),
            "the message has to list the filters: {message}"
        );
    }

    #[test]
    fn a_file_without_layer_information_exports_everything() {
        let file = fixture(None, None);
        let graph = file.lsg.as_ref().expect("the fixture has a graph");
        assert!(graph.layer_info().is_none());
        assert_eq!(file.layer_filter(None).expect("nothing to resolve"), None);
        assert_eq!(file.to_model().meshes.len(), 2);
        assert_eq!(file.to_model_unfiltered().meshes.len(), 2);
        assert_eq!(file.to_model().nodes.len(), 5);
        assert!(
            file.to_model()
                .extras
                .expect("extras")
                .get("layer_filter")
                .is_none(),
            "no filter means nothing to record"
        );

        let error = file
            .layer_filter(Some("ALL"))
            .expect_err("the fixture declares no filter");
        assert!(error.to_string().contains("no layer filters"));
    }

    #[test]
    fn layers_and_filters_come_from_the_key_value_streams() {
        let file = fixture(Some(FILTERS), Some(TAG));
        let graph = file.lsg.as_ref().expect("the fixture has a graph");

        let info = graph
            .layer_info()
            .expect("the meta data node declares filters");
        assert_eq!(info.active, "");
        assert_eq!(
            info.filters.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["ALL", "LAYCUR"]
        );
        assert_eq!(info.filters["LAYCUR"], vec![20]);

        assert_eq!(
            graph.layers_of(graph.node_at(2).expect("the tagged part")),
            vec![1]
        );
        assert!(
            graph
                .layers_of(graph.node_at(3).expect("the untagged part"))
                .is_empty()
        );
    }

    #[test]
    fn a_nodes_key_value_stream_travels_in_its_extras() {
        let file = fixture(Some(FILTERS), Some(TAG));
        let model = file.to_model();

        let meta = node_index(&model, "MetaData");
        let extras = model.nodes[meta].extras.as_ref().expect("meta data extras");
        let properties = &extras["properties"];
        assert_eq!(properties["LAYERFILTER001::"], "ALL=1,2,256");
        assert_eq!(properties["LAYERFILTER000::"], "LAYCUR=20");
        assert_eq!(properties["ACTIVELAYERFILTER::"], "");

        let tagged = node_index(&model, "tagged.part");
        let extras = model.nodes[tagged]
            .extras
            .as_ref()
            .expect("the tagged part extras");
        assert_eq!(extras["properties"]["LAYER::"], "1");

        // A node whose only late load is a shape has no metadata to report.
        let plain = node_index(&model, "plain.part");
        assert!(model.nodes[plain].extras.is_none());
        assert!(
            model.nodes[0].extras.is_none(),
            "the root has no late loads"
        );
    }

    /// A node tagged with `LAYER::` also carries the parsed layer numbers,
    /// so a consumer can apply a filter without scanning the stream again.
    #[test]
    fn the_layer_tag_of_a_node_travels_in_its_extras() {
        let file = fixture(Some(FILTERS), Some(TAG));
        let model = file.to_model();

        let tagged = node_index(&model, "tagged.part");
        let extras = model.nodes[tagged]
            .extras
            .as_ref()
            .expect("the tagged part extras");
        assert_eq!(extras["layers"], json!([1]));

        // The meta data node declares filters but carries no layer tag itself.
        let meta = node_index(&model, "MetaData");
        let extras = model.nodes[meta].extras.as_ref().expect("meta data extras");
        assert!(extras.get("layers").is_none());
    }

    /// The unfiltered all-levels-of-detail model keeps every part even when
    /// the file names an active filter, which is what a viewer needs to be
    /// able to switch the filter after the file was loaded.
    #[test]
    fn an_unfiltered_all_lods_model_keeps_every_part() {
        let file = fixture(Some(ACTIVE_FILTERS), Some(TAG));
        assert_eq!(
            file.to_model().meshes.len(),
            1,
            "the active filter drops the tagged part"
        );
        assert_eq!(
            file.to_model_with_all_lods().meshes.len(),
            1,
            "loading every LOD does not lift the filter"
        );

        let model = file.to_model_unfiltered_with_all_lods();
        assert_eq!(model.meshes.len(), 2, "nothing filtered, nothing dropped");
        assert_eq!(model.nodes.len(), 5, "the graph keeps its shape");
        let extras = model.extras.expect("the model carries extras");
        assert!(
            extras.get("layer_filter").is_none(),
            "no filter means nothing to record"
        );
    }

    #[test]
    fn a_transform_attribute_yields_a_unit_quaternion() {
        // A quarter turn about Z, stored column major: the first three groups of
        // four are the matrix *columns*, and the translation is the last column.
        // The quaternion has to be normalised, or the glTF writer scales the
        // geometry it rotates.
        let matrix = [
            0.0, 1.0, 0.0, 0.0, //
            -1.0, 0.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            4.0, 5.0, 6.0, 1.0,
        ];
        let transform = decompose(&matrix);
        assert_eq!(transform.translation, [4.0, 5.0, 6.0]);
        assert_eq!(transform.scale, [1.0, 1.0, 1.0]);
        let [x, y, z, w] = transform.rotation;
        let norm = (x * x + y * y + z * z + w * w).sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "not unit length: {norm}");
        let half_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        assert!((z - half_sqrt2).abs() < 1e-6, "wrong sine: {z}");
        assert!((w - half_sqrt2).abs() < 1e-6, "wrong cosine: {w}");
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6, "off axis: {x} {y}");

        // The identity matrix, which takes the trace branch, stays identity.
        let identity = [
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ];
        assert_eq!(decompose(&identity).rotation, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn a_column_major_matrix_is_not_read_as_its_transpose() {
        // A quarter turn about X is asymmetric, so it tells a matrix apart from
        // its transpose — the symmetric cases above cannot. Reading JT's flat
        // array row major would return the inverse rotation here and every
        // rotated part in `SampleJT_Server.jt` spins the wrong way.
        //
        // R = rot_x(90) = [[1,0,0],[0,0,-1],[0,1,0]] stored as its columns.
        let matrix = [
            1.0, 0.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, -1.0, 0.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ];
        let transform = decompose(&matrix);
        let [x, y, z, w] = transform.rotation;
        let half_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        let flipped = -half_sqrt2;
        assert!(
            (x - half_sqrt2).abs() < 1e-6,
            "wrong sine about X: {x} (a transposed read gives {flipped})"
        );
        assert!((w - half_sqrt2).abs() < 1e-6, "wrong cosine: {w}");
        assert!(y.abs() < 1e-6 && z.abs() < 1e-6, "off axis: {y} {z}");

        // The screw placement of `opening_protection_plate1_jt9.5.json` verbatim:
        // an unrotated instance moved to y = -25. The translation is the last
        // column, so this also pins the offset the transpose bug leaves intact.
        let screw = [
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, -25.0, 15.0, 1.0,
        ];
        let transform = decompose(&screw);
        assert_eq!(transform.translation, [0.0, -25.0, 15.0]);
        assert_eq!(transform.rotation, [0.0, 0.0, 0.0, 1.0]);

        // A quarter turn about Y, again asymmetric: the columns are the images
        // of the axes, so the first column is +X rotated into +Z.
        let turned = [
            0.0, 0.0, -1.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            1.0, 0.0, 0.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ];
        let transform = decompose(&turned);
        let [x, y, z, w] = transform.rotation;
        assert!(x.abs() < 1e-6 && z.abs() < 1e-6, "off axis: {x} {z}");
        assert!((y - half_sqrt2).abs() < 1e-6, "wrong sine about Y: {y}");
        assert!((w - half_sqrt2).abs() < 1e-6, "wrong cosine: {w}");
    }

    #[test]
    fn a_scaled_transform_scales_its_columns_not_its_rows() {
        // The inch-to-millimetre assemblies of `SampleJT_Server.jt` combine a
        // uniform scale with a rotation; the scale has to come off the column
        // lengths so the rotation stays orthogonal.
        let scale = 1.0 / 25.4;
        let matrix = [
            0.0, scale, 0.0, 0.0, //
            -scale, 0.0, 0.0, 0.0, //
            0.0, 0.0, scale, 0.0, //
            1.0, 2.0, 3.0, 1.0,
        ];
        let transform = decompose(&matrix);
        for axis in 0..3 {
            assert!(
                (transform.scale[axis] - scale as f32).abs() < 1e-6,
                "wrong scale: {:?}",
                transform.scale
            );
        }
        assert_eq!(transform.translation, [1.0, 2.0, 3.0]);
        let [x, y, z, w] = transform.rotation;
        let half_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        assert!((z - half_sqrt2).abs() < 1e-6, "wrong sine: {z}");
        assert!((w - half_sqrt2).abs() < 1e-6, "wrong cosine: {w}");
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6, "off axis: {x} {y}");
    }

    #[test]
    fn a_representation_without_vertices_keeps_its_node_but_has_no_mesh() {
        // `SampleJT_Server.jt` declares shapes that carry no vertices at all.
        // Such a representation cannot become a glTF primitive — that format
        // needs a POSITION attribute in every one — so it is left out while the
        // node that holds it stays where the scene graph put it.
        let mut file = fixture(None, None);
        for loaded in &mut file.lsg.as_mut().unwrap().loaded {
            if loaded.property_id == 14 {
                loaded.element = Element::ShapeLodVertex(ShapeLodVertex::default());
            }
        }

        let model = file.to_model();
        assert_eq!(model.meshes.len(), 1);
        assert_eq!(model.meshes[0].name.as_deref(), Some("tagged.part"));

        let plain = node_index(&model, "plain.part");
        assert!(model.nodes[plain].instances.is_empty());
        assert_eq!(model.nodes[plain].kind.as_deref(), Some("Part"));
    }

    /// A root that holds one range LOD with one group per tier, each holding a
    /// part whose representation is `fine` and `coarse`.
    fn span_fixture(fine: LodGeometry, coarse: LodGeometry) -> JtFile {
        let mut graph = SceneGraph::default();

        let root_kids = vec![Deferred { object_id: 1 }];
        let root = Partition {
            base: Group {
                children: root_kids.clone(),
                name: "root".to_owned(),
                ..Group::default()
            },
            file_name: "span.jt".to_owned(),
            up_axis: 0,
            flags: 0,
            bounds: [0.0; 6],
            area: 0.0,
            counts: [0; 6],
            untransformed_bounds: None,
            name: "root".to_owned(),
            children: root_kids,
        };
        graph.nodes.push(StoredNode {
            id: 0,
            node: Node::Partition(root),
        });
        graph.objects.insert(0, ObjectRef::Node(0));

        let span_kids = vec![Deferred { object_id: 2 }, Deferred { object_id: 4 }];
        let span = RangeLod {
            base: Lod {
                base: Group {
                    children: span_kids.clone(),
                    name: "span".to_owned(),
                    ..Group::default()
                },
                limits: vec![0.0, 100.0],
                signal: 0.0,
                name: "span".to_owned(),
            },
            limits: vec![0.0, 100.0],
            center: [0.0; 3],
            name: "span".to_owned(),
        };
        graph.nodes.push(StoredNode {
            id: 1,
            node: Node::RangeLod(span),
        });
        graph.objects.insert(1, ObjectRef::Node(1));

        for (id, tier, geometry, property_id) in
            [(2_i32, "fine", fine, 21_i32), (4, "coarse", coarse, 22)]
        {
            let shape = id + 1;
            let kids = vec![Deferred { object_id: shape }];
            let holder = Group {
                base: NodeBase::default(),
                children: kids,
                name: tier.to_owned(),
            };
            graph.nodes.push(StoredNode {
                id,
                node: Node::Group(holder),
            });
            graph.objects.insert(id, ObjectRef::Node(id as usize));

            let mut part = Part {
                name: format!("{tier}.part"),
                ..Part::default()
            };
            part.base.base.base.late_loads.push(LateLoad {
                property_id,
                guid: Guid::default(),
                segment_type: 3,
                object_id: 1,
            });
            register(
                &mut graph,
                property_id,
                Element::ShapeLodVertex(ShapeLodVertex { geometry }),
            );
            graph.nodes.push(StoredNode {
                id: shape,
                node: Node::Part(part),
            });
            graph.objects.insert(shape, ObjectRef::Node(shape as usize));
        }

        graph.root = Some(0);
        JtFile {
            path: PathBuf::from("span.jt"),
            header: FileHeader {
                major: 9,
                minor: 5,
                order: ByteOrder::Little,
                toc_offset: 0,
                lsg_guid: Guid::default(),
            },
            toc: Vec::new(),
            lsg: Some(graph),
            offsets: HashMap::new(),
        }
    }

    #[test]
    fn a_span_keeps_the_finest_tier_that_has_geometry() {
        // The usual case: the first tier carries the shape, the coarse ones are
        // dropped, and the mesh records which tier it came from.
        let file = span_fixture(geometry(), geometry());
        let model = file.to_model();
        assert_eq!(model.meshes.len(), 1);
        assert_eq!(model.meshes[0].name.as_deref(), Some("fine.part"));
        assert_eq!(model.meshes[0].lod_level, Some(0));
        assert_eq!(file.to_model_with_all_lods().meshes.len(), 2);
    }

    #[test]
    fn an_empty_finest_tier_falls_through_to_the_next_one() {
        // A CAD export can leave the LOD0 shape of a span empty and store the
        // tesselation in the next tier (the CLA export does this for hundreds of
        // parts). Dropping every tier but the first would export nothing, while
        // a consumer displays the part from the tier that actually has vertices.
        let file = span_fixture(LodGeometry::default(), geometry());
        let model = file.to_model();
        assert_eq!(model.meshes.len(), 1);
        assert_eq!(model.meshes[0].name.as_deref(), Some("coarse.part"));
        assert_eq!(model.meshes[0].lod_level, Some(1));

        // The nodes of both tiers are still there, empty or not.
        for name in ["span", "fine", "coarse", "fine.part", "coarse.part"] {
            assert!(
                model
                    .nodes
                    .iter()
                    .any(|node| node.name.as_deref() == Some(name)),
                "the model lost the node {name:?}"
            );
        }
    }
}
