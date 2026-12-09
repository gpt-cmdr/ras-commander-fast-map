//! RAS Mapper's effective terrain of a registered multi-source terrain,
//! without HEC-RAS (`rasmapper-effective-terrain/2`).
//!
//! Reproduces the float32 grid that `RasTerrain.export_rasmapper_terrain()`
//! obtains from RasMapperLib (HEC-RAS 7.0.1) for an unmodified terrain, from
//! the terrain's own source TIFFs and level-0 tile masks by default. The rule below
//! describes that exported output; its qualification on real HEC-RAS 7.0.1
//! exports is recorded in `method_record`.
//!
//! The rule follows RasMapperLib's export path as established by an
//! interoperability study of HEC-RAS 7.0.1 (prose findings only; no vendor
//! code is used or copied):
//!
//! 1. **Output lattice.** The export is written in 256 x 256 tiles. The tile
//!    pitch and each tile's pixel size are recomputed from tile extents, and
//!    pixel centres are `tile_min + pixel * (i + 0.5)` within each tile.
//!    The default cell size is the finest source's extent-derived cell size
//!    (extent width / columns or height / rows, whichever is larger), not
//!    its GeoTIFF cell size.
//! 2. **Render blocks.** A source is sampled by render block: the quad
//!    between four adjacent source cell centres, grouped in 256 x 256 block
//!    tiles that start half a cell inside the source extent. The block and
//!    its binary32 fractions follow the same recomputed tile geometry; a
//!    pixel centre that coincides with a source cell centre is assigned by
//!    that arithmetic, not by a tolerance.
//! 3. **Validity.** A block answers only when bit 0 of the terrain-HDF tile
//!    `Mask` byte for the sampled level is set (all four corners valid and the block owned by
//!    this source; terrain creation clears blocks under higher-priority
//!    sources). Sources are tried in priority order; the first to answer a
//!    pixel wins.
//! 4. **Value.** The block is split along both diagonals into four
//!    triangles. Arithmetic is binary64 on the binary32 corner values and
//!    fractions, with the block-centre term held in binary32.
//! 5. **Export TIN (gap fill).** After sampling, every 256-pixel output tile
//!    triangulates the edges of valid render blocks that border off blocks
//!    (all sources, within a two-block halo), deletes triangles on the data
//!    side and triangles wider or taller than 2.0001 cells, and rasterizes
//!    the rest over the tile, overwriting sampled values (`export_tin`).
//!    One-cell gaps between valid blocks and source seams are bridged. The
//!    terrain HDF's stored `Stitch TIN` does not participate in the base
//!    export. The request's `stitch_tin` is accepted and validated for schema
//!    compatibility; only the terrain profiler of modifications that sample
//!    the terrain (`terrain_profile`) or the explicit boundary sampler uses it.
//!
//! Values are held in binary32 through the export TIN and the terrain
//! modifications, and rounded to the nearest 1/32 (ties to even) once at the
//! end, as RAS Mapper's TIFF writer does.
//!
//! Terrain modifications (schema 2) are applied after the mosaic by
//! `terrain_mods`; unqualified modification forms are refused.
//!
//! **Experimental coarse export** (schema 2). With `downsample_factor` set
//! to 2, 4 or 8 the engine derives the grid from the original sources and
//! optional requested extent. Each `sources[].base_overview` supplies that
//! source's selected TIFF overview and matching HDF tile mask. Overviews use
//! the original northwest origin and nominal power-of-two spacing, including
//! partial edge cells. Base render blocks and export TIN use the selected level.
//! Terrain-sampled polygon boundaries use level 0 for every source. The
//! older explicit-grid form remains available for full single-source exports.
//!
//! **Stored-map basis** (opt-in `basis: "stored_map"`). RAS Mapper's export
//! and RAS Mapper's stored maps do not read the same terrain. The export
//! rule above samples render blocks, so a source's last cell row and column
//! (their centres are the far edges of the last blocks) are never answered,
//! and it rounds to 1/32. RAS Mapper writes stored maps per terrain source on
//! that source's own grid, from the source's own cell values, with the
//! modifications applied unrounded. With `basis: "stored_map"` the engine
//! writes that terrain for a single-source terrain:
//!
//! 1. the source TIFF's cells, on its own GeoTIFF grid (no render blocks, no
//!    export TIN; a source nodata or NaN cell is nodata);
//! 2. the modifications, rasterized exactly as for the export (same lattice,
//!    same rules, binary32 combination);
//! 3. no 1/32 rounding.
//!
//! Without modifications this is the source TIFF bit for bit, i.e. the
//! terrain that the qualified source-TIFF mapping route already uses.
//! Several sources on one lattice (same cell size, origins whole cells apart)
//! compose as RAS Mapper's stored maps do (`rasmapper-stored-map-composition/2`,
//! see `stored_map_multi`). Sources on different lattices, an explicit `grid`
//! or `extent`, and a single source the lattice does not cover cell for cell
//! are refused.
use crate::{
    MapError,
    export_tin::{self, BlockLattice, BlockSource, TileGrid},
    model::{self, CrsIdentity, NodataPolicy, QueryConvention},
    terrain::NativeTerrain,
};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::Instant,
};

pub const METHOD_ID: &str = "rasmapper-effective-terrain/2";
/// The earlier unmodified-terrain rule. Schema 1 requests now run the /2
/// rule and report /2.
pub const METHOD_ID_V1: &str = "rasmapper-effective-terrain/1";
pub const SCHEMA: &str = "ras-commander-effective-terrain-request/2";
pub const SCHEMA_V1: &str = "ras-commander-effective-terrain-request/1";
/// Nodata of the written terrain, as in RAS Mapper's export.
pub const NODATA: f32 = -9999.0;
const TILE: usize = 256;
const TILE_PERIMETER_VALUES: usize = TILE * 2 + 1;
const TILE_PERIMETER_BYTES: usize = TILE_PERIMETER_VALUES * size_of::<f32>();

/// A raw little-endian array file staged by the caller.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArrayFile {
    pub path: String,
    pub dtype: String,
    pub shape: Vec<usize>,
}

/// One registered source, in priority order (highest first).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// The source's float32 terrain TIFF as written by RAS Mapper.
    pub path: String,
    /// Level-0 tile mask (`Terrain/<source>/0/Mask`), `|u1` `[tiles, 65536]`,
    /// tiles row-major over the source raster.
    pub mask: ArrayFile,
    /// Caller-verified CRS identity of this source when its stored WKT text
    /// differs from the first source's but the caller has proven the CRSs
    /// equal, or has verified that RAS Mapper draws the source on the
    /// session grid unchanged although its EPSG code differs (corpus L:
    /// NAD83(2011) in a NAD83 terrain). Default: the request's
    /// `crs_identity`.
    #[serde(default)]
    pub crs_identity: Option<CrsIdentity>,
    /// Optional materialized native overview for the export base. The original
    /// source and its level-0 mask still supply terrain-sampled boundaries.
    #[serde(default)]
    pub base_overview: Option<BaseOverview>,
}

/// The caller-materialized native TIFF overview paired with its same-level
/// RAS Mapper ownership mask. The caller verifies the registered provenance.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseOverview {
    pub path: String,
    pub mask: ArrayFile,
    /// Registered tile halos, `<f4` `[tiles, 513]`, east edge then south edge.
    #[serde(default)]
    pub perimeter: Option<ArrayFile>,
    /// Defaults to the level-0 source identity, then the request identity.
    #[serde(default)]
    pub crs_identity: Option<CrsIdentity>,
}

/// `Terrain/Stitch TIN Points` (`<f8` `[n, 4]`: x, y, z, cell size) and
/// `Terrain/Stitch TIN Triangles` (`<i4` `[m, 3]`). Accepted for request
/// compatibility and for experimental terrain-sampled polygon boundaries.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StitchTin {
    pub points: ArrayFile,
    pub triangles: ArrayFile,
}

/// Output lattice: north-up, square cells.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Grid {
    pub origin_x: f64,
    pub origin_y: f64,
    pub cell_size: f64,
    pub width: usize,
    pub height: usize,
}

impl Grid {
    pub fn transform(&self) -> [f64; 6] {
        [
            self.origin_x,
            self.cell_size,
            0.0,
            self.origin_y,
            0.0,
            -self.cell_size,
        ]
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub stitch_tin: Option<StitchTin>,
    /// EPSG code of the sources and the output. 0 or absent with `crs_geokeys`.
    #[serde(default)]
    pub epsg: u32,
    /// The output CRS as verbatim GeoKey tags, for a CRS without an EPSG code
    /// (see [`crate::crs`]). Sources are identified by `crs_identity`.
    #[serde(default)]
    pub crs_geokeys: Option<crate::crs::GeoKeys>,
    pub crs_identity: CrsIdentity,
    /// Explicit lattice. Default: the finest source's lattice over `extent`.
    #[serde(default)]
    pub grid: Option<Grid>,
    /// `[xmin, ymin, xmax, ymax]`, snapped outward to the lattice. Default:
    /// the union of the source extents.
    #[serde(default)]
    pub extent: Option<[f64; 4]>,
    /// Experimental native export factor. The output frame comes from the
    /// original source registration and optional extent. Overview descriptors
    /// select the base per source. Polygon sampling still uses level zero.
    #[serde(default)]
    pub downsample_factor: Option<usize>,
    /// Number of modification layers in the terrain HDF. Schema 1: must be 0.
    /// Schema 2: must equal `modification_layers.len()`, so a caller cannot
    /// drop a layer silently.
    pub modifications: usize,
    /// Schema 2: every modification layer of the terrain (see `terrain_mods`).
    #[serde(default)]
    pub modification_layers: Vec<crate::terrain_mods::Layer>,
    /// Opt in to experimental terrain-sampled polygon boundaries on the
    /// export basis. Applies only where release rules require terrain sampling.
    #[serde(default)]
    pub sample_terrain_boundaries: bool,
    /// Center two-step elevation differences between legal cocircular
    /// diagonals of the export gap-fill TIN. Applies before modifications.
    /// Omitted: enabled for export and disabled for stored-map requests.
    #[serde(default)]
    pub center_export_tin_ties: Option<bool>,
    /// Experimental single-worker segment order for a level-zero export.
    /// The hash type ID must come from the measured native helper process.
    #[serde(default)]
    pub serial_export_tin_hash_type_id: Option<u32>,
    /// HEC-RAS release whose terrain rules to follow (omitted: the
    /// 7.0.1 rule). One of the labels in
    /// [`crate::terrain_mods::HECRAS_VERSIONS`]; any other label is refused
    /// before any read.
    #[serde(default)]
    pub hecras_version: Option<String>,
    /// Which RAS Mapper terrain to write: `"export"` (default; the terrain
    /// export) or `"stored_map"` (the terrain RAS Mapper's stored maps use;
    /// see the module docs). Older engines refuse the field.
    #[serde(default)]
    pub basis: Option<String>,
    pub threads: usize,
    pub max_working_bytes: u64,
}

/// The terrain a request asks for (`Request::basis`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// RAS Mapper's terrain export (the default).
    Export,
    /// The terrain of RAS Mapper's stored maps.
    StoredMap,
}

pub const BASIS_EXPORT: &str = "export";
pub const BASIS_STORED_MAP: &str = "stored_map";
/// Rule identifier of the stored-map basis, reported beside the method ID.
pub const STORED_MAP_RULE_ID: &str = "rasmapper-stored-map-terrain/1";
const OVERVIEW_ORDER_RULE: &str = "rasmapper-registered-overview-segment-order/1";
const SERIAL_ORDER_RULE: &str = "rasmapper-native-serial-segment-order/1";
const LEGACY_EDGE_RULE: &str = "rasmapper-export-tin-legacy-edge/1";

impl Basis {
    pub fn parse(v: Option<&str>) -> Result<Self, MapError> {
        match v {
            None | Some(BASIS_EXPORT) => Ok(Basis::Export),
            Some(BASIS_STORED_MAP) => Ok(Basis::StoredMap),
            Some(o) => Err(invalid(format!(
                "basis must be {BASIS_EXPORT:?} or {BASIS_STORED_MAP:?}, not {o:?}"
            ))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Basis::Export => BASIS_EXPORT,
            Basis::StoredMap => BASIS_STORED_MAP,
        }
    }
}

pub fn method_record() -> Value {
    let stored_map_multi_source = json!({
        "composition_rule_id": STORED_MAP_COMPOSITION_ID,
        "legacy_composition_rule_id": LEGACY_STORED_MAP_COMPOSITION_ID,
        "rule": "sources on one lattice (same cell size, origins whole cells apart) drawn in priority order, each over the ones before it; a lower source's cell is hidden under the 8-connected interior of any higher-priority source, and on a higher source's edge ring unless the cell is in the lower source's own interior; the 7.0.1 rule family clamps the neighborhood at the outer lattice bounds; then the modifications on the lattice, unrounded",
        "known_differences": "RAS Mapper composes per-source depth maps: on a seam cell where the lower-priority source is dry and the higher-priority source is wet, its VRT shows the higher-priority source's depth, which one terrain cannot hold (66 + 26 pixels in the qualification, all on seams)",
        "qualified": "Helena split into three aligned sources (3,000 + 1,877 + 3,000 columns, one with a nodata hole; HEC-RAS 7.0.1 CreateTerrain; Middle Cahaba p01 Max, horizontal; RAS Mapper 7.0.1 stored maps and their VRT): see the release notes",
        "refused": "sources with different cell sizes or origins off the lattice"
    });
    let mut record = json!({
        "method_id": METHOD_ID,
        "request_schema": SCHEMA,
        "request_schemas": [SCHEMA_V1, SCHEMA],
        "reference": "RasTerrain.export_rasmapper_terrain(downsample_factor=1, rasterize_modifications=False) for schema 1; rasterize_modifications=True with modification_layers (schema 2); HEC-RAS 7.0.1, or another release named by hecras_version (see hecras_versions)",
        "hecras_versions": crate::terrain_mods::hecras_versions_record(),
        "receipt_method_id": "rasmapper-effective-terrain/2 for both request schemas: schema 1 (no modifications) is still accepted, but its values follow the /2 rule, which differs numerically from /1 engines",
        "modifications": crate::terrain_mods::method_record(),
        "supported_forms": crate::terrain_mods::forms_record(),
        "export_base_overview": {"field": "base_overview", "scope": "single-source", "qualified": false},
        "export_downsampling": {"request_field": "downsample_factor", "factors": [2, 4, 8], "perimeter_field": "perimeter", "qualified": false},
        "lattice": "finest source by extent-derived cell size (ties: priority), union of source extents snapped outward; or a supplied grid. downsample_factor coarsens the source-derived grid, while the legacy base_overview form uses an explicit grid covering one level-0 extent. Pixel centres follow the export's 256-pixel tiles with recomputed tile pitch and pixel size",
        "order": "sources in priority order, first to answer wins; then the per-tile export TIN overwrites the pixels it covers",
        "source_test": "render block (quad between four source cell centres, 256-block tiles half a cell inside the source extent) located with recomputed tile geometry; the block answers when bit 0 of the mask byte at the sampled level is set (level 0 by default)",
        "interpolation": "four triangles on both block diagonals; binary32 fractions and corners, binary64 arithmetic, block-centre term held in binary32",
        "export_tin": "per 256-pixel output tile: edges of valid render blocks with off neighbours (mask bits 1-4) from every source the tile visits (two-block halo), each source's segments stable-sorted by a signed endpoint hash (type id 7 for the original order, or the recorded registered-overview order) with equal-hash order modelled as 8 range partitions per block tile; constrained Delaunay TIN (merge tolerance min(0.01, 0.1 x smallest cell)); triangles touching the super polygon, wider or taller than 2.0001 x largest cell, or on the data side of a segment are deleted; the rest rasterized over the tile (inclusive edge functions, binary64 stepping, later triangles win), then rounded like every value. One-cell gaps and source seams are bridged",
        "stitch_tin": "the terrain HDF's stored stitch TIN: not used by the export mosaic; used by RAS Mapper's terrain profiler when a modification samples the unmodified terrain (boundary elevations without a stored profile or perimeter control point, ground lines without a profile) or when experimental boundary sampling is requested",
        "terrain_sampled_boundaries": {
            "request_field": "sample_terrain_boundaries",
            "schema": SCHEMA, "basis": BASIS_EXPORT, "qualified": false
        },
        "export_tin_ties": {
            "request_field": "center_export_tin_ties", "basis": BASIS_EXPORT,
            "default": true,
            "rule": "center-two-step-cocircular-diagonals/1",
            "qualification": "experimental; a two-step span has a midpoint within one 1/32 step in raster elevation units"
        },
        "export_tin_registered_overview_order": {
            "rule_id": OVERVIEW_ORDER_RULE, "request_field": "hecras_version",
            "releases": ["6.6", "7.0.1"], "default_release": "7.0.1",
            "scope": "schema 2 export with at least one registered base_overview"
        },
        "export_tin_serial_order": {
            "rule_id": SERIAL_ORDER_RULE, "request_field": "serial_export_tin_hash_type_id",
            "releases": ["6.6", "7.0.1"], "scope": "schema 2 level-zero export",
            "hash_type_id": "measured in the native helper process", "qualified": false
        },
        "export_tin_legacy_edges": {
            "rule_id": LEGACY_EDGE_RULE, "request_field": "hecras_version",
            "release": "6.6", "basis": BASIS_EXPORT, "scope": "single-source-level-zero"
        },
        "rounding": "binary32, then nearest 1/32 with ties to even",
        "nodata": NODATA,
        "qualified": {
            "real terrains B1-B4 (HEC-RAS 7.0.1, 1-2 sources, 254.7M valid px each, modifications off, whole terrain vs export a)": "B3 bit-identical; B4 1 pixel nodata where the export is valid; B1 and B2 1 such pixel plus 2 pixels valid where the export is nodata; 0 value differences on all four",
            "real terrain A (HEC-RAS 7.0.1, 5 sources, 164.3M valid px, modifications off)": "0 mask differences; 354 value differences vs export a and 406 vs export b (the two exports differ on 160 px); all inside export-TIN gap fills",
            "synthetic HEC-RAS 7.0.1 terrains T1-T5 (1-3 sources, one export each)": "valid mask identical on all five; values: T1 identical, T2 and T4 2 px, T3 and T5 4 px (max 1.53 ft), all in export-TIN gap fills",
            "BaldEagleCrkMulti2D Terrain50 (2 sources, 20 ft + 36.5 ft)": "not re-run since the render-block rule"
        },
        "known_differences": "inside export-TIN gap fills: the order of equally hashed segments comes from RAS Mapper's parallel collection and its hash seed varies by process. This can decide cocircular Delaunay ties. The modeled parallel path uses fixed type identities and 8 range partitions, including the measured registered-overview context for 6.6 and 7.0.1. The serial path uses the supplied measured type identity and one collection worker. On terrain A another seed order (type id 23) leaves 82 value differences in an independent prototype. RAS Mapper's own parallel exports disagree on some of these pixels",
        "refused": "modification forms listed in modifications.refused, non-float32/rotated/non-square sources, sources in different CRSs (unless the caller pins a source's WKT hash with crs_identity caller_verified_wkt: RAS Mapper draws such a source on the session grid as it is)",
        "bases": [BASIS_EXPORT, BASIS_STORED_MAP],
        "default_basis": BASIS_EXPORT,
        "stored_map": {
            "rule_id": STORED_MAP_RULE_ID,
            "request_field": "basis = stored_map (request schema 1 or 2)",
            "reference": "RAS Mapper's stored maps (Depth/WSE written per terrain source on that source's grid), HEC-RAS 7.0.1",
            "rule": "the single source's own cells on its GeoTIFF grid (source nodata or NaN is nodata; no render blocks, no export TIN); then the modifications rasterized and combined exactly as for the export, on the export lattice, which covers the source cell for cell; no 1/32 rounding",
            "why": "the export never answers a source's last cell row and column (no render block lies below or right of their centres) and rounds every value to 1/32; RAS Mapper's stored maps use those cells and the unrounded modification values",
            "unmodified": "bit-identical to the source TIFF (the source-TIFF mapping route's terrain)",
            "refused": "an explicit grid or extent; one source: a lattice that does not match the source's cell count and origin; several sources: a source whose cell size or origin is not on the lattice (RAS Mapper writes each source's map on its own grid)",
            "multi_source": stored_map_multi_source,
            "qualified": {
                "Helena (1 source, 4877 x 4877 at 3.28 ft, ESRI:102630; Middle Cahaba p01 Max, sloping; RAS Mapper stored maps)": "HEC-RAS 7.0.1 and 6.6, two channel ground lines (SetIfLower): stored-map Depth equals float32(WSE - terrain) on all 7,506,407 wet pixels (the export basis: 2,341 wet pixels nodata, all in the source's last row and column, and 1,460 Depth mismatches up to 1/64 ft, all modified pixels); unmodified: bit-identical to the source TIFF; fast-map Depth/WSE mapped on it: 0 mask differences, 1 WSE/Depth value at 3.05e-5 ft (as on the source-TIFF route)"
            }
        }
    });
    crate::crs::advertise(&mut record);
    record
}

impl Request {
    /// The output CRS: `epsg`, or `crs_geokeys` (validated).
    pub fn output_crs(&self) -> Result<crate::crs::OutputCrs, MapError> {
        crate::crs::OutputCrs::resolve(self.epsg, self.crs_geokeys.as_ref())
    }
}

fn checked_bytes(width: usize, height: usize, element: usize) -> Result<u64, MapError> {
    width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(element))
        .filter(|n| *n <= isize::MAX as usize)
        .map(|n| n as u64)
        .ok_or_else(|| MapError::Budget("allocation size overflows address space".into()))
}

fn invalid(msg: impl Into<String>) -> MapError {
    MapError::Invalid(msg.into())
}

impl Request {
    fn has_pier_noses(&self) -> bool {
        self.modification_layers.iter().any(|layer| {
            matches!(layer, crate::terrain_mods::Layer::Pier { features, .. }
                if features.iter().any(crate::terrain_mods::Pier::has_nose))
        })
    }

    fn can_sample_ground_line_ends(&self) -> bool {
        matches!(self.basis.as_deref(), None | Some("export"))
            && self.grid.is_none()
            && self.downsample_factor.is_none()
            && matches!(self.sources.as_slice(), [source] if source.base_overview.is_none())
            && matches!(
                crate::terrain_mods::RasVersion::parse(self.hecras_version.as_deref()),
                Ok(crate::terrain_mods::RasVersion::V6_6 | crate::terrain_mods::RasVersion::V7_0_1)
            )
    }

    pub fn validate(&self) -> Result<(), MapError> {
        if self.schema == SCHEMA_V1 {
            if self.modifications != 0 || !self.modification_layers.is_empty() {
                return Err(MapError::Unsupported(
                    "terrain modifications need request schema ras-commander-effective-terrain-request/2".into(),
                ));
            }
        } else if self.schema == SCHEMA {
            if self.modifications != self.modification_layers.len() {
                return Err(invalid(format!(
                    "modifications ({}) must equal the number of modification_layers ({})",
                    self.modifications,
                    self.modification_layers.len()
                )));
            }
            crate::terrain_mods::validate_with_short_ground_profiles(
                &self.modification_layers,
                self.can_sample_ground_line_ends(),
            )?;
        } else {
            return Err(invalid(format!("schema must be {SCHEMA} or {SCHEMA_V1}")));
        }
        // An unqualified release is refused under either schema, before any read.
        let version = crate::terrain_mods::RasVersion::parse(self.hecras_version.as_deref())?;
        if self.sources.is_empty() {
            return Err(invalid("at least one source is required"));
        }
        // Validates crs_geokeys. `epsg: 0` without keys keeps the 0.19.0
        // behaviour (same output bytes, labelled ProjectedCSTypeGeoKey 0, which
        // GDAL reads as a local CRS); `run` reports it as `crs_warning`.
        let crs = self.output_crs()?;
        if self.threads == 0 || self.max_working_bytes == 0 {
            return Err(invalid("threads and max_working_bytes must be positive"));
        }
        let basis = Basis::parse(self.basis.as_deref())?;
        if matches!(
            version,
            crate::terrain_mods::RasVersion::V6_6 | crate::terrain_mods::RasVersion::V6_7
        ) && self.modification_layers.iter().any(|layer| {
            matches!(layer,
                crate::terrain_mods::Layer::GroundLine { features, .. }
                if features.iter().any(|feature| !feature.system_name.trim().is_empty()))
        }) && !((self.hecras_version.as_deref() == Some("6.6")
            || crate::terrain_mods::measured_named_beta(self.hecras_version.as_deref()))
            && basis == Basis::Export
            && self.grid.is_none()
            && self.downsample_factor.is_none()
            && matches!(self.sources.as_slice(), [source] if source.base_overview.is_none())
            && self.extent.is_none()
            && self.epsg == 2275)
        {
            return Err(invalid(
                "legacy named levee systems require a measured release and a full single-source factor-1 EPSG:2275 export",
            ));
        }
        if self.modification_layers.iter().any(|layer| {
            matches!(
                layer,
                crate::terrain_mods::Layer::EncroachmentPolygon { .. }
            )
        }) && (basis != Basis::Export
            || self.grid.is_some()
            || self.downsample_factor.is_some()
            || self
                .sources
                .iter()
                .any(|source| source.base_overview.is_some()))
        {
            return Err(invalid(
                "cached encroachment requires the source-derived factor-1 export basis",
            ));
        }
        for layer in &self.modification_layers {
            if let crate::terrain_mods::Layer::PreparedLevee { release, .. } = layer {
                if !matches!(release.as_str(), "6.6" | "7.0.1")
                    || self
                        .hecras_version
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("7.0.1")
                        != release
                {
                    return Err(invalid(
                        "prepared levee TIN release must match the requested HEC-RAS release",
                    ));
                }
                if basis != Basis::Export
                    || self.grid.is_some()
                    || self.downsample_factor.is_some()
                    || !matches!(self.sources.as_slice(), [source] if source.base_overview.is_none())
                {
                    return Err(invalid(
                        "prepared levee requires one source and a factor-1 export",
                    ));
                }
            }
        }
        if self.has_pier_noses()
            && (basis != Basis::Export
                || self.grid.is_some()
                || self.extent.is_some()
                || self.downsample_factor.is_some()
                || !matches!(self.sources.as_slice(), [source] if source.base_overview.is_none())
                || !matches!(self.hecras_version.as_deref(), None | Some("6.6" | "7.0.1")))
        {
            return Err(invalid(
                "pier noses require a full single-source factor-1 export for HEC-RAS 6.6 or 7.0.1",
            ));
        }
        if self.center_export_tin_ties == Some(true) && basis != Basis::Export {
            return Err(invalid("center_export_tin_ties needs the export basis"));
        }
        if self.serial_export_tin_hash_type_id.is_some()
            && (self.schema != SCHEMA
                || basis != Basis::Export
                || self
                    .sources
                    .iter()
                    .any(|source| source.base_overview.is_some())
                || self.center_export_tin_ties == Some(true)
                || !matches!(
                    self.hecras_version.as_deref().map(str::trim),
                    Some("6.6" | "7.0.1")
                ))
        {
            return Err(invalid(
                "serial_export_tin_hash_type_id needs a schema 2 level-zero export, an explicit HEC-RAS 6.6 or 7.0.1 release, and uncentered TIN ties",
            ));
        }
        if self.sample_terrain_boundaries && (self.schema != SCHEMA || basis != Basis::Export) {
            return Err(invalid(
                "sample_terrain_boundaries needs request schema 2 and the export basis",
            ));
        }
        if let Some(factor) = self.downsample_factor
            && (self.schema != SCHEMA
                || basis != Basis::Export
                || self.grid.is_some()
                || !matches!(factor, 2 | 4 | 8)
                || crs == crate::crs::OutputCrs::Epsg(0))
        {
            return Err(invalid(
                "downsample_factor needs schema 2, the export basis, a declared CRS, no explicit grid, and a factor of 2, 4 or 8",
            ));
        }
        if let Some(grid) = &self.grid {
            checked_bytes(grid.width, grid.height, 4)?;
        }
        for s in &self.sources {
            validate_source_mask(&s.mask)?;
            if let Some(overview) = &s.base_overview {
                if self.downsample_factor.is_none()
                    && (self.schema != SCHEMA
                        || basis != Basis::Export
                        || self.sources.len() != 1
                        || self.grid.is_none()
                        || self.extent.is_some())
                {
                    return Err(invalid(
                        "base_overview needs schema 2, export basis, one source and an explicit full grid without extent",
                    ));
                }
                if crs == crate::crs::OutputCrs::Epsg(0) {
                    return Err(invalid("base_overview needs a declared output CRS"));
                }
                validate_source_mask(&overview.mask)?;
                if let Some(perimeter) = &overview.perimeter
                    && (perimeter.dtype != "<f4"
                        || perimeter.shape != [overview.mask.shape[0], TILE_PERIMETER_VALUES])
                {
                    return Err(invalid("base_overview perimeter needs <f4 [tiles, 513]"));
                }
            }
        }
        if let Some(t) = &self.stitch_tin
            && (t.points.dtype != "<f8"
                || t.points.shape.len() != 2
                || t.points.shape[1] != 4
                || t.triangles.dtype != "<i4"
                || t.triangles.shape.len() != 2
                || t.triangles.shape[1] != 3)
        {
            return Err(invalid(
                "stitch_tin needs <f8 [n, 4] points and <i4 [m, 3] triangles",
            ));
        }
        if let Some(g) = &self.grid
            && (!(g.cell_size.is_finite() && g.cell_size > 0.0)
                || !g.origin_x.is_finite()
                || !g.origin_y.is_finite()
                || g.width == 0
                || g.height == 0)
        {
            return Err(invalid(
                "grid needs a finite origin, positive cell size and size",
            ));
        }
        if let Some(e) = &self.extent
            && (!e.iter().all(|v| v.is_finite()) || e[2] <= e[0] || e[3] <= e[1])
        {
            return Err(invalid("extent must be finite [xmin, ymin, xmax, ymax]"));
        }
        Ok(())
    }
}

fn validate_source_mask(mask: &ArrayFile) -> Result<(), MapError> {
    if mask.dtype != "|u1" || mask.shape.len() != 2 || mask.shape[1] != TILE * TILE {
        return Err(invalid("source masks must be |u1 [tiles, 65536]"));
    }
    Ok(())
}

fn near_integer(v: f64) -> f64 {
    let r = v.round();
    if (v - r).abs() <= 1e-10_f64.max(1e-12 * r.abs()) {
        r
    } else {
        v
    }
}

/// Snap `extent` outward to the lattice through (`origin_x`, `origin_y`).
pub fn snap_grid(extent: [f64; 4], origin_x: f64, origin_y: f64, cell: f64) -> Option<Grid> {
    let left = near_integer((extent[0] - origin_x) / cell).floor();
    let right = near_integer((extent[2] - origin_x) / cell).ceil();
    let top = near_integer((origin_y - extent[3]) / cell).floor();
    let bottom = near_integer((origin_y - extent[1]) / cell).ceil();
    let (w, h) = (right - left, bottom - top);
    if !(w >= 1.0 && h >= 1.0 && w < u32::MAX as f64 && h < u32::MAX as f64) {
        return None;
    }
    Some(Grid {
        origin_x: origin_x + left * cell,
        origin_y: origin_y - top * cell,
        cell_size: cell,
        width: w as usize,
        height: h as usize,
    })
}

/// RAS Mapper's terrain value rounding: binary32, then 1/32 with ties to even.
#[inline]
pub fn quantize(v: f64) -> f32 {
    (((v as f32) as f64 * 32.0).round_ties_even() / 32.0) as f32
}

/// One source with its render-block mask file and lattice.
struct SourceData {
    terrain: NativeTerrain,
    mask_path: std::path::PathBuf,
    perimeter_path: Option<std::path::PathBuf>,
    tiles_x: usize,
    lattice: SourceLattice,
    /// Per block tile: some valid block has an off neighbour (export TIN).
    edges: Vec<bool>,
    /// Level-0 mask tiles read by the terrain profiler, most recent last;
    /// at most [`PROFILE_MASK_TILES`] are kept.
    masks: std::sync::Mutex<std::collections::VecDeque<(usize, Vec<u8>)>>,
    /// The first read failure of the terrain profiler.
    read_error: std::sync::Mutex<Option<String>>,
}

impl SourceData {
    fn open(
        base: &Path,
        path: &str,
        mask: &ArrayFile,
        crs: &crate::crs::OutputCrs,
        identity: &CrsIdentity,
        cache: u64,
    ) -> Result<Self, MapError> {
        let path = model::resolve(base, path);
        let terrain = NativeTerrain::open_crs(
            path.to_str()
                .ok_or_else(|| invalid("source path is not UTF-8"))?,
            crs,
            identity,
            QueryConvention::PixelCenter,
            NodataPolicy::Dry,
            cache,
        )?;
        if terrain.gt[1] != -terrain.gt[5] {
            return Err(MapError::Unsupported(format!(
                "{}: non-square cells",
                terrain.path
            )));
        }
        let (tiles_x, tiles_y) = (terrain.width.div_ceil(TILE), terrain.height.div_ceil(TILE));
        let tiles = tiles_x.checked_mul(tiles_y).ok_or_else(|| {
            MapError::Budget("source mask tile count overflows address space".into())
        })?;
        if mask.shape[0] != tiles {
            return Err(invalid(format!(
                "{}: mask has {} tiles, source needs {tiles}",
                terrain.path, mask.shape[0]
            )));
        }
        let mask_path = model::resolve(base, &mask.path);
        if std::fs::metadata(&mask_path)?.len() != checked_bytes(tiles, TILE * TILE, 1)? {
            return Err(invalid("source mask length mismatch"));
        }
        let lattice = SourceLattice::new(&terrain.gt, terrain.width, terrain.height);
        Ok(Self {
            terrain,
            mask_path,
            perimeter_path: None,
            tiles_x,
            lattice,
            edges: Vec::new(),
            masks: Default::default(),
            read_error: Default::default(),
        })
    }

    /// Which block tiles have valid blocks with off neighbours, one block-tile
    /// row (`tiles_x` x 64 KiB) per task.
    fn scan_edges(&self) -> Result<Vec<bool>, MapError> {
        let tiles_y = self.terrain.height.div_ceil(TILE);
        let rows: Vec<Result<Vec<bool>, MapError>> = (0..tiles_y)
            .into_par_iter()
            .map(|ty| {
                let mut file = File::open(&self.mask_path)?;
                let mut buf = vec![0_u8; self.tiles_x * TILE * TILE];
                file.seek(SeekFrom::Start((ty * buf.len()) as u64))?;
                file.read_exact(&mut buf)?;
                Ok(buf
                    .as_chunks::<{ TILE * TILE }>()
                    .0
                    .iter()
                    .map(|t| {
                        t.iter().any(|b| {
                            b & export_tin::BLOCK_VALID != 0 && b & export_tin::BLOCK_EDGES != 0
                        })
                    })
                    .collect())
            })
            .collect();
        let mut out = Vec::with_capacity(tiles_y * self.tiles_x);
        for r in rows {
            out.extend(r?);
        }
        Ok(out)
    }
}

impl BlockSource for SourceData {
    fn extent(&self) -> [f64; 4] {
        let g = &self.terrain.gt;
        let (w, h) = (self.terrain.width as f64, self.terrain.height as f64);
        [g[0], g[0] + w * g[1], g[3] + h * g[5], g[3]]
    }

    fn lattice(&self) -> BlockLattice {
        let l = &self.lattice;
        BlockLattice {
            min_x: l.min_x,
            max_y: l.max_y,
            pitch: l.pitch,
            tiles_x: l.tiles_x,
            tiles_y: l.tiles_y,
        }
    }

    fn tile_has_edges(&self, tile: usize) -> bool {
        // With no edge index, the collector inspects the relevant mask window.
        self.edges.is_empty() || self.edges.get(tile).copied().unwrap_or(false)
    }

    fn mask_rows(&self, tile: usize, row0: usize, rows: usize) -> Result<Vec<u8>, MapError> {
        let mut file = File::open(&self.mask_path)?;
        file.seek(SeekFrom::Start((tile * TILE * TILE + row0 * TILE) as u64))?;
        let mut buf = vec![0_u8; rows * TILE];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn values_scratch_bytes(&self, row0: usize, rows: usize, col0: usize, cols: usize) -> u64 {
        if self.perimeter_path.is_some()
            && ((row0 % TILE) + rows > TILE || (col0 % TILE) + cols > TILE)
        {
            TILE_PERIMETER_BYTES as u64
        } else {
            0
        }
    }

    fn values(
        &self,
        row0: usize,
        rows: usize,
        col0: usize,
        cols: usize,
    ) -> Result<Vec<f32>, MapError> {
        let t = &self.terrain;
        let mut out = vec![f32::NAN; rows * cols];
        let (r1, c1) = ((row0 + rows).min(t.height), (col0 + cols).min(t.width));
        if row0 >= r1 || col0 >= c1 {
            return Ok(out);
        }
        let (bw, bh) = t.block;
        for by in row0 / bh..=(r1 - 1) / bh {
            for bx in col0 / bw..=(c1 - 1) / bw {
                let win = t.block_window(bx, by);
                let block = t.get_block(bx, by)?;
                let (xa, xb) = (col0.max(win.x), c1.min(win.x + win.width));
                for r in row0.max(win.y)..r1.min(win.y + win.height) {
                    let src = &block[(r - win.y) * win.width..][..win.width];
                    out[(r - row0) * cols + xa - col0..][..xb - xa]
                        .copy_from_slice(&src[xa - win.x..xb - win.x]);
                }
            }
        }
        let tile_row = row0 / TILE;
        let edge_row = (tile_row + 1) * TILE;
        let edge_col = (col0 / TILE + 1) * TILE;
        let right = edge_col < col0 + cols;
        let bottom = edge_row < row0 + rows;
        if (right || bottom)
            && let Some(path) = &self.perimeter_path
        {
            let tile = tile_row * self.tiles_x + col0 / TILE;
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(checked_bytes(
                tile,
                TILE_PERIMETER_BYTES,
                1,
            )?))?;
            let mut perimeter = [0_u8; TILE_PERIMETER_BYTES];
            file.read_exact(&mut perimeter)?;
            if right {
                for row in row0..(row0 + rows).min(edge_row) {
                    out[(row - row0) * cols + edge_col - col0] =
                        perimeter_sample(&perimeter, row % TILE);
                }
            }
            if bottom {
                for col in col0..(col0 + cols).min(edge_col + 1) {
                    out[(edge_row - row0) * cols + col - col0] =
                        perimeter_sample(&perimeter, TILE + col - (edge_col - TILE));
                }
            }
        }
        Ok(out)
    }
}

/// Render-block corners for RAS Mapper's terrain profiler
/// (`terrain_profile`): mask bit 0 and the four cells, read through the
/// source's block cache.
impl crate::terrain_profile::Blocks for SourceData {
    fn tiles(&self) -> crate::terrain_profile::TileLattice {
        let l = &self.lattice;
        crate::terrain_profile::TileLattice {
            min_x: l.min_x,
            max_x: l.max_x,
            min_y: l.min_y,
            max_y: l.max_y,
            tiles_x: l.tiles_x,
            tiles_y: l.tiles_y,
        }
    }

    fn corners(&self, row: i64, col: i64) -> Option<[f32; 4]> {
        let t = &self.terrain;
        if row < 0 || col < 0 || row as usize + 1 >= t.height || col as usize + 1 >= t.width {
            return None;
        }
        let (row, col) = (row as usize, col as usize);
        let tile = (row / TILE) * self.tiles_x + col / TILE;
        // A read failure is recorded and reported by the caller, so it never
        // passes for an invalid block.
        let fail = |e: String| {
            if let Ok(mut f) = self.read_error.lock() {
                f.get_or_insert(e);
            }
        };
        let mut masks = self.masks.lock().ok()?;
        // A small FIFO: the profiler visits one source tile at a time, so a
        // whole perimeter never keeps more than a few mask tiles.
        let at = match masks.iter().position(|(t, _)| *t == tile) {
            Some(at) => at,
            None => {
                // Evict and reuse the oldest tile buffer before reading so
                // peak memory never exceeds `PROFILE_MASK_TILES` tiles.
                let mut buf = if masks.len() >= PROFILE_MASK_TILES {
                    masks
                        .pop_front()
                        .map_or_else(|| vec![0_u8; TILE * TILE], |(_, b)| b)
                } else {
                    vec![0_u8; TILE * TILE]
                };
                let read = File::open(&self.mask_path).and_then(|mut file| {
                    file.seek(SeekFrom::Start((tile * TILE * TILE) as u64))?;
                    file.read_exact(&mut buf)
                });
                if let Err(err) = read {
                    fail(format!(
                        "{}: mask tile {tile}: {err}",
                        self.mask_path.display()
                    ));
                    return None;
                }
                masks.push_back((tile, buf));
                masks.len() - 1
            }
        };
        if masks[at].1[(row % TILE) * TILE + col % TILE] & 1 == 0 {
            return None;
        }
        drop(masks);
        let v = match self.values(row, 2, col, 2) {
            Ok(v) => v,
            Err(err) => {
                fail(format!("{}: {err}", t.path));
                return None;
            }
        };
        let ok = |x: f32| matches!(t.classify(x), Some(c) if c.is_finite());
        if !v.iter().all(|&x| ok(x)) {
            return None;
        }
        Some([v[0], v[1], v[3], v[2]])
    }
}

/// A source's render-block lattice. A render block is the quad between four
/// adjacent source cell centres, so the block grid starts half a cell inside
/// the source extent; blocks are grouped in 256 x 256 tiles. Sizes are
/// recomputed from extents the way RAS Mapper derives them (not taken from
/// the GeoTIFF cell size): which block a pixel centre that coincides with a
/// source cell centre falls into depends on those last bits.
#[derive(Clone, Copy, Debug)]
struct SourceLattice {
    /// Cell size as RAS Mapper derives it: max of extent width / columns and
    /// extent height / rows.
    cell: f64,
    min_x: f64,
    max_y: f64,
    /// Block-tile pitch (about 256 source cells).
    pitch: f64,
    tiles_x: usize,
    tiles_y: usize,
    /// Block height of a tile in block-tile row 0 (used for every column).
    q_row0: f64,
    /// Block width of a tile in block-tile column 0 (used for every row).
    q_col0: f64,
    /// `min_x + tiles_x * 256 * cell` and `max_y - tiles_y * 256 * cell`.
    max_x: f64,
    min_y: f64,
}

impl SourceLattice {
    fn new(gt: &[f64; 6], width: usize, height: usize) -> Self {
        let (w, h) = (width as f64, height as f64);
        let (left, top) = (gt[0], gt[3]);
        let (right, bottom) = (left + w * gt[1], top + h * gt[5]);
        let cell = ((right - left) / w).max((top - bottom) / h);
        Self::with_registered_cell(left, top, width, height, cell)
    }

    fn with_registered_cell(left: f64, top: f64, width: usize, height: usize, cell: f64) -> Self {
        let (tiles_x, tiles_y) = (width.div_ceil(TILE), height.div_ceil(TILE));
        let tile_span = TILE as f64 * cell;
        let min_x = left + cell * 0.5;
        let max_y = top - cell * 0.5;
        let max_x = min_x + tiles_x as f64 * tile_span;
        let min_y = max_y - tiles_y as f64 * tile_span;
        let pitch = ((max_x - min_x) / tiles_x as f64).max((max_y - min_y) / tiles_y as f64);
        SourceLattice {
            cell,
            min_x,
            max_y,
            pitch,
            tiles_x,
            tiles_y,
            q_row0: (max_y - (max_y - pitch)) / TILE as f64,
            q_col0: ((min_x + pitch) - min_x) / TILE as f64,
            max_x,
            min_y,
        }
    }

    /// Global block column and binary32 fraction for `x`, or `None` outside
    /// the block tiles.
    #[inline]
    fn col(&self, x: f64) -> Option<(usize, f32)> {
        let t = ((x - self.min_x) / self.pitch).floor();
        if !(t >= 0.0 && t < self.tiles_x as f64) {
            return None;
        }
        let lo = self.min_x + self.pitch * t;
        let q = (((self.min_x + self.pitch * (t + 1.0)) - lo) / TILE as f64).max(self.q_row0);
        let c = ((x - lo) / q).floor();
        let (c, f) = if c < 0.0 {
            (0.0, 0.0)
        } else if c >= TILE as f64 {
            (TILE as f64 - 1.0, 1.0)
        } else {
            (c, ((x - (lo + q * c)) / q) as f32)
        };
        Some((t as usize * TILE + c as usize, f))
    }

    /// Global block row and binary32 fraction (downward) for `y`.
    #[inline]
    fn row(&self, y: f64) -> Option<(usize, f32)> {
        let t = ((self.max_y - y) / self.pitch).floor();
        if !(t >= 0.0 && t < self.tiles_y as f64) {
            return None;
        }
        let hi = self.max_y - self.pitch * t;
        let q = self
            .q_col0
            .max((hi - (self.max_y - self.pitch * (t + 1.0))) / TILE as f64);
        let r = ((hi - y) / q).floor();
        let (r, f) = if r < 0.0 {
            (0.0, 0.0)
        } else if r >= TILE as f64 {
            (TILE as f64 - 1.0, 1.0)
        } else {
            (r, (((hi - q * r) - y) / q) as f32)
        };
        Some((t as usize * TILE + r as usize, f))
    }
}

/// The export's output lattice: 256-pixel tiles whose pitch and pixel size
/// RAS Mapper recomputes from tile extents, so pixel centres differ from
/// `origin + (i + 0.5) * cell` in the last bits.
pub(crate) struct OutputLattice {
    min_x: f64,
    max_y: f64,
    pitch: f64,
    tile_w: Vec<f64>,
    tile_h: Vec<f64>,
}

impl OutputLattice {
    pub(crate) fn new(grid: &Grid) -> Self {
        let (tx, ty) = (grid.width.div_ceil(TILE), grid.height.div_ceil(TILE));
        let (min_x, max_y, cs) = (grid.origin_x, grid.origin_y, grid.cell_size);
        let max_x = min_x + tx as f64 * cs * TILE as f64;
        let min_y = max_y - ty as f64 * cs * TILE as f64;
        let pitch = ((max_x - min_x) / tx as f64).max((max_y - min_y) / ty as f64);
        let span = |a: f64, b: f64| (b - a) / TILE as f64;
        OutputLattice {
            min_x,
            max_y,
            pitch,
            tile_w: (0..tx)
                .map(|m| span(min_x + pitch * m as f64, min_x + pitch * (m + 1) as f64))
                .collect(),
            tile_h: (0..ty)
                .map(|l| span(max_y - pitch * (l + 1) as f64, max_y - pitch * l as f64))
                .collect(),
        }
    }

    /// Pixel size of output tile (`l`, `m`).
    fn pixel(&self, l: usize, m: usize) -> f64 {
        self.tile_w[m].max(self.tile_h[l])
    }

    fn x(&self, m: usize, p: f64, i: usize) -> f64 {
        (self.min_x + self.pitch * m as f64) + p * (i as f64 + 0.5)
    }

    fn y(&self, l: usize, p: f64, j: usize) -> f64 {
        (self.max_y - self.pitch * l as f64) - p * (j as f64 + 0.5)
    }

    /// Full 256 x 256 geometry of output tile (`l`, `m`).
    pub(crate) fn tile_grid(&self, l: usize, m: usize) -> TileGrid {
        let p = self.pitch;
        TileGrid::new(
            self.min_x + p * m as f64,
            self.min_x + p * (m + 1) as f64,
            self.max_y - p * (l + 1) as f64,
            self.max_y - p * l as f64,
        )
    }
}

/// A row band of one source: values (NaN = invalid) and footprint flags.
struct Band {
    row0: usize,
    rows: usize,
    width: usize,
    values: Vec<f32>,
    footprint: Vec<bool>,
    perimeters: Option<PerimeterBand>,
}

struct PerimeterBand {
    tile_row0: usize,
    tiles_x: usize,
    nodata: f32,
    bytes: Vec<u8>,
}

#[inline]
fn perimeter_sample(bytes: &[u8], index: usize) -> f32 {
    let start = index * size_of::<f32>();
    f32::from_le_bytes(bytes[start..start + size_of::<f32>()].try_into().unwrap())
}

impl PerimeterBand {
    #[inline]
    fn raw_value(&self, row: usize, col: usize, index: usize) -> f32 {
        let tile = (row / TILE - self.tile_row0) * self.tiles_x + col / TILE;
        perimeter_sample(&self.bytes[tile * TILE_PERIMETER_BYTES..], index)
    }

    #[inline]
    fn value(&self, row: usize, col: usize, index: usize) -> f32 {
        let value = self.raw_value(row, col, index);
        if value.is_finite() && value != self.nodata {
            value
        } else {
            f32::NAN
        }
    }
}

impl SourceData {
    fn perimeter_band(
        &self,
        tile_row0: usize,
        tile_row1: usize,
    ) -> Result<Option<PerimeterBand>, MapError> {
        let Some(path) = &self.perimeter_path else {
            return Ok(None);
        };
        let length = checked_bytes(tile_row1 - tile_row0, self.tiles_x, TILE_PERIMETER_BYTES)?
            .try_into()
            .map_err(|_| {
                MapError::Budget("overview perimeter band exceeds address space".into())
            })?;
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(checked_bytes(
            tile_row0,
            self.tiles_x,
            TILE_PERIMETER_BYTES,
        )?))?;
        let mut bytes = vec![0_u8; length];
        file.read_exact(&mut bytes)?;
        Ok(Some(PerimeterBand {
            tile_row0,
            tiles_x: self.tiles_x,
            nodata: self.terrain.nodata.unwrap_or(f64::NAN) as f32,
            bytes,
        }))
    }

    /// Rows `[row0, row0 + rows)` with validity folded into NaN.
    fn band(&self, row0: usize, rows: usize) -> Result<Band, MapError> {
        let t = &self.terrain;
        let width = t.width;
        let mut values = vec![f32::NAN; width * rows];
        let (bw, bh) = t.block;
        for by in row0 / bh..=(row0 + rows - 1) / bh {
            for bx in 0..t.blocks().0 {
                let win = t.block_window(bx, by);
                let block = t.get_block(bx, by)?;
                for r in row0.max(win.y)..(row0 + rows).min(win.y + win.height) {
                    let src = &block[(r - win.y) * win.width..(r - win.y + 1) * win.width];
                    let dst = &mut values[(r - row0) * width + bx * bw..][..win.width];
                    for (d, s) in dst.iter_mut().zip(src) {
                        *d = match t.classify(*s) {
                            Some(v) if v.is_finite() => *s,
                            _ => f32::NAN,
                        };
                    }
                }
            }
        }
        let mut footprint = vec![false; width * rows];
        let mut file = File::open(&self.mask_path)?;
        let mut tile_row = vec![0_u8; self.tiles_x * TILE * TILE];
        let tile_row0 = row0 / TILE;
        let tile_row1 = (row0 + rows - 1) / TILE + 1;
        for ty in tile_row0..tile_row1 {
            file.seek(SeekFrom::Start((ty * self.tiles_x * TILE * TILE) as u64))?;
            file.read_exact(&mut tile_row)?;
            for r in row0.max(ty * TILE)..(row0 + rows).min(ty * TILE + TILE) {
                let lr = r - ty * TILE;
                for c in 0..width {
                    let m = tile_row[(c / TILE) * TILE * TILE + lr * TILE + c % TILE];
                    let i = (r - row0) * width + c;
                    footprint[i] = m & 1 != 0 && !values[i].is_nan();
                }
            }
        }
        let perimeters = self.perimeter_band(tile_row0, tile_row1)?;
        Ok(Band {
            row0,
            rows,
            width,
            values,
            footprint,
            perimeters,
        })
    }

    /// Source rows `[row0, row0 + rows)` needed by output rows whose pixel
    /// centres lie between `y_top` and `y_bottom` (each block and the row
    /// below it, with margin).
    fn rows_for(&self, y_top: f64, y_bottom: f64) -> Option<(usize, usize)> {
        let l = &self.lattice;
        let cell = l.pitch / TILE as f64;
        let lo = ((l.max_y - y_top) / cell).floor() - 2.0;
        let hi = ((l.max_y - y_bottom) / cell).floor() + 3.0;
        let h = self.terrain.height as f64;
        let (lo, hi) = (lo.max(0.0), hi.min(h - 1.0));
        (hi >= lo).then_some((lo as usize, (hi - lo) as usize + 1))
    }
}

/// RAS Mapper's render-block interpolation at block (`row`, `col`) with
/// binary32 fractions `fx` (rightward) and `fy` (downward). `None` when the
/// block is not valid and owned by this source (bit 0 of its tile mask).
/// Corners a (top-left), b (top-right), c (bottom-right), d (bottom-left);
/// the block is split along both diagonals. Arithmetic is binary64 except
/// the block-centre term, which is held in binary32.
#[inline]
fn interpolate(band: &Band, row: usize, col: usize, fx: f32, fy: f32) -> Option<f64> {
    if row < band.row0 || row + 1 >= band.row0 + band.rows || col + 1 >= band.width {
        return None;
    }
    let i = (row - band.row0) * band.width + col;
    if !band.footprint[i] {
        return None;
    }
    let j = i + band.width;
    let (a, mut b, mut c, mut d) = (
        band.values[i],
        band.values[i + 1],
        band.values[j + 1],
        band.values[j],
    );
    if let Some(perimeter) = &band.perimeters {
        let (local_row, local_col) = (row % TILE, col % TILE);
        if local_col + 1 == TILE {
            b = perimeter.value(row, col, local_row);
            if local_row + 1 < TILE {
                c = perimeter.value(row, col, local_row + 1);
            }
        }
        if local_row + 1 == TILE {
            d = perimeter.value(row, col, TILE + local_col);
            c = perimeter.value(row, col, TILE + local_col + 1);
        }
    }
    if a.is_nan() || b.is_nan() || c.is_nan() || d.is_nan() {
        return None;
    }
    Some(render_block([a, b, c, d], fx as f64, fy as f64))
}

#[inline]
pub(crate) fn render_block([a, b, c, d]: [f32; 4], fx: f64, fy: f64) -> f64 {
    let (a, b, c, d) = (a as f64, b as f64, c as f64, d as f64);
    let e2 = ((((a + b) + c) + d) * 0.5) as f32 as f64;
    let ny = 1.0 - fy;
    if fx > fy {
        if fx < ny {
            a + (b - a) * fx + (e2 - (a + b)) * fy
        } else {
            b + (e2 - (b + c)) * (1.0 - fx) + (c - b) * fy
        }
    } else if fx > ny {
        d + (c - d) * fx + (e2 - (c + d)) * ny
    } else {
        a + (e2 - (d + a)) * fx + (d - a) * fy
    }
}

#[derive(Default)]
struct BoundaryStitch {
    points: Vec<[f64; 4]>,
    triangles: Vec<[usize; 3]>,
    index: crate::stitch_profile::TriangleIndex,
}

fn boundary_budget() -> MapError {
    MapError::Budget("terrain boundary profiles exceed max_working_bytes".into())
}

impl BoundaryStitch {
    fn memory(desc: &StitchTin) -> Result<u64, MapError> {
        let points = checked_bytes(desc.points.shape[0], 4, 8)?;
        let triangles = checked_bytes(desc.triangles.shape[0], 3, size_of::<usize>())?;
        let index = crate::stitch_profile::TriangleIndex::memory(desc.triangles.shape[0])
            .ok_or_else(boundary_budget)?;
        points
            .checked_add(triangles)
            .and_then(|bytes| bytes.checked_add(index))
            .ok_or_else(boundary_budget)
    }

    fn read(desc: Option<&StitchTin>, base: &Path) -> Result<Self, MapError> {
        let Some(desc) = desc else {
            return Ok(Self::default());
        };
        let open = |array: &ArrayFile, bytes| -> Result<BufReader<File>, MapError> {
            let f = File::open(model::resolve(base, &array.path))?;
            if f.metadata()?.len() != checked_bytes(array.shape[0], array.shape[1], bytes)? {
                return Err(invalid("stitch TIN array length mismatch"));
            }
            Ok(BufReader::new(f))
        };
        let mut points = Vec::new();
        points
            .try_reserve_exact(desc.points.shape[0])
            .map_err(|_| boundary_budget())?;
        {
            let mut file = open(&desc.points, 8)?;
            let mut buf = [0_u8; 32];
            for _ in 0..desc.points.shape[0] {
                file.read_exact(&mut buf)?;
                let chunks = buf.as_chunks::<8>().0;
                let point: [f64; 4] = std::array::from_fn(|i| f64::from_le_bytes(chunks[i]));
                if !point[..3].iter().all(|v| v.is_finite()) {
                    return Err(invalid("nonfinite stored stitch point"));
                }
                points.push(point);
            }
        }
        let mut triangles = Vec::new();
        triangles
            .try_reserve_exact(desc.triangles.shape[0])
            .map_err(|_| boundary_budget())?;
        let mut file = open(&desc.triangles, 4)?;
        let mut buf = [0_u8; 12];
        for _ in 0..desc.triangles.shape[0] {
            file.read_exact(&mut buf)?;
            let chunks = buf.as_chunks::<4>().0;
            let tri: [usize; 3] = std::array::from_fn(|i| i32::from_le_bytes(chunks[i]) as usize);
            if tri.iter().any(|&index| index >= points.len()) {
                return Err(invalid("stored stitch triangle index out of range"));
            }
            triangles.push(tri);
        }
        let index = crate::stitch_profile::TriangleIndex::new(&points, &triangles)?;
        Ok(Self {
            points,
            triangles,
            index,
        })
    }
}

struct BoundaryTile {
    index: usize,
    mask: Vec<u8>,
    values: Vec<f32>,
}

const PROFILE_TILE_BYTES: u64 = (TILE * TILE + (TILE + 1) * (TILE + 1) * 4) as u64;

/// Level-0 mask tiles the terrain profiler keeps per source.
const PROFILE_MASK_TILES: usize = 8;

/// The terrain profiler's mask cache over `sources` sources.
fn profiler_mask_bytes(sources: usize) -> u64 {
    (sources as u64).saturating_mul((PROFILE_MASK_TILES * TILE * TILE) as u64)
}

fn stitch_budget() -> MapError {
    MapError::Budget("stored stitch TIN exceeds max_working_bytes".into())
}

impl SourceData {
    fn profile_lattice(&self) -> crate::raster_profile::Lattice {
        crate::raster_profile::Lattice {
            origin: [self.lattice.min_x, self.lattice.max_y],
            cell: self.lattice.cell,
            rows: self.terrain.height,
            cols: self.terrain.width,
        }
    }

    fn profile_block(
        &self,
        tile: &mut Option<BoundaryTile>,
        row: usize,
        col: usize,
    ) -> Result<Option<[f32; 4]>, MapError> {
        let index = row / TILE * self.tiles_x + col / TILE;
        let cache = match tile {
            Some(cache) if cache.index == index => cache,
            _ => {
                // Release the previous tile before allocating its replacement.
                *tile = None;
                let mask = self.mask_rows(index, 0, TILE)?;
                let values =
                    self.values(row / TILE * TILE, TILE + 1, col / TILE * TILE, TILE + 1)?;
                tile.insert(BoundaryTile {
                    index,
                    mask,
                    values,
                })
            }
        };
        let r = row % TILE;
        let c = col % TILE;
        if cache.mask[r * TILE + c] & export_tin::BLOCK_VALID == 0 {
            return Ok(None);
        }
        let i = r * (TILE + 1) + c;
        let v = &cache.values;
        let corners = [v[i], v[i + 1], v[i + TILE + 2], v[i + TILE + 1]];
        Ok(corners
            .iter()
            .all(|&value| self.terrain.classify(value).is_some_and(f64::is_finite))
            .then_some(corners))
    }
}

fn sample_ground_line_ends(
    source: &SourceData,
    endpoints: [[f64; 2]; 2],
    budget: u64,
) -> Result<[f64; 2], MapError> {
    if budget < PROFILE_TILE_BYTES {
        return Err(MapError::Budget(
            "terrain-sampled ground-line endpoints exceed max_working_bytes".into(),
        ));
    }
    let mut tile = None;
    let mut elevations = [0.0; 2];
    for (index, [x, y]) in endpoints.into_iter().enumerate() {
        let unsupported = || {
            MapError::Unsupported(format!(
                "terrain-sampled ground-line endpoint {index} has no valid level-0 render block"
            ))
        };
        let (col, fx) = source.lattice.col(x).ok_or_else(unsupported)?;
        let (row, fy) = source.lattice.row(y).ok_or_else(unsupported)?;
        let corners = source
            .profile_block(&mut tile, row, col)?
            .ok_or_else(unsupported)?;
        elevations[index] = f64::from(render_block(corners, f64::from(fx), f64::from(fy)) as f32);
    }
    Ok(elevations)
}

fn sample_boundary(
    sources: &[&SourceData],
    stitch: &BoundaryStitch,
    ring: &[[f64; 2]],
    tolerance: f64,
    budget: u64,
    stitch_used: &mut bool,
) -> Result<crate::sampled_profile::Profile, MapError> {
    let ring = if ring.first() == ring.last() {
        std::borrow::Cow::Borrowed(ring)
    } else {
        let mut closed = Vec::new();
        let len = ring.len().checked_add(1).ok_or_else(boundary_budget)?;
        if checked_bytes(len, 2, 8)? > budget {
            return Err(boundary_budget());
        }
        closed
            .try_reserve_exact(len)
            .map_err(|_| boundary_budget())?;
        closed.extend_from_slice(ring);
        closed.push(ring[0]);
        std::borrow::Cow::Owned(closed)
    };
    const BYTES_PER_PROFILE_ROW: usize = 40;
    let max_rows = usize::try_from(budget / BYTES_PER_PROFILE_ROW as u64).unwrap_or(usize::MAX);
    let stitch_rows = stitch
        .index
        .sample_bound(&ring, max_rows)
        .ok_or_else(boundary_budget)?;
    let mut total = stitch_rows;
    let mut largest = 0;
    for source in sources {
        let count = crate::raster_profile::plan(&source.profile_lattice(), &ring)?;
        total = total.checked_add(count).ok_or_else(boundary_budget)?;
        largest = largest.max(count);
    }
    let required = checked_bytes(total, 1, BYTES_PER_PROFILE_ROW)?
        .checked_add(checked_bytes(
            largest,
            1,
            crate::raster_profile::BYTES_PER_SAMPLE,
        )?)
        .and_then(|v| v.checked_add(PROFILE_TILE_BYTES))
        .and_then(|v| v.checked_add((ring.len() as u64).checked_mul(16)?))
        .ok_or_else(boundary_budget)?;
    if required > budget {
        return Err(boundary_budget());
    }
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(total)
        .map_err(|_| boundary_budget())?;
    for source in sources {
        let lattice = source.profile_lattice();
        let count = crate::raster_profile::plan(&lattice, &ring)?;
        let mut tile = None;
        crate::raster_profile::append_source_samples(
            &lattice,
            &ring,
            tolerance,
            count,
            |row, col| source.profile_block(&mut tile, row, col),
            &mut samples,
        )?;
    }
    let before_stitch = samples.len();
    if stitch_rows != 0 {
        stitch.index.append_stitch_samples(
            &stitch.points,
            &stitch.triangles,
            &ring,
            &mut samples,
        )?;
    }
    if samples[before_stitch..]
        .iter()
        .any(|p| !p.0.is_finite() || !p.1.is_finite())
    {
        return Err(invalid("nonfinite stored stitch sample"));
    }
    *stitch_used |= samples.len() != before_stitch;
    crate::sampled_profile::sort_stations(&mut samples);
    let mut profile = crate::sampled_profile::filter(&samples, tolerance)?;
    profile.dedup_by(|right, left| right.0 == left.0);
    Ok(profile)
}

/// The stored stitch TIN of the request, read only when a modification
/// samples the terrain (RAS Mapper's terrain profiler uses it; the export's
/// own mosaic does not). The file lengths are checked against the shapes and
/// the arrays and triangle index against `budget` before anything is read;
/// the arrays are decoded as they stream in, and a nonfinite x, y or z is
/// refused (the fourth point field, the cell size, is not used).
fn read_stitch_tin(
    desc: Option<&StitchTin>,
    base: &Path,
    budget: u64,
) -> Result<Option<crate::terrain_profile::StitchTin>, MapError> {
    let Some(t) = desc else {
        return Ok(None);
    };
    let (n, m) = (t.points.shape[0], t.triangles.shape[0]);
    let point_bytes = checked_bytes(n, 4, 8)?;
    let triangle_bytes = checked_bytes(m, 3, 4)?;
    let open = |a: &ArrayFile, len: u64| -> Result<BufReader<File>, MapError> {
        let f = File::open(model::resolve(base, &a.path))?;
        if f.metadata()?.len() != len {
            return Err(invalid(
                "stitch_tin array lengths do not match their shapes",
            ));
        }
        Ok(BufReader::new(f))
    };
    let (mut pf, mut tf) = (
        open(&t.points, point_bytes)?,
        open(&t.triangles, triangle_bytes)?,
    );
    let arrays = checked_bytes(n, 1, size_of::<[f64; 4]>())?
        .checked_add(checked_bytes(m, 1, size_of::<[i32; 3]>())?)
        .ok_or_else(stitch_budget)?;
    let index_budget = budget.checked_sub(arrays).ok_or_else(stitch_budget)?;
    let mut points: Vec<[f64; 4]> = Vec::new();
    points.try_reserve_exact(n).map_err(|_| stitch_budget())?;
    let mut buf = [0_u8; 32];
    for _ in 0..n {
        pf.read_exact(&mut buf)?;
        let chunks = buf.as_chunks::<8>().0;
        let point: [f64; 4] = std::array::from_fn(|i| f64::from_le_bytes(chunks[i]));
        if !point[..3].iter().all(|v| v.is_finite()) {
            return Err(invalid("nonfinite stored stitch point"));
        }
        points.push(point);
    }
    let mut triangles: Vec<[i32; 3]> = Vec::new();
    triangles
        .try_reserve_exact(m)
        .map_err(|_| stitch_budget())?;
    let mut buf = [0_u8; 12];
    for _ in 0..m {
        tf.read_exact(&mut buf)?;
        let chunks = buf.as_chunks::<4>().0;
        triangles.push(std::array::from_fn(|i| i32::from_le_bytes(chunks[i])));
    }
    use crate::terrain_profile::StitchBuild;
    match crate::terrain_profile::StitchTin::build(points, triangles, index_budget) {
        Ok(tin) => Ok(Some(tin)),
        Err(StitchBuild::Empty) if m == 0 => Ok(None),
        Err(StitchBuild::Budget) => Err(stitch_budget()),
        Err(StitchBuild::Empty | StitchBuild::BadIndex) => {
            Err(invalid("stitch_tin triangle index out of range"))
        }
    }
}

/// The terrain profiler's allowance once its stitch TIN and mask cache are
/// held out of `budget`.
fn profiler_budget(
    budget: u64,
    stitch: Option<&crate::terrain_profile::StitchTin>,
    sources: usize,
) -> u64 {
    budget
        .saturating_sub(stitch.map_or(0, |t| t.bytes()))
        .saturating_sub(profiler_mask_bytes(sources))
}

/// The first terrain-profiler read failure of `sources`, if any.
fn profiler_read_error<'a>(
    sources: impl IntoIterator<Item = &'a SourceData>,
) -> Result<(), MapError> {
    for s in sources {
        if let Some(err) = s.read_error.lock().ok().and_then(|mut e| e.take()) {
            return Err(MapError::Internal(format!(
                "terrain profiler read failed: {err}"
            )));
        }
    }
    Ok(())
}

/// The modifications, with the unmodified terrain (sources and stored
/// stitch TIN) for the forms that RAS Mapper samples from it, and whether the
/// stitch TIN supplied any sampled elevation. Only the 7.0.1 rule samples
/// through the terrain profiler, so no other rule reads the stitch TIN.
fn apply_modifications(
    req: &Request,
    base: &Path,
    sources: &[SourceData],
    grid: &Grid,
    values: &mut [f32],
    version: crate::terrain_mods::RasVersion,
    budget: u64,
) -> Result<(Value, bool), MapError> {
    let layers = &req.modification_layers;
    if version != crate::terrain_mods::RasVersion::V7_0_1
        || !crate::terrain_mods::samples_terrain(layers)
    {
        return Ok((
            crate::terrain_mods::apply_version_with_budget(
                layers,
                grid,
                values,
                version,
                Some(budget),
            )?,
            false,
        ));
    }
    let mask_bytes = profiler_mask_bytes(sources.len());
    let after_masks = budget.checked_sub(mask_bytes).ok_or_else(|| {
        MapError::Budget(format!(
            "terrain profiler mask cache needs {mask_bytes} bytes; only {budget} remain under max_working_bytes {}",
            req.max_working_bytes
        ))
    })?;
    let stitch = read_stitch_tin(req.stitch_tin.as_ref(), base, after_masks)?;
    let sampler = crate::terrain_profile::TerrainSampler::new(
        sources
            .iter()
            .map(|s| s as &dyn crate::terrain_profile::Blocks)
            .collect(),
        stitch.as_ref(),
        profiler_budget(budget, stitch.as_ref(), sources.len()),
    );
    let result = crate::terrain_mods::apply_sampled(layers, grid, values, version, Some(&sampler));
    // A read failure surfaces as missing terrain; report it before the
    // modification result it may have turned into a refusal.
    profiler_read_error(sources)?;
    Ok((result?, sampler.stitch_used()))
}

/// The computed effective terrain and its provenance.
pub struct Effective {
    pub grid: Grid,
    pub values: Vec<f32>,
    pub report: Value,
}

fn equivalent_cell_size(a: f64, b: f64) -> bool {
    (a - b).abs() <= (a.abs().max(b.abs()) * 1e-9).max(1e-12)
}

const OVERVIEW_CELL_TOLERANCE_FT: f64 = 1e-5;

/// Exact integer reductions of the original, full source extent.
fn coarse_factor(
    level_zero: &SourceData,
    origin: [f64; 2],
    cell: f64,
    width: usize,
    height: usize,
    allow_extent_cell: bool,
) -> Option<usize> {
    let t = &level_zero.terrain;
    if origin != [t.gt[0], t.gt[3]] {
        return None;
    }
    [2, 4, 8].into_iter().find(|&factor| {
        (cell == t.gt[1] * factor as f64
            || (allow_extent_cell && cell == level_zero.lattice.cell * factor as f64))
            && width.checked_mul(factor) == Some(t.width)
            && height.checked_mul(factor) == Some(t.height)
    })
}

/// Compute the effective terrain in memory.
pub fn compute(req: &Request, base: &Path) -> Result<Effective, MapError> {
    const STRIP: usize = 64;
    req.validate()?;
    let crs = req.output_crs()?;
    let started = Instant::now();
    let overview_count = req
        .sources
        .iter()
        .filter(|s| s.base_overview.is_some())
        .count();
    let raster_count = req.sources.len() + overview_count;
    let cache = (req.max_working_bytes / 4 / raster_count as u64).max(1 << 20);
    let mut sources = req
        .sources
        .iter()
        .map(|s| {
            SourceData::open(
                base,
                &s.path,
                &s.mask,
                &crs,
                s.crs_identity.as_ref().unwrap_or(&req.crs_identity),
                cache,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let grid = match req.grid {
        Some(g) => g,
        None => {
            // Finest source by RAS Mapper's extent-derived cell size; the
            // first (highest priority) wins ties.
            let finest = sources
                .iter()
                .min_by(|a, b| a.lattice.cell.total_cmp(&b.lattice.cell))
                .expect("sources");
            let cell = finest.lattice.cell;
            let auth = if req.downsample_factor.is_some() {
                // The native export treats near-equal registrations as a tie
                // and uses registered source priority to select the origin.
                sources
                    .iter()
                    .find(|s| equivalent_cell_size(s.lattice.cell, cell))
                    .unwrap_or(finest)
            } else {
                finest
            };
            let terrain_extent = sources.iter().fold(
                [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ],
                |e, s| {
                    let g = s.terrain.gt;
                    let (w, h) = (s.terrain.width as f64, s.terrain.height as f64);
                    [
                        e[0].min(g[0]),
                        e[1].min(g[3] + h * g[5]),
                        e[2].max(g[0] + w * g[1]),
                        e[3].max(g[3]),
                    ]
                },
            );
            let extent = req.extent.unwrap_or(terrain_extent);
            if req.downsample_factor.is_some() && req.extent.is_some() {
                let [xmin, ymin, xmax, ymax] = terrain_extent;
                if extent[2] <= xmin || extent[3] <= ymin || extent[0] >= xmax || extent[1] >= ymax
                {
                    return Err(invalid(
                        "requested extent does not intersect the registered terrain",
                    ));
                }
            }
            let g = auth.terrain.gt;
            snap_grid(
                extent,
                g[0],
                g[3],
                cell * req.downsample_factor.unwrap_or(1) as f64,
            )
            .ok_or_else(|| invalid("snapped grid is empty or too large"))?
        }
    };
    if req.has_pier_noses() && !matches!(grid.cell_size, 2.0 | 4.0 | 8.0) {
        return Err(invalid("pier noses require 2-, 4-, or 8-ft grid cells"));
    }
    let basis = Basis::parse(req.basis.as_deref())?;
    let version = crate::terrain_mods::RasVersion::parse(req.hecras_version.as_deref())?;
    let legacy_edges = basis == Basis::Export
        && version == crate::terrain_mods::RasVersion::V6_6
        && req.grid.is_none()
        && req.downsample_factor.is_none()
        && matches!(req.sources.as_slice(), [source] if source.base_overview.is_none());
    let mut originals = Vec::with_capacity(sources.len());
    for (source, input) in sources.iter_mut().zip(&req.sources) {
        let Some(overview) = &input.base_overview else {
            originals.push(None);
            continue;
        };
        let level_zero = &*source;
        let t = &level_zero.terrain;
        if !level_zero.lattice.cell.is_finite() || level_zero.lattice.cell <= 0.0 {
            return Err(invalid(
                "base_overview needs a finite, positive level-0 render cell",
            ));
        }
        let output_factor = match req.downsample_factor {
            Some(factor) => factor,
            None => coarse_factor(
                level_zero,
                [grid.origin_x, grid.origin_y],
                grid.cell_size,
                grid.width,
                grid.height,
                true,
            )
            .ok_or_else(|| {
                invalid("base_overview needs a full aligned output grid at factor 2, 4 or 8")
            })?,
        };
        let identity = overview
            .crs_identity
            .as_ref()
            .or(input.crs_identity.as_ref())
            .unwrap_or(&req.crs_identity);
        let mut selected =
            SourceData::open(base, &overview.path, &overview.mask, &crs, identity, cache)?;
        let s = &selected.terrain;
        let overview_factor = if req.downsample_factor.is_some() {
            [2, 4, 8].into_iter().find(|&factor| {
                let finer_level_cell = level_zero.lattice.cell * (factor / 2) as f64;
                [s.gt[0], s.gt[3]] == [t.gt[0], t.gt[3]]
                    && s.gt[1] == t.gt[1] * factor as f64
                    && s.width == t.width.div_ceil(factor)
                    && s.height == t.height.div_ceil(factor)
                    && grid.cell_size - finer_level_cell > OVERVIEW_CELL_TOLERANCE_FT
            })
        } else {
            coarse_factor(level_zero, [s.gt[0], s.gt[3]], s.gt[1], s.width, s.height, false)
                .filter(|factor| *factor <= output_factor)
        }
        .ok_or_else(|| {
            invalid("base_overview must use the registered level-0 origin and a native power-of-two reduction for the output cell size")
        })?;
        if !t
            .nodata
            .is_some_and(|v| v.is_finite() && (v as f32) as f64 == v)
            || s.nodata != t.nodata
        {
            return Err(invalid(
                "base_overview and level-0 source must declare the same finite float32 nodata",
            ));
        }
        // RAS Mapper doubles the original registration's extent-derived cell
        // at each pyramid level. Re-deriving it from the rounded overview
        // dimensions displaces stitch vertices and can flip void-corner TINs.
        selected.lattice = SourceLattice::with_registered_cell(
            t.gt[0],
            t.gt[3],
            s.width,
            s.height,
            level_zero.lattice.cell * overview_factor as f64,
        );
        if let Some(perimeter) = &overview.perimeter {
            let path = model::resolve(base, &perimeter.path);
            let expected = checked_bytes(perimeter.shape[0], TILE_PERIMETER_BYTES, 1)?;
            if std::fs::metadata(&path)?.len() != expected {
                return Err(invalid("base_overview perimeter length mismatch"));
            }
            selected.perimeter_path = Some(path);
        }
        originals.push(Some((
            std::mem::replace(source, selected),
            overview_factor,
            output_factor,
        )));
    }
    let order = if let Some(hash_type_id) = req.serial_export_tin_hash_type_id {
        export_tin::SegmentOrder::Serial {
            hash_type_id,
            hash_all_endpoint_fields: req.hecras_version.as_deref().map(str::trim) == Some("6.6"),
        }
    } else if req.schema == SCHEMA
        && basis == Basis::Export
        && originals.iter().any(Option::is_some)
    {
        match req.hecras_version.as_deref().map(str::trim) {
            Some("6.6") => export_tin::SegmentOrder::Overview66,
            None | Some("7.0.1") => export_tin::SegmentOrder::Overview701,
            _ => export_tin::SegmentOrder::Original,
        }
    } else {
        export_tin::SegmentOrder::Original
    };
    let center_export_tin_ties = basis == Basis::Export
        && req.serial_export_tin_hash_type_id.is_none()
        && req.center_export_tin_ties.unwrap_or(true);
    if basis == Basis::StoredMap {
        stored_map_lattice(req, &sources, &grid)?;
    }
    // Planned memory: output values, the source block caches
    // (max_working_bytes / 4 across sources), `batch` export-TIN tile results
    // held between parallel batches, and one export-TIN share per worker for
    // its segments, mask rows, value windows and TIN (checked per tile
    // before each read). Source row bands and decode scratch are reserved below.
    let out_bytes = checked_bytes(grid.width, grid.height, 4)?;
    if out_bytes > req.max_working_bytes {
        return Err(MapError::Budget(format!(
            "output grid {}x{} needs {out_bytes} bytes over max_working_bytes {}",
            grid.width, grid.height, req.max_working_bytes
        )));
    }
    if basis == Basis::StoredMap {
        // No export TIN on this basis: only the output grid and the source
        // block cache are planned. The cache is the one the source was
        // opened with (max_working_bytes / 4, at least 1 MiB), so a small
        // budget reserves the 1 MiB floor too.
        // Several sources also hold the covered-interior flags (one byte per
        // lattice cell) and one source's valid flags at a time.
        let composition = if sources.len() > 1 {
            (grid.width as u64 * grid.height as u64).saturating_add(
                sources
                    .iter()
                    .map(|s| s.terrain.width as u64 * s.terrain.height as u64)
                    .max()
                    .unwrap_or(0),
            )
        } else {
            0
        };
        // Each source holds its own block cache while it is drawn and keeps
        // it: several sources reserve one cache each.
        let caches = cache.saturating_mul(sources.len() as u64);
        if out_bytes.saturating_add(composition) > req.max_working_bytes.saturating_sub(caches) {
            return Err(MapError::Budget(format!(
                "output grid {}x{} needs {} bytes beyond the source cache; max_working_bytes is {}",
                grid.width,
                grid.height,
                out_bytes.saturating_add(composition),
                req.max_working_bytes
            )));
        }
        let values = vec![NODATA; grid.width * grid.height];
        // Both the output grid and the live source block caches stay resident
        // while stored-map modifications run; composition flags are dropped
        // before `apply_modifications`.
        let mod_budget = req
            .max_working_bytes
            .saturating_sub(out_bytes)
            .saturating_sub(caches);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(req.threads)
            .build()
            .map_err(|e| MapError::Internal(format!("thread pool: {e}")))?;
        if sources.len() > 1 {
            return stored_map_multi(
                req, base, &sources, grid, values, mod_budget, &pool, started,
            );
        }
        return stored_map(
            req, base, &sources, grid, values, mod_budget, &pool, started,
        );
    }
    let threads = req.threads as u64;
    // Reserve actual cache ceilings (including the per-source floor), source
    // bands and decode scratch before any mask scan or raster payload read.
    // The extra level-0 raster is only sampled serially by the polygon
    // profiler. Reserve its cache alongside the base cache even between phases.
    let mut sampler = cache
        .checked_mul(overview_count as u64)
        .ok_or_else(|| MapError::Budget("overview cache sizes overflow".into()))?;
    for source in &sources {
        let t = &source.terrain;
        let rows = ((64.0 * grid.cell_size / (source.lattice.pitch / TILE as f64)).ceil() as usize)
            .saturating_add(8)
            .min(t.height);
        let band = checked_bytes(t.width, rows, 5)?;
        let retained = checked_bytes(source.tiles_x, t.height.div_ceil(TILE), 1)?;
        sampler = sampler
            .checked_add(retained)
            .ok_or_else(|| MapError::Budget("source edge flags overflow".into()))?;
        let mask = checked_bytes(source.tiles_x, TILE * TILE, 1)?;
        let perimeter = if source.perimeter_path.is_some() {
            let tile_rows = (rows.div_ceil(TILE) + 1).min(t.height.div_ceil(TILE));
            checked_bytes(source.tiles_x, tile_rows, TILE_PERIMETER_BYTES)?
        } else {
            0
        };
        let scratch = band
            .checked_add(mask)
            .and_then(|n| n.checked_add(perimeter))
            .and_then(|n| n.checked_add(t.decoder_transient_bytes_per_load()))
            .and_then(|n| n.checked_mul(threads))
            .ok_or_else(|| MapError::Budget("source scratch size overflows".into()))?;
        sampler = sampler
            .checked_add(scratch)
            .and_then(|n| n.checked_add(cache))
            .ok_or_else(|| MapError::Budget("source cache/scratch size overflows".into()))?;
    }
    let strips = grid.height.div_ceil(STRIP);
    // Parallel collection owns one result header and one counter vector
    // per strip. The reduction also needs one total per source.
    let counters = checked_bytes(strips + 1, sources.len(), size_of::<u64>())?;
    let entries = checked_bytes(strips, 1, size_of::<Result<Vec<u64>, MapError>>())?;
    sampler = sampler
        .checked_add(counters)
        .and_then(|bytes| bytes.checked_add(entries))
        .ok_or_else(|| MapError::Budget("strip counts overflow".into()))?;
    let remaining = req
        .max_working_bytes
        .checked_sub(out_bytes)
        .and_then(|n| n.checked_sub(sampler))
        .ok_or_else(|| {
            MapError::Budget(
                "output, source caches and sampler scratch exceed max_working_bytes".into(),
            )
        })?;
    let mut boundary_budget_bytes = remaining;
    if req.sample_terrain_boundaries {
        let mut geometry = 0;
        for layer in &req.modification_layers {
            if let crate::terrain_mods::Layer::Polygon {
                features,
                control_points,
                ..
            } = layer
            {
                for feature in features.iter().filter(|f| f.generate_boundary) {
                    // The polygon path holds a widened ring, cumulative
                    // stations and the layer's interior control points while
                    // it calls the terrain sampler.
                    let count = feature.rings[0]
                        .len()
                        .checked_add(control_points.len())
                        .and_then(|n| n.checked_add(1))
                        .ok_or_else(boundary_budget)?;
                    geometry = geometry.max(checked_bytes(count, 1, 64)?);
                }
            }
        }
        let level_zero_decoder = originals
            .iter()
            .flatten()
            .map(|(s, _, _)| s.terrain.decoder_transient_bytes_per_load())
            .max()
            .unwrap_or(0);
        boundary_budget_bytes = remaining
            .checked_sub(geometry)
            .and_then(|bytes| bytes.checked_sub(level_zero_decoder))
            .ok_or_else(boundary_budget)?;
    }
    // Each tile in flight holds its result (TILE_RESULT_BYTES) until the
    // batch is merged, and each running worker needs a share large enough
    // for a tile result plus its segments and TIN. Shrink the batch (and so
    // the number of concurrent workers) until that holds, or refuse before
    // any read.
    let tr = export_tin::TILE_RESULT_BYTES;
    let legacy_bytes = if legacy_edges { tr } else { 0 };
    let result_bytes = tr + legacy_bytes;
    let min_share = if center_export_tin_ties {
        4 * tr
    } else {
        2 * tr
    } + legacy_bytes;
    let mut batch = threads
        .saturating_mul(4)
        .min(remaining / (2 * result_bytes));
    let tin_share = loop {
        if batch == 0 {
            return Err(MapError::Budget(format!(
                "export TIN needs at least {} bytes beyond the output grid and source caches; max_working_bytes is {}",
                result_bytes + min_share,
                req.max_working_bytes
            )));
        }
        let workers = threads.min(batch);
        let share = remaining.saturating_sub(batch * result_bytes) / workers;
        if share >= min_share {
            break share;
        }
        batch -= 1;
    };
    let mut values = vec![NODATA; grid.width * grid.height];

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(req.threads)
        .build()
        .map_err(|e| MapError::Internal(format!("thread pool: {e}")))?;
    if req.serial_export_tin_hash_type_id.is_none() {
        for s in sources.iter_mut() {
            s.edges = pool.install(|| s.scan_edges())?;
        }
    }
    // Strips stay inside one 256-row output tile, so each strip has a
    // single output tile row.
    let width = grid.width;
    let lattice = OutputLattice::new(&grid);
    let counts: Vec<Result<Vec<u64>, MapError>> = pool.install(|| {
        values
            .par_chunks_mut(STRIP * width)
            .enumerate()
            .map(|(strip, out)| {
                let r0 = strip * STRIP;
                let r1 = r0 + out.len() / width;
                let l = r0 / TILE;
                let y_top = grid.origin_y - r0 as f64 * grid.cell_size;
                let y_bottom = grid.origin_y - r1 as f64 * grid.cell_size;
                let mut bands = Vec::with_capacity(sources.len());
                for s in &sources {
                    bands.push(match s.rows_for(y_top, y_bottom) {
                        Some((row0, rows)) => Some(s.band(row0, rows)?),
                        None => None,
                    });
                }
                let mut counts = vec![0_u64; sources.len()];
                let mut rows_at: Vec<Option<(usize, f32)>> = vec![None; r1 - r0];
                let mut cols_at: Vec<Option<(usize, f32)>> = vec![None; TILE];
                for m in 0..width.div_ceil(TILE) {
                    let p = lattice.pixel(l, m);
                    let (c0, c1) = (m * TILE, ((m + 1) * TILE).min(width));
                    // Sources in priority order; the first to answer a pixel wins.
                    for (k, (s, band)) in sources.iter().zip(&bands).enumerate() {
                        let Some(band) = band else { continue };
                        for (j, slot) in rows_at.iter_mut().enumerate() {
                            *slot = s.lattice.row(lattice.y(l, p, r0 + j - l * TILE));
                        }
                        for (i, slot) in cols_at[..c1 - c0].iter_mut().enumerate() {
                            *slot = s.lattice.col(lattice.x(m, p, i));
                        }
                        for (j, rowf) in rows_at.iter().enumerate() {
                            let Some((br, fy)) = *rowf else { continue };
                            for (i, colf) in cols_at[..c1 - c0].iter().enumerate() {
                                let o = (r0 + j) * width + c0 + i;
                                if out[o - r0 * width] != NODATA {
                                    continue;
                                }
                                let Some((bc, fx)) = *colf else { continue };
                                if let Some(v) = interpolate(band, br, bc, fx, fy) {
                                    // Held in binary32 like RAS Mapper's tile
                                    // buffer; rounded to 1/32 at the end.
                                    out[o - r0 * width] = v as f32;
                                    counts[k] += 1;
                                }
                            }
                        }
                    }
                }
                Ok(counts)
            })
            .collect()
    });
    let mut per_source = vec![0_u64; sources.len()];
    for c in counts {
        for (t, v) in per_source.iter_mut().zip(c?) {
            *t += v;
        }
    }
    let sample_seconds = started.elapsed().as_secs_f64();

    // Export TIN per output tile, in parallel batches; each tile writes only
    // its own pixels, clipped to the grid.
    let tin_started = Instant::now();
    let srcs: Vec<&dyn BlockSource> = sources.iter().map(|s| s as &dyn BlockSource).collect();
    let (tiles_x, tiles_y) = (width.div_ceil(TILE), grid.height.div_ceil(TILE));
    let tiles: Vec<(usize, usize)> = (0..tiles_y)
        .flat_map(|l| (0..tiles_x).map(move |m| (l, m)))
        .collect();
    let (mut n_tiles, mut n_segs, mut n_tris, mut n_px, mut n_cross) =
        (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
    let mut failures = Vec::new();
    let mut centered_ties = 0;
    let mut legacy_edge_pixels = 0_u64;
    let mut legacy_failed_tiles = 0_u64;
    let mut legacy_failures = Vec::new();
    for chunk in tiles.chunks(batch as usize) {
        let results: Vec<Result<export_tin::TileOutcome, MapError>> = pool.install(|| {
            chunk
                .par_iter()
                .map(|&(l, m)| {
                    let mut plan = export_tin::Plan {
                        share: tin_share,
                        used: 0,
                    };
                    let needs_recovery = legacy_edges
                        && (0..TILE.min(grid.height - l * TILE)).any(|i| {
                            let col = m * TILE;
                            let start = (l * TILE + i) * width + col;
                            values[start..start + TILE.min(width - col)].contains(&NODATA)
                        });
                    export_tin::tile(
                        &srcs,
                        &lattice.tile_grid(l, m),
                        &mut plan,
                        center_export_tin_ties,
                        needs_recovery,
                        order,
                    )
                })
                .collect()
        });
        for (&(l, m), r) in chunk.iter().zip(results) {
            let o = r?;
            if o.segments == 0 {
                continue;
            }
            n_tiles += 1;
            n_segs += o.segments;
            n_tris += o.triangles;
            n_cross += o.crossings;
            centered_ties += o.centered_ties;
            if let Some(e) = o.error {
                failures.push(json!({"tile": [l, m], "error": e.0}));
            }
            if let Some(error) = o.legacy_error {
                legacy_failed_tiles += 1;
                if legacy_failures.len() < 20 {
                    legacy_failures.push(json!({"tile": [l, m], "error": error.0}));
                }
            }
            let Some(buf) = o.values else { continue };
            let legacy = o.legacy_values.as_deref();
            for i in 0..TILE.min(grid.height - l * TILE) {
                let row = (l * TILE + i) * width + m * TILE;
                for j in 0..TILE.min(width - m * TILE) {
                    let idx = i * TILE + j;
                    let z = buf[idx];
                    if !z.is_nan() {
                        values[row + j] = z;
                        n_px += 1;
                    } else if values[row + j] == NODATA
                        && let Some(candidate) = legacy.map(|fallback| fallback[idx])
                        && candidate.is_finite()
                        && candidate != NODATA
                    {
                        values[row + j] = candidate;
                        legacy_edge_pixels += 1;
                    }
                }
            }
        }
    }
    let failed_tiles = failures.len();
    failures.truncate(20);
    let mut tin = json!({
        "tiles": n_tiles, "segments": n_segs, "triangles": n_tris, "pixels": n_px,
        "constraint_crossings": n_cross, "failed_tiles": failed_tiles, "failures": failures,
        "hash_type_id": order.hash_type_id(), "collect_workers": order.collect_workers(),
        "seconds": tin_started.elapsed().as_secs_f64(),
    });
    match order {
        export_tin::SegmentOrder::Serial { .. } => {
            tin["serial_order_rule"] = json!(SERIAL_ORDER_RULE);
            tin["segment_hash_coordinates"] = json!(order.coordinates());
            tin["edge_scan"] = json!("visited_block_tiles");
        }
        export_tin::SegmentOrder::Overview66 | export_tin::SegmentOrder::Overview701 => {
            tin["registered_overview_order_rule"] = json!(OVERVIEW_ORDER_RULE);
            tin["segment_hash_coordinates"] = json!(order.coordinates());
        }
        export_tin::SegmentOrder::Original => {}
    }
    if center_export_tin_ties {
        tin["tie_rule"] = json!("center-two-step-cocircular-diagonals/1");
        tin["centered_tile_samples"] = json!(centered_ties);
    }

    if legacy_edges {
        tin["legacy_edge_rule"] = json!(LEGACY_EDGE_RULE);
        tin["legacy_edge_pixels"] = json!(legacy_edge_pixels);
        tin["legacy_edge_failed_tiles"] = json!(legacy_failed_tiles);
        tin["legacy_edge_failures"] = json!(legacy_failures);
    }

    let mods_started = Instant::now();
    let mut boundary_stitch = None;
    let mut stitch_used = false;
    let boundary_sources: Vec<_> = sources
        .iter()
        .zip(&originals)
        .map(|(source, original)| original.as_ref().map_or(source, |(s, _, _)| s))
        .collect();
    // RAS Mapper's terrain profiler serves only the 7.0.1 rule: the 6.6
    // short-profile path samples level-0 endpoints itself and never reads the
    // stitch TIN. With explicit boundary sampling, polygons take the explicit
    // sampler (`polygon_tin` prefers it) and the profiler serves ground lines.
    let uses_profiler = version == crate::terrain_mods::RasVersion::V7_0_1
        && if req.sample_terrain_boundaries {
            crate::terrain_mods::samples_terrain_ground_lines(&req.modification_layers)
        } else {
            crate::terrain_mods::samples_terrain(&req.modification_layers)
        };
    let profiler_stitch = if uses_profiler {
        let mask_bytes = profiler_mask_bytes(boundary_sources.len());
        let after_masks = boundary_budget_bytes.checked_sub(mask_bytes).ok_or_else(|| {
            MapError::Budget(format!(
                "terrain profiler mask cache needs {mask_bytes} bytes; only {boundary_budget_bytes} remain under max_working_bytes {}",
                req.max_working_bytes
            ))
        })?;
        read_stitch_tin(req.stitch_tin.as_ref(), base, after_masks)?
    } else {
        None
    };
    let profiler_sampler = uses_profiler.then(|| {
        crate::terrain_profile::TerrainSampler::new(
            boundary_sources
                .iter()
                .map(|s| *s as &dyn crate::terrain_profile::Blocks)
                .collect(),
            profiler_stitch.as_ref(),
            profiler_budget(
                boundary_budget_bytes,
                profiler_stitch.as_ref(),
                boundary_sources.len(),
            ),
        )
    });
    // The profiler's stitch TIN and mask cache stay resident while the
    // explicit boundary sampler runs.
    let profiler_reserved = if uses_profiler {
        profiler_stitch
            .as_ref()
            .map_or(0, |t| t.bytes())
            .saturating_add(profiler_mask_bytes(boundary_sources.len()))
    } else {
        0
    };
    let mut boundary = |ring: &[[f64; 2]], units, cached_tins: u64| {
        let retained = req
            .stitch_tin
            .as_ref()
            .map(BoundaryStitch::memory)
            .transpose()?
            .unwrap_or(0)
            .saturating_add(profiler_reserved)
            .saturating_add(cached_tins);
        let scratch = boundary_budget_bytes
            .checked_sub(retained)
            .and_then(|bytes| bytes.checked_sub(8 * 1024 + (TILE * TILE * 4) as u64))
            .ok_or_else(boundary_budget)?;
        if boundary_stitch.is_none() {
            boundary_stitch = Some(BoundaryStitch::read(req.stitch_tin.as_ref(), base)?);
        }
        let tolerance = if units == crate::terrain_mods::LengthUnits::Meters {
            0.01 * 0.3048
        } else {
            0.01
        };
        let profile = sample_boundary(
            &boundary_sources,
            boundary_stitch.as_ref().expect("stitch loaded"),
            ring,
            tolerance,
            scratch,
            &mut stitch_used,
        )?;
        Ok((profile, scratch))
    };
    let sampler: Option<&mut crate::terrain_mods::BoundarySampler<'_>> =
        if req.sample_terrain_boundaries {
            Some(&mut boundary)
        } else {
            None
        };
    let mut sampled_ground_line_profiles = 0;
    let mut sample_ground_line = |ends| {
        let scratch = boundary_budget_bytes.saturating_sub(8 * 1024 + (TILE * TILE * 4) as u64);
        let profile = sample_ground_line_ends(boundary_sources[0], ends, scratch)?;
        sampled_ground_line_profiles += 1;
        Ok(profile)
    };
    let line_sampler: Option<&mut crate::terrain_mods::GroundLineSampler<'_>> =
        if req.can_sample_ground_line_ends() {
            Some(&mut sample_ground_line)
        } else {
            None
        };
    let native_affine_edges = req.grid.is_none()
        && req.extent.is_none()
        && req.downsample_factor.is_none()
        && grid.cell_size == 4.0
        && matches!(&crs, crate::crs::OutputCrs::Epsg(2275))
        && matches!(req.sources.as_slice(), [source] if source.base_overview.is_none())
        && matches!(
            version,
            crate::terrain_mods::RasVersion::V6_6 | crate::terrain_mods::RasVersion::V7_0_1
        );
    let mods_result = crate::terrain_mods::apply_version_with_samplers(
        &req.modification_layers,
        &grid,
        &mut values,
        version,
        crate::terrain_mods::ModificationScope {
            legacy_beta_named_ground: crate::terrain_mods::measured_named_beta(
                req.hecras_version.as_deref(),
            ),
            native_affine_edges,
        },
        sampler,
        line_sampler,
        profiler_sampler.as_ref(),
        Some(boundary_budget_bytes.saturating_sub(profiler_reserved)),
    );
    // A read failure surfaces as missing terrain; report it before the
    // modification result it may have turned into a refusal.
    profiler_read_error(boundary_sources.iter().copied())?;
    let mods = mods_result?;
    stitch_used |= profiler_sampler
        .as_ref()
        .is_some_and(|sampler| sampler.stitch_used());
    // The TIFF writer's rounding, once, after the modifications.
    for v in values.iter_mut() {
        if *v != NODATA {
            *v = quantize(*v as f64);
        }
    }
    let mods_seconds = mods_started.elapsed().as_secs_f64();
    let valid = values.iter().filter(|v| **v != NODATA).count() as u64;
    // Both request schemas run the /2 rule, so every receipt names it; a
    // schema 1 request is the /2 rule with no modification layers.
    let method_id = METHOD_ID;
    let mut report = json!({
        "method_id": method_id,
        "basis": BASIS_EXPORT,
        "grid": {"origin_x": grid.origin_x, "origin_y": grid.origin_y, "cell_size": grid.cell_size,
                  "width": grid.width, "height": grid.height},
        "sources": sources.iter().zip(&per_source).map(|(s, n)| json!({
            "path": s.terrain.path, "geo_transform": s.terrain.gt,
            "width": s.terrain.width, "height": s.terrain.height, "pixels": n,
            "cache": s.terrain.stats().cache,
        })).collect::<Vec<_>>(),
        "sample_seconds": sample_seconds,
        "export_tin": tin,
        "stitch_tin": {"supplied": req.stitch_tin.is_some(), "used": stitch_used},
        "modifications": {"layers": mods, "seconds": mods_seconds,
                          "hecras_version": req.hecras_version, "hecras_rule": version.rule()},
        "valid_pixels": valid,
        "seconds": started.elapsed().as_secs_f64(),
    });
    let overview_record = |source: &SourceData, overview_factor, output_factor| {
        let level_zero = &source.terrain;
        json!({
            "qualified": false,
            "factor": overview_factor,
            "output_factor": output_factor,
            "level_zero": {
                "path": level_zero.path, "geo_transform": level_zero.gt,
                "width": level_zero.width, "height": level_zero.height,
                "cache": level_zero.stats().cache,
            },
        })
    };
    if let Some(factor) = req.downsample_factor {
        report["downsample_factor"] = json!(factor);
        report["base_overview_perimeters"] = json!(
            sources
                .iter()
                .map(|s| s.perimeter_path.is_some())
                .collect::<Vec<_>>()
        );
        report["base_overviews"] = json!(
            originals
                .iter()
                .map(|source| {
                    source
                        .as_ref()
                        .map(|(s, overview, output)| overview_record(s, *overview, *output))
                })
                .collect::<Vec<_>>()
        );
    } else if let Some((source, overview, output)) = &originals[0] {
        report["base_overview"] = overview_record(source, *overview, *output);
    }
    if req.sample_terrain_boundaries {
        report["terrain_sampled_boundaries"] = json!({"enabled": true, "qualified": false});
    }
    if sampled_ground_line_profiles != 0 {
        report["modifications"]["terrain_sampled_ground_line_profiles"] =
            json!(sampled_ground_line_profiles);
    }
    Ok(Effective {
        grid,
        values,
        report,
    })
}

/// Report note for `epsg: 0` without `crs_geokeys` (accepted as in 0.19.0).
pub const EPSG_ZERO_WARNING: &str = "epsg 0 without crs_geokeys: the output is labelled ProjectedCSTypeGeoKey 0, which GDAL reads as a local CRS in metres; give crs_geokeys (any CRS) or a real EPSG code for a correct label";

/// Refuse a stored-map request whose terrain is not one source covered cell
/// for cell by the export lattice.
fn stored_map_lattice(req: &Request, sources: &[SourceData], grid: &Grid) -> Result<(), MapError> {
    let refuse = |why: String| {
        Err(MapError::Unsupported(format!(
            "basis {BASIS_STORED_MAP:?}: {why}"
        )))
    };
    if req.grid.is_some() || req.extent.is_some() {
        return refuse(
            "stored maps are written on the source's own grid; omit grid and extent".into(),
        );
    }
    if sources.len() > 1 {
        // Several sources compose on the export lattice only when every
        // source lies on it cell for cell (`stored_map_multi`).
        for s in sources {
            if let Err(why) = lattice_offset(&s.terrain, grid) {
                return refuse(why);
            }
        }
        return Ok(());
    }
    let t = &sources[0].terrain;
    if grid.width != t.width
        || grid.height != t.height
        || grid.origin_x != t.gt[0]
        || grid.origin_y != t.gt[3]
    {
        return refuse(format!(
            "the export lattice ({}x{} at {}, {}) does not cover the source ({}x{} at {}, {}) cell for cell",
            grid.width,
            grid.height,
            grid.origin_x,
            grid.origin_y,
            t.width,
            t.height,
            t.gt[0],
            t.gt[3]
        ));
    }
    Ok(())
}

/// Rule identifier of the multi-source composition on the stored-map basis.
pub const STORED_MAP_COMPOSITION_ID: &str = "rasmapper-stored-map-composition/2";
const LEGACY_STORED_MAP_COMPOSITION_ID: &str = "rasmapper-stored-map-composition/1";

/// Cell offset of a source on the stored-map lattice, or why it is not on it.
fn lattice_offset(t: &NativeTerrain, grid: &Grid) -> Result<(usize, usize), String> {
    let cell = grid.cell_size;
    if (t.gt[1] - cell).abs() > cell * 1e-12 {
        return Err(format!(
            "{}: cell size {} differs from the lattice's {cell}; RAS Mapper writes each source's stored map on its own grid, which one raster cannot hold",
            t.path, t.gt[1]
        ));
    }
    let col = near_integer((t.gt[0] - grid.origin_x) / cell);
    let row = near_integer((grid.origin_y - t.gt[3]) / cell);
    if col.fract() != 0.0 || row.fract() != 0.0 || col < 0.0 || row < 0.0 {
        return Err(format!(
            "{}: origin is not a whole number of cells from the lattice origin; RAS Mapper writes each source's stored map on its own grid, which one raster cannot hold",
            t.path
        ));
    }
    let (col, row) = (col as usize, row as usize);
    if col + t.width > grid.width || row + t.height > grid.height {
        return Err(format!("{}: source extends beyond the lattice", t.path));
    }
    Ok((col, row))
}

/// The stored-map basis for several sources on one lattice
/// (`rasmapper-stored-map-composition/2`, measured on RAS Mapper 7.0.1 stored
/// maps): sources are drawn in priority order, each over the ones before it.
/// A lower source draws its own valid cells except (a) under the 8-connected
/// interior of a higher-priority source and (b) on a higher source's edge
/// ring (valid there, not interior) unless the cell is in the lower source's
/// own interior. Clamp the 7.0.1 interior test only at the outer bounds of
/// the union lattice. Cells outside the source at internal edges count as
/// invalid. RAS
/// Mapper's per-source stored map of a lower source is masked this way, and
/// the composed map (its VRT, sources in priority order) shows the later
/// source on the ring. Then the modifications on the lattice, no rounding.
///
/// RAS Mapper composes depth maps, not terrains: on a ring cell where the
/// lower source is dry and the higher one wet, its VRT shows the higher
/// source's depth. One terrain cannot hold both; this composition gives the
/// lower source's terrain there (measured: 92 of 95 residual pixels in two
/// 6.87M-pixel experiments).
#[allow(clippy::too_many_arguments)]
fn stored_map_multi(
    req: &Request,
    base: &Path,
    sources: &[SourceData],
    grid: Grid,
    mut values: Vec<f32>,
    mod_budget: u64,
    pool: &rayon::ThreadPool,
    started: Instant,
) -> Result<Effective, MapError> {
    let width = grid.width;
    let version = crate::terrain_mods::RasVersion::parse(req.hecras_version.as_deref())?;
    let clamp_edges = version == crate::terrain_mods::RasVersion::V7_0_1;
    // Per lattice cell: COVERED (inside the 8-connected interior of a source
    // drawn so far) and FOOTPRINT (valid in a source drawn so far).
    const COVERED: u8 = 1;
    const FOOTPRINT: u8 = 2;
    let mut drawn_by = vec![0_u8; grid.width * grid.height];
    let mut records = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let t = &source.terrain;
        let (col0, row0) = lattice_offset(t, &grid).map_err(MapError::Unsupported)?;
        let (bw, bh) = t.block;
        let blocks_x = t.width.div_ceil(bw);
        // The source's valid cells (one byte per cell), then its draw.
        let mut valid = vec![false; t.width * t.height];
        let results: Vec<Result<(), MapError>> = pool.install(|| {
            valid
                .par_chunks_mut(bh * t.width)
                .enumerate()
                .map(|(by, rows)| {
                    for bx in 0..blocks_x {
                        let win = t.block_window(bx, by);
                        let block = t.get_block(bx, by)?;
                        for r in 0..win.height {
                            let src = &block[r * win.width..][..win.width];
                            let dst = &mut rows[r * t.width + win.x..][..win.width];
                            for (d, s) in dst.iter_mut().zip(src) {
                                *d = t.classify(*s).is_some_and(|v| v.is_finite());
                            }
                        }
                    }
                    Ok(())
                })
                .collect()
        });
        for r in results {
            r?;
        }
        let top = clamp_edges && row0 == 0;
        let bottom = clamp_edges && row0 + t.height == grid.height;
        let left = clamp_edges && col0 == 0;
        let right = clamp_edges && col0 + t.width == grid.width;
        // Repeated neighbors after clamping do not change an all-valid test.
        let interior = |r: usize, c: usize| {
            (r > 0 || top)
                && (c > 0 || left)
                && (r + 1 < t.height || bottom)
                && (c + 1 < t.width || right)
                && (r.saturating_sub(1)..=(r + 1).min(t.height - 1)).all(|rr| {
                    (c.saturating_sub(1)..=(c + 1).min(t.width - 1))
                        .all(|cc| valid[rr * t.width + cc])
                })
        };
        let mut drawn = 0_u64;
        let mut hidden = 0_u64;
        for by in 0..t.height.div_ceil(bh) {
            for bx in 0..blocks_x {
                let win = t.block_window(bx, by);
                let block = t.get_block(bx, by)?;
                for r in 0..win.height {
                    let sr = by * bh + r;
                    let out = (row0 + sr) * width + col0;
                    for c in 0..win.width {
                        let sc = win.x + c;
                        if !valid[sr * t.width + sc] {
                            continue;
                        }
                        // Hidden under a higher source's interior, and on a
                        // higher source's edge ring unless interior itself.
                        let flags = drawn_by[out + sc];
                        if flags & COVERED != 0 || (flags & FOOTPRINT != 0 && !interior(sr, sc)) {
                            hidden += 1;
                            continue;
                        }
                        values[out + sc] = block[r * win.width + c];
                        drawn += 1;
                    }
                }
            }
        }
        if index + 1 < sources.len() {
            for r in 0..t.height {
                for c in 0..t.width {
                    if valid[r * t.width + c] {
                        let cell = &mut drawn_by[(row0 + r) * width + col0 + c];
                        *cell |= FOOTPRINT;
                        if interior(r, c) {
                            *cell |= COVERED;
                        }
                    }
                }
            }
        }
        records.push(json!({
            "path": t.path, "geo_transform": t.gt, "width": t.width, "height": t.height,
            "lattice_offset": [col0, row0], "pixels": drawn, "hidden_by_higher_priority": hidden,
            "cache": t.stats().cache,
        }));
    }
    drop(drawn_by);
    let sample_seconds = started.elapsed().as_secs_f64();
    let mods_started = Instant::now();
    let (mods, stitch_used) =
        apply_modifications(req, base, sources, &grid, &mut values, version, mod_budget)?;
    let mods_seconds = mods_started.elapsed().as_secs_f64();
    let valid = values.iter().filter(|v| **v != NODATA).count() as u64;
    let report = json!({
        "method_id": METHOD_ID,
        "basis": BASIS_STORED_MAP,
        "basis_rule_id": STORED_MAP_RULE_ID,
        "composition": {"rule_id": if clamp_edges { STORED_MAP_COMPOSITION_ID } else { LEGACY_STORED_MAP_COMPOSITION_ID },
                         "order": "priority order, each source over the ones before it",
                         "mask": "a lower source is hidden under any higher source's 8-connected interior, and on its edge ring unless interior itself",
                         "clamp_outer_lattice_edges": clamp_edges},
        "grid": {"origin_x": grid.origin_x, "origin_y": grid.origin_y, "cell_size": grid.cell_size,
                  "width": grid.width, "height": grid.height},
        "modification_lattice": {"origin_x": grid.origin_x, "origin_y": grid.origin_y,
                  "cell_size": grid.cell_size, "width": grid.width, "height": grid.height},
        "sources": records,
        "sample_seconds": sample_seconds,
        "export_tin": null,
        "stitch_tin": {"supplied": req.stitch_tin.is_some(), "used": stitch_used},
        "modifications": {"layers": mods, "seconds": mods_seconds,
                          "hecras_version": req.hecras_version, "hecras_rule": version.rule()},
        "rounding": "none",
        "valid_pixels": valid,
        "seconds": started.elapsed().as_secs_f64(),
    });
    Ok(Effective {
        grid,
        values,
        report,
    })
}

/// The stored-map basis (module docs): the source's cells, the modifications
/// on the export lattice, no rounding; written on the source's GeoTIFF grid.
#[allow(clippy::too_many_arguments)]
fn stored_map(
    req: &Request,
    base: &Path,
    sources: &[SourceData],
    lattice: Grid,
    mut values: Vec<f32>,
    mod_budget: u64,
    pool: &rayon::ThreadPool,
    started: Instant,
) -> Result<Effective, MapError> {
    let t = &sources[0].terrain;
    let width = t.width;
    let (bw, bh) = t.block;
    let blocks_x = t.width.div_ceil(bw);
    // One source block row per task, each writing only its own rows.
    let rows: Vec<Result<u64, MapError>> = pool.install(|| {
        values
            .par_chunks_mut(bh * width)
            .enumerate()
            .map(|(by, out)| {
                let mut n = 0_u64;
                for bx in 0..blocks_x {
                    let win = t.block_window(bx, by);
                    let block = t.get_block(bx, by)?;
                    for r in 0..win.height {
                        let src = &block[r * win.width..][..win.width];
                        let dst = &mut out[r * width + win.x..][..win.width];
                        for (d, s) in dst.iter_mut().zip(src) {
                            if let Some(v) = t.classify(*s)
                                && v.is_finite()
                            {
                                *d = *s;
                                n += 1;
                            }
                        }
                    }
                }
                Ok(n)
            })
            .collect()
    });
    let mut source_pixels = 0_u64;
    for r in rows {
        source_pixels += r?;
    }
    let sample_seconds = started.elapsed().as_secs_f64();
    let mods_started = Instant::now();
    let version = crate::terrain_mods::RasVersion::parse(req.hecras_version.as_deref())?;
    let (mods, stitch_used) = apply_modifications(
        req,
        base,
        sources,
        &lattice,
        &mut values,
        version,
        mod_budget,
    )?;
    let mods_seconds = mods_started.elapsed().as_secs_f64();
    let valid = values.iter().filter(|v| **v != NODATA).count() as u64;
    let grid = Grid {
        origin_x: t.gt[0],
        origin_y: t.gt[3],
        cell_size: t.gt[1],
        width: t.width,
        height: t.height,
    };
    let report = json!({
        "method_id": METHOD_ID,
        "basis": BASIS_STORED_MAP,
        "basis_rule_id": STORED_MAP_RULE_ID,
        "grid": {"origin_x": grid.origin_x, "origin_y": grid.origin_y, "cell_size": grid.cell_size,
                  "width": grid.width, "height": grid.height},
        "modification_lattice": {"origin_x": lattice.origin_x, "origin_y": lattice.origin_y,
                  "cell_size": lattice.cell_size, "width": lattice.width, "height": lattice.height},
        "sources": [{
            "path": t.path, "geo_transform": t.gt, "width": t.width, "height": t.height,
            "pixels": source_pixels, "cache": t.stats().cache,
        }],
        "sample_seconds": sample_seconds,
        "export_tin": null,
        "stitch_tin": {"supplied": req.stitch_tin.is_some(), "used": stitch_used},
        "modifications": {"layers": mods, "seconds": mods_seconds,
                          "hecras_version": req.hecras_version, "hecras_rule": version.rule()},
        "rounding": "none",
        "valid_pixels": valid,
        "seconds": started.elapsed().as_secs_f64(),
    });
    Ok(Effective {
        grid,
        values,
        report,
    })
}

/// Write `effective` as a tiled float32 GeoTIFF with nodata -9999.
pub fn write_geotiff(path: &Path, effective: Effective, epsg: u32) -> Result<(), MapError> {
    write_geotiff_crs(path, effective, &crate::crs::OutputCrs::Epsg(epsg))
}

/// [`write_geotiff`] with an EPSG code or verbatim GeoKeys (added after terrio
/// closes the file; pixels and the other tags are unchanged).
pub fn write_geotiff_crs(
    path: &Path,
    effective: Effective,
    crs: &crate::crs::OutputCrs,
) -> Result<(), MapError> {
    use wbraster::{DataType, Raster, raster::RasterData};
    let g = effective.grid;
    let transform = g.transform();
    let raster = Raster {
        cols: g.width,
        rows: g.height,
        bands: 1,
        x_min: transform[0],
        y_min: transform[3] + transform[5] * g.height as f64,
        cell_size_x: transform[1],
        cell_size_y: -transform[5],
        nodata: NODATA as f64,
        data_type: DataType::F32,
        crs: crate::geotiff::crs_info(crs),
        metadata: Vec::new(),
        data: RasterData::F32(effective.values),
    };
    let dataset =
        terrio::RasterDataset::with_driver(raster, terrio::formats::RasterDriver::GTiff, true);
    let options = terrio::RasterWriteOptions {
        compression: Some("DEFLATE".into()),
        geo_transform: Some(transform),
        creation_options: vec![
            ("TILED".into(), "YES".into()),
            ("BLOCKXSIZE".into(), "256".into()),
            ("BLOCKYSIZE".into(), "256".into()),
        ],
        ..Default::default()
    };
    let text = path
        .to_str()
        .ok_or_else(|| invalid("output path is not UTF-8"))?;
    crate::terrio_pool::call(|| terrio::write_raster_dataset(&dataset, text, &options))?
        .map_err(|e| invalid(format!("effective terrain GeoTIFF write: {e}")))?;
    crate::geotiff::finish_crs(path, crs)
}

/// CLI entry: compute and write `effective_terrain.tif` and `report.json`.
pub fn run(req: &Request, base: &Path, out: &Path) -> Result<Value, MapError> {
    let crs = req.output_crs()?;
    let effective = compute(req, base)?;
    std::fs::create_dir_all(out)?;
    let mut report = effective.report.clone();
    let tif = out.join("effective_terrain.tif");
    let partial = out.join("effective_terrain.partial.tif");
    let write_started = Instant::now();
    write_geotiff_crs(&partial, effective, &crs)?;
    std::fs::rename(&partial, &tif)?;
    if crs.geokeys().is_some() {
        report["output_crs"] = crs.echo();
    }
    if crs == crate::crs::OutputCrs::Epsg(0) {
        report["crs_warning"] = EPSG_ZERO_WARNING.into();
    }
    report["status"] = "complete".into();
    report["output"] = tif.display().to_string().into();
    report["write_seconds"] = write_started.elapsed().as_secs_f64().into();
    report["terrio_pool"] = crate::terrio_pool::status();
    crate::sink::write_json(&out.join("report.json"), &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_perimeter_supplies_three_corners_at_a_tile_boundary() {
        let mut perimeter = vec![999.0_f32; TILE_PERIMETER_VALUES * 2];
        perimeter[TILE - 1] = 120.0;
        perimeter[TILE * 2 - 1] = 160.0;
        perimeter[TILE * 2] = 140.0;
        let band = Band {
            row0: TILE - 1,
            rows: 2,
            width: TILE + 1,
            values: vec![100.0; 2 * (TILE + 1)],
            footprint: vec![true; 2 * (TILE + 1)],
            perimeters: Some(PerimeterBand {
                tile_row0: 0,
                tiles_x: 2,
                nodata: NODATA,
                bytes: perimeter.into_iter().flat_map(f32::to_le_bytes).collect(),
            }),
        };
        assert_eq!(
            interpolate(&band, TILE - 1, TILE - 1, 0.25, 0.5),
            Some(render_block([100.0, 120.0, 140.0, 160.0], 0.25, 0.5))
        );
    }

    #[test]
    fn registered_overview_retains_level_zero_spacing_at_a_fractional_void_corner() {
        let base_gt = [761_000.0, 8.000000004, 0.0, 3_800_000.0, 0.0, -8.000000004];
        let original = SourceLattice::new(&base_gt, 641, 641);
        let overview = SourceLattice::with_registered_cell(
            base_gt[0],
            base_gt[3],
            321,
            321,
            original.cell * 2.0,
        );
        assert_eq!(overview.cell, 16.000000008000146);
        assert_eq!(overview.q_col0.max(overview.q_row0), 16.000000007999915);
    }

    #[test]
    fn base_overview_uses_level_zero_for_boundaries_and_reserves_both_caches() {
        let dir = std::env::temp_dir().join(format!(
            "effective-terrain-base-overview-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut sources = Vec::new();
        for (name, width, cell_size, z) in [("fine", 16, 1.0, 100.0), ("coarse", 8, 2.0, 500.0)] {
            let tif = format!("{name}.tif");
            let mask = format!("{name}.mask");
            write_geotiff(
                &dir.join(&tif),
                Effective {
                    grid: Grid {
                        origin_x: 0.0,
                        origin_y: 16.0,
                        cell_size,
                        width,
                        height: width,
                    },
                    values: vec![z; width * width],
                    report: Value::Null,
                },
                2277,
            )
            .unwrap();
            let mut bytes = vec![0; TILE * TILE];
            for row in bytes.as_chunks_mut::<TILE>().0.iter_mut().take(width - 1) {
                row[..width - 1].fill(1);
            }
            std::fs::write(dir.join(&mask), bytes).unwrap();
            sources.push(json!({
                "path": tif,
                "mask": {"path": mask, "dtype": "|u1", "shape": [1, 65536]}
            }));
        }
        let overview = sources.pop().unwrap();
        sources[0]["base_overview"] = overview;
        let mut req: Request = serde_json::from_value(json!({
            "schema": SCHEMA,
            "epsg": 2277,
            "crs_identity": {"kind": "epsg"},
            "sources": sources,
            "grid": {"origin_x": 0.0, "origin_y": 16.0, "cell_size": 2.0, "width": 8, "height": 8},
            "threads": 1,
            "max_working_bytes": 1 << 26,
            "modifications": 1,
            "sample_terrain_boundaries": true,
            "modification_layers": [{
                "kind": "polygon",
                "name": "sampled",
                "priority": 0,
                "features": [{
                    "rings": [[[3.0, 13.0], [13.0, 13.0], [13.0, 3.0], [3.0, 3.0]]],
                    "generate_boundary": true,
                    "elevation_type": "SetValue",
                    "elevation": 0.0
                }],
                "control_points": [{"x": 7.0, "y": 9.0, "elevation": 50.0}]
            }]
        }))
        .unwrap();
        let with_overview = compute(&req, &dir).unwrap();
        let overview = req.sources[0].base_overview.take();
        let level_zero_only = compute(&req, &dir).unwrap();
        assert_eq!(with_overview.values[0], 500.0);
        assert_eq!(level_zero_only.values[0], 100.0);
        let inside = 2 * 8 + 2;
        assert!((50.0..100.0).contains(&level_zero_only.values[inside]));
        assert_eq!(with_overview.values[inside], level_zero_only.values[inside]);
        assert_eq!(with_overview.report["base_overview"]["factor"], 2);
        assert_eq!(
            with_overview.report["base_overview"]["level_zero"]["cache"]["budget_bytes"],
            8 << 20
        );
        assert_eq!(
            with_overview.report["sources"][0]["cache"]["budget_bytes"],
            8 << 20
        );
        assert!(level_zero_only.report.get("base_overview").is_none());

        req.sources[0].base_overview = overview;
        req.grid.as_mut().unwrap().origin_x = 2.0;
        let error = compute(&req, &dir).err().unwrap();
        assert!(error.to_string().contains("full aligned output grid"));
        req.grid.as_mut().unwrap().origin_x = 0.0;
        req.max_working_bytes = 2 << 20;
        let error = compute(&req, &dir).err().unwrap();
        assert!(matches!(error, MapError::Budget(_)));
        assert!(
            error
                .to_string()
                .contains("source caches and sampler scratch")
        );

        req.extent = Some([0.0, 0.0, 16.0, 16.0]);
        assert!(
            req.validate()
                .unwrap_err()
                .to_string()
                .contains("without extent")
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn stitch_files(
        dir: &Path,
        name: &str,
        points: &[[f64; 4]],
        triangles: &[[i32; 3]],
    ) -> StitchTin {
        let pb: Vec<u8> = points
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let tb: Vec<u8> = triangles
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        std::fs::write(dir.join(format!("{name}.points")), pb).unwrap();
        std::fs::write(dir.join(format!("{name}.triangles")), tb).unwrap();
        serde_json::from_value(json!({
            "points": {"path": format!("{name}.points"), "dtype": "<f8", "shape": [points.len(), 4]},
            "triangles": {"path": format!("{name}.triangles"), "dtype": "<i4", "shape": [triangles.len(), 3]}
        }))
        .unwrap()
    }

    #[test]
    fn stitch_reader_checks_lengths_budget_and_finite_elevations() {
        let dir =
            std::env::temp_dir().join(format!("effective-terrain-stitch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tri = [[0, 1, 2]];
        let good = [
            [0.0, 0.0, 1.0, f64::NAN],
            [10.0, 0.0, 2.0, f64::NAN],
            [0.0, 10.0, 3.0, f64::NAN],
        ];
        // A NaN cell size (the fourth field) is not used and is accepted.
        let desc = stitch_files(&dir, "good", &good, &tri);
        assert!(
            read_stitch_tin(Some(&desc), &dir, 1 << 20)
                .unwrap()
                .is_some()
        );
        // Nonfinite elevations never reach the profiler.
        for z in [f64::NAN, f64::INFINITY] {
            let mut bad = good;
            bad[1][2] = z;
            let desc = stitch_files(&dir, "bad", &bad, &tri);
            let error = read_stitch_tin(Some(&desc), &dir, 1 << 20).err().unwrap();
            assert!(matches!(error, MapError::Invalid(_)), "{error}");
            assert!(error.to_string().contains("nonfinite"));
        }
        // The arrays and index must fit the allowance before anything is read.
        let error = read_stitch_tin(Some(&desc), &dir, 64).err().unwrap();
        assert!(matches!(error, MapError::Budget(_)), "{error}");
        // A shape larger than the file is refused from the file length.
        let mut long = desc.clone();
        long.points.shape[0] = usize::MAX / 64;
        let error = read_stitch_tin(Some(&long), &dir, u64::MAX).err().unwrap();
        assert!(
            matches!(error, MapError::Invalid(_) | MapError::Budget(_)),
            "{error}"
        );
        // No triangles: nothing to sample.
        let empty = stitch_files(&dir, "empty", &good, &[]);
        assert!(
            read_stitch_tin(Some(&empty), &dir, 1 << 20)
                .unwrap()
                .is_none()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn terrain_profiler_serves_7_0_1_ground_lines_only() {
        let dir =
            std::env::temp_dir().join(format!("effective-terrain-profiler-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_geotiff(
            &dir.join("src.tif"),
            Effective {
                grid: Grid {
                    origin_x: 0.0,
                    origin_y: 16.0,
                    cell_size: 1.0,
                    width: 16,
                    height: 16,
                },
                values: vec![100.0; 16 * 16],
                report: Value::Null,
            },
            2277,
        )
        .unwrap();
        let mut bytes = vec![0; TILE * TILE];
        for row in bytes.as_chunks_mut::<TILE>().0.iter_mut().take(15) {
            row[..15].fill(1);
        }
        std::fs::write(dir.join("src.mask"), bytes).unwrap();
        // A stitch TIN over the whole source, at another elevation.
        let stitch = stitch_files(
            &dir,
            "stitch",
            &[
                [-50.0, -50.0, 7.0, 1.0],
                [80.0, -50.0, 7.0, 1.0],
                [-50.0, 80.0, 7.0, 1.0],
            ],
            &[[0, 1, 2]],
        );
        let request = |version: Option<&str>, explicit: bool, units: &str| -> Request {
            let req = serde_json::from_value::<Request>(json!({
                "schema": SCHEMA,
                "epsg": 2277,
                "crs_identity": {"kind": "epsg"},
                "sources": [{"path": "src.tif", "mask": {"path": "src.mask", "dtype": "|u1", "shape": [1, 65536]}}],
                "threads": 1,
                "max_working_bytes": 1 << 26,
                "modifications": 1,
                "hecras_version": version,
                "sample_terrain_boundaries": explicit,
                "modification_layers": [{
                    "kind": "ground_line", "name": "g", "priority": 0, "subtype": "levee",
                    "length_units": units,
                    "features": [{"elevation_type": "SetValue", "top_width": 2.0, "left_slope": 1.0,
                                  "right_slope": 1.0, "max_reach": 4.0,
                                  "points": [[3.0, 8.0], [12.0, 8.0]], "profile": []}]
                }]
            }));
            let mut req: Request = req.unwrap();
            req.stitch_tin = Some(stitch.clone());
            req
        };
        let centre = |e: &Effective| e.values[7 * e.grid.width + 7];
        // 7.0.1 with explicit polygon-boundary sampling: a profile-less ground
        // line in meters still takes the terrain profiler's end elevations.
        // The source covers both ends, so the stitch TIN is supplied, unused.
        for explicit in [false, true] {
            let e = compute(&request(None, explicit, "meters"), &dir).unwrap();
            assert_eq!(centre(&e), 100.0, "explicit {explicit}");
            assert_eq!(e.report["stitch_tin"]["supplied"], true);
            assert_eq!(e.report["stitch_tin"]["used"], false);
        }
        // The 6.6 short-profile path samples level-0 endpoints itself: the
        // stitch TIN is never opened, so missing files do not fail it.
        let mut req = request(Some("6.6"), false, "feet");
        req.stitch_tin.as_mut().unwrap().points.path = "missing.points".into();
        req.stitch_tin.as_mut().unwrap().triangles.path = "missing.triangles".into();
        let e = compute(&req, &dir).unwrap();
        assert_eq!(centre(&e), 100.0);
        assert_eq!(e.report["stitch_tin"]["used"], false);
        // Under 7.0.1 the profiler reads the (missing) stitch TIN.
        let mut req = request(None, false, "feet");
        req.stitch_tin = req.stitch_tin.take().map(|mut t| {
            t.points.path = "missing.points".into();
            t
        });
        assert!(compute(&req, &dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stored_map_profiler_deducts_live_source_cache() {
        let dir = std::env::temp_dir().join(format!(
            "effective-terrain-stored-cache-budget-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 512 x 512 stored map: 1 MiB output plus a 1 MiB source block cache
        // floor and 512 KiB of profiler mask cache. Under a 3 MiB request limit,
        // only 512 KiB remain for the stitch TIN; a ~781 KiB point array must
        // be refused, and must succeed once the limit rises to 4 MiB.
        write_geotiff(
            &dir.join("src.tif"),
            Effective {
                grid: Grid {
                    origin_x: 0.0,
                    origin_y: 512.0,
                    cell_size: 1.0,
                    width: 512,
                    height: 512,
                },
                values: vec![100.0; 512 * 512],
                report: Value::Null,
            },
            2277,
        )
        .unwrap();
        let mask = vec![1_u8; 4 * TILE * TILE];
        std::fs::write(dir.join("src.mask"), mask).unwrap();
        let mut pts = vec![[0.0, 0.0, 10.0, 1.0]; 25_000];
        pts[0] = [-50.0, -50.0, 7.0, 1.0];
        pts[1] = [600.0, -50.0, 7.0, 1.0];
        pts[2] = [-50.0, 600.0, 7.0, 1.0];
        let stitch = stitch_files(&dir, "stitch", &pts, &[[0, 1, 2]]);
        let request = |max_working_bytes: u64| -> Request {
            let mut req: Request = serde_json::from_value(json!({
                "schema": SCHEMA,
                "basis": BASIS_STORED_MAP,
                "epsg": 2277,
                "crs_identity": {"kind": "epsg"},
                "sources": [{"path": "src.tif", "mask": {"path": "src.mask", "dtype": "|u1", "shape": [4, 65536]}}],
                "threads": 1,
                "max_working_bytes": max_working_bytes,
                "modifications": 1,
                "modification_layers": [{
                    "kind": "ground_line", "name": "g", "priority": 0, "subtype": "levee",
                    "features": [{"elevation_type": "SetValue", "top_width": 2.0, "left_slope": 1.0,
                                  "right_slope": 1.0, "max_reach": 4.0,
                                  "points": [[10.0, 100.0], [50.0, 100.0]], "profile": []}]
                }]
            }))
            .unwrap();
            req.stitch_tin = Some(stitch.clone());
            req
        };
        let err = compute(&request(3 << 20), &dir).err().unwrap();
        assert!(matches!(err, MapError::Budget(_)), "{err}");
        let ok = compute(&request(4 << 20), &dir).unwrap();
        assert_eq!(ok.report["basis"], BASIS_STORED_MAP);
        // When remaining budget after output + source cache is below the 512 KiB
        // profiler mask reservation, sampling must return Budget, while the
        // non-sampling path (stored profile) stays independent and succeeds.
        let mut tight_sampling = request((2 << 20) + (256 << 10));
        tight_sampling.stitch_tin = None;
        let err = compute(&tight_sampling, &dir).err().unwrap();
        assert!(matches!(err, MapError::Budget(_)), "{err}");
        let mut tight_stored = request((2 << 20) + (256 << 10));
        tight_stored.stitch_tin = None;
        if let crate::terrain_mods::Layer::GroundLine { features, .. } =
            &mut tight_stored.modification_layers[0]
        {
            features[0].profile = vec![[0.0, 105.0], [40.0, 105.0]];
        }
        assert!(compute(&tight_stored, &dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nondrawing_7_0_1_ground_line_skips_stitch_tin() {
        let dir = std::env::temp_dir().join(format!(
            "effective-terrain-nondrawing-gl-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        write_geotiff(
            &dir.join("src.tif"),
            Effective {
                grid: Grid {
                    origin_x: 0.0,
                    origin_y: 16.0,
                    cell_size: 1.0,
                    width: 16,
                    height: 16,
                },
                values: vec![100.0; 16 * 16],
                report: Value::Null,
            },
            2277,
        )
        .unwrap();
        let mut bytes = vec![0; TILE * TILE];
        for row in bytes.as_chunks_mut::<TILE>().0.iter_mut().take(15) {
            row[..15].fill(1);
        }
        std::fs::write(dir.join("src.mask"), bytes).unwrap();
        let missing_stitch: StitchTin = serde_json::from_value(json!({
            "points": {"path": "missing.points", "dtype": "<f8", "shape": [3, 4]},
            "triangles": {"path": "missing.triangles", "dtype": "<i4", "shape": [1, 3]}
        }))
        .unwrap();
        let build = |max_reach: Value| -> Request {
            let mut req: Request = serde_json::from_value(json!({
                "schema": SCHEMA,
                "epsg": 2277,
                "crs_identity": {"kind": "epsg"},
                "sources": [{"path": "src.tif", "mask": {"path": "src.mask", "dtype": "|u1", "shape": [1, 65536]}}],
                "threads": 1,
                "max_working_bytes": 1 << 26,
                "modifications": 1,
                "modification_layers": [{
                    "kind": "ground_line", "name": "g", "priority": 0, "subtype": "levee",
                    "length_units": "feet",
                    "features": [{"elevation_type": "SetValue", "top_width": 2.0, "left_slope": 1.0,
                                  "right_slope": 1.0, "max_reach": max_reach,
                                  "points": [[3.0, 8.0], [12.0, 8.0]], "profile": []}]
                }]
            }))
            .unwrap();
            req.stitch_tin = Some(missing_stitch.clone());
            req
        };
        // Zero-reach and NaN-reach ground lines draw nothing and must not open
        // the stitch TIN.
        for reach in [json!(0.0), Value::Null] {
            let e = compute(&build(reach), &dir).unwrap();
            assert_eq!(e.report["stitch_tin"]["used"], false);
        }
        // A drawing ground line still opens the supplied stitch TIN.
        assert!(compute(&build(json!(4.0)), &dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
