//! RAS Mapper terrain modifications on the effective terrain
//! (`rasmapper-effective-terrain/2`).
//!
//! Ground lines and ellipses follow RasMapperLib 7.0.1's export arithmetic as
//! described by an interoperability study of RasMapperLib 7.0.1 (prose
//! findings only; no vendor code used or copied). Polygons keep the rule
//! fitted pixel by pixel against
//! `RasTerrain.export_rasmapper_terrain(downsample_factor=1,
//! rasterize_modifications=True)`. Measured results are in `method_record`.
//!
//! * **Ground lines** (`Type=Levee`, subtype `Levee` = high ground, `Channel` =
//!   channel) without a `System Name`. Each feature becomes a ribbon TIN that
//!   is rasterized per 256-pixel output tile:
//!   - *Profile.* Stations (binary32) are shifted so the first is 0; stations
//!     more than 0.01 beyond the centerline length are clamped to it (nearer
//!     ones stay where they are); the first elevation per station wins. Every centerline segment longer than 100 ft (100/3.281 m)
//!     adds stations at 100, 200, ... from a running start that only advances
//!     over such long segments (RAS Mapper's own arithmetic, reproduced). If
//!     the last station falls more than 0.01 short of the length, the length
//!     is appended with the last elevation. Queries are RAS Mapper's binary32
//!     linear interpolation (slope first), clamped at both ends.
//!   - *Offset lines.* Toes at `Max Reach / 2` and ridges at `Top Width / 2`
//!     on each side, M = centerline station. At a joint the previous and next
//!     offset segments meet in one point when they intersect (M averaged);
//!     otherwise the previous end, an arc around the vertex (chords split while
//!     the chord midpoint lies within 0.95 radius of the vertex) and the next
//!     start are emitted. Ends are square. Self-intersections are trimmed
//!     (the farthest later segment crossing a segment wins, M averaged), and
//!     the profile stations are injected where M crosses them.
//!   - *Elevations.* Centre and ridges take the profile at their station; the
//!     toes are `(Max Reach/2 - Top Width/2) / slope` below (levee) or above
//!     (channel); slopes are horizontal : vertical, 0 is read as 0.001. With
//!     `Max Reach <= Top Width` the toes fold inside the ridges and their
//!     strips draw nothing.
//!   - *TIN.* Five ribbons (left toe, left ridge, centre, right ridge, right
//!     toe; consecutive points within 0.01 dropped) zipped pairwise by the
//!     shorter diagonal (ties advance the right ribbon), fanned at the end.
//!     This is not a Delaunay triangulation.
//!   - *Raster.* The export TIN's edge-function rasterizer
//!     (`export_tin::rasterize`) per output tile: inclusive edges, the last
//!     triangle of the feature wins, clockwise (folded) triangles draw
//!     nothing. Features are never dropped for being narrow (the export
//!     forces rendering).
//!   - Features with `Top Width <= 0` or `Max Reach <= 0`, or a NaN Max
//!     Reach, change nothing; a NaN slope is read as 3, a negative slope is
//!     used as is (the toe moves to the other side). A NaN Top Width with a
//!     finite Max Reach makes RAS Mapper's export fail and is refused.
//!   - *Control points* of the layer within the feature's Elev Pt Tolerance
//!     of the centerline set the profile at the station of their nearest
//!     centerline point (after the stored stations, so they win), in the
//!     order of RAS Mapper's control-point quadtree query (the last point at
//!     a shared station wins; `cp_quadtree`); with no stored profile the ends
//!     take the elevations of the first and last such point.
//!   - *No profile, no control point in the layer* (7.0.1 rule): RAS
//!     Mapper's default profile, the unmodified terrain at the first and
//!     last vertex (`terrain_profile::TerrainSampler::point`) at stations 0
//!     and the length, not densified.
//! * **Named ground lines** (non-empty `System Name`, also a lone feature)
//!   follow RAS Mapper's system path:
//!   - *Joining.* In feature-ID order, an unassigned named feature starts a
//!     system; features with the same name, elevation type and Elev Pt
//!     Tolerance whose end lies within 60 ft of the system's first point are
//!     prepended (nearest first), and those whose start lies within 60 ft of
//!     its last point appended. The centerline is the members' vertices
//!     concatenated (a junction vertex appears twice).
//!   - *Profile and control cross sections.* Member profiles are concatenated:
//!     each member's stations are offset by the last station so far; its
//!     first point is not added to the profile but becomes a control cross
//!     section (station, elevation, Top Width, slopes, Max Reach, Transition
//!     Percent; Max Reach <= 0 is read as 2 x Top Width). Control cross
//!     sections enter the profile before the stored stations, so at a
//!     junction the next feature's start elevation wins. Densification as
//!     for single features (100 ft, or 30.48 m in SI). A last cross section
//!     is added at the end of the system with the last cross section's
//!     template.
//!   - *Sections.* Between consecutive cross sections, cross-section lines
//!     (perpendicular to the chord half a reach up and down the centerline)
//!     carry the trapezoid (toe, ridge, ridge, toe; a template whose Top Width
//!     equals Max Reach is narrowed by 0.01). When the template changes and
//!     Transition Percent is positive, the section ends Top Width x Transition
//!     Percent before the next cross section (that station enters the centre
//!     profile); a NaN Transition Percent adds nothing. Toe and ridge lines
//!     are stream lines grown from the centerline to the cross-section points
//!     in 4-16 lateral steps (resampled, smoothly blended between the
//!     upstream and downstream offsets, Douglas-Peucker filtered, trimmed at
//!     crossings).
//!   - *Elevations.* As for single features, with Max Reach, Top Width and
//!     slopes interpolated linearly by station between cross sections.
//!   - The system is drawn once, in the place of its highest feature ID,
//!     with the five-ribbon TIN and rasterizer above.
//! * **Polygons** (one ring) with a constant elevation and no control point
//!   inside: pixel centres inside (even-odd). Otherwise (boundary elevations,
//!   shape Z or a control point inside) RAS Mapper's perimeter TIN:
//!   - *Perimeter profile.* With boundary elevations on, control points
//!     within the Elev Pt Tolerance of the perimeter give the profile (at
//!     their nearest perimeter station); without such points the stored
//!     perimeter profile is used, and without a stored profile (7.0.1 rule, or
//!     explicit `sample_terrain_boundaries`) the unmodified terrain sampled
//!     along the perimeter by RAS Mapper's terrain profiler (sources and the
//!     stored stitch TIN, filter 0.01 in any units; `terrain_profile`). With
//!     boundary elevations off the profile comes from the vertex elevations for
//!     a shape-Z ring or the constant Elevation Value otherwise. The profile is
//!     sorted and filtered (Douglas-Peucker, 0.01 ft or 0.01 x 0.3048 m,
//!     binary32).
//!   - *Perimeter points.* The ring with the profile's stations injected and
//!     z from the profile; vertices before the first or after the last
//!     station interpolate across the ring's start.
//!   - *TIN.* The export TIN's Delaunay factory (tolerance 0.1 ft or 0.1 x
//!     0.3048 m in binary32): perimeter points, then control points inside
//!     the polygon as mass points (both from the layer's control-point
//!     quadtree query of the polygon extent grown by 2 x Elev Pt Tolerance,
//!     in query order; the first perimeter point per station wins), the perimeter enforced, triangles outside
//!     deleted; rasterized per output tile, combined over the cells holding
//!     the polygon's extent.
//! * **Ellipses**: output-tile pixel centres inside or on the ellipse (`<= 1`,
//!   rotation in degrees; a positive rotation turns the RadiusX axis
//!   clockwise in map view, as in RAS Mapper's exports); a circle (equal
//!   radii) uses the centre distance `<= radius`.
//! * **Multi-part polygons** (an interior ring or several parts) are refused:
//!   HEC-RAS 6.6 and 7.0.1 exports join a feature's parts into one ring for
//!   the perimeter TIN, which fills holes and, depending on part order and
//!   placement, leaves triangulation artefacts that are not reproduced.
//!
//! Combination (per feature, binary32, on the unrounded terrain): a nodata
//! terrain pixel takes the modification value; `SetValue` replaces, `Add`
//! adds, `SetIfHigher` / `SetIfLower` replace when strictly higher / lower.
//! Layers are sorted by ascending `Priority` (stable) and applied in reverse,
//! so Priority 0 is applied last and wins; features in stored order. The
//! caller rounds every value to 1/32 once, after all modifications, as RAS
//! Mapper's TIFF writer does.
//!
//! `hecras_version` names the HEC-RAS release ([`HECRAS_VERSIONS`]); each
//! release selects one rule. 7.0, 7.0.1 and 7.0.2 take the 7.0.1 rule (the
//! default). The 6.6 rule (measured on HEC-RAS 6.6 exports): ground lines
//! whose Max Reach is not wider than one cell of the output tile are not
//! drawn. A qualified two-member levee system retains the nominal downstream
//! station on physically shortened sections. Boundary elevations without
//! perimeter controls use terrain sampling. The 6.7 rule (HEC-RAS 6.7 Beta
//! 4 and Beta 5 exports) uses the same named transition when the request
//! identifies the beta build. Its polygon rule differs in that boundary
//! elevations without perimeter control points come from the stored profile
//! as under 7.0.1. Any other release is refused.
use crate::{
    MapError,
    effective_terrain::{Grid, OutputLattice},
    export_tin::{self, CleanTin, TILE, TileGrid},
    terrain_profile::{self, TerrainSampler},
};
use serde::Deserialize;

mod pier;
pub use pier::Pier;
use serde_json::{Value, json};

pub const NODATA: f32 = -9999.0;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum ElevationType {
    SetValue,
    SetIfHigher,
    SetIfLower,
    /// Terrain plus the modification value (binary32, unrounded terrain).
    Add,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GroundLineSubtype {
    Levee,
    Channel,
}

/// Project length units (RAS Mapper's unit system): sets the 100 ft / 100 m
/// / 3.281 profile densification spacing.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LengthUnits {
    #[default]
    Feet,
    Meters,
}

impl LengthUnits {
    fn profile_spacing(self) -> f64 {
        match self {
            LengthUnits::Feet => 100.0,
            LengthUnits::Meters => 100.0 / 3.281,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroundLine {
    pub elevation_type: ElevationType,
    /// Template values; `null` = NaN (a NaN slope is read as 3, a NaN Max
    /// Reach draws nothing).
    #[serde(deserialize_with = "nan_if_null")]
    pub top_width: f64,
    #[serde(deserialize_with = "nan_if_null")]
    pub left_slope: f64,
    #[serde(deserialize_with = "nan_if_null")]
    pub right_slope: f64,
    #[serde(deserialize_with = "nan_if_null")]
    pub max_reach: f64,
    /// Centerline vertices `[x, y]` (one part).
    pub points: Vec<[f64; 2]>,
    /// Stored `[station, elevation]` pairs.
    pub profile: Vec<[f64; 2]>,
    /// The feature's `System Name` attribute (optional). Named features are
    /// joined into systems and built through RAS Mapper's system path.
    #[serde(default)]
    pub system_name: String,
    /// `Transition Percent` (optional, default 0; `null` = NaN). Used by
    /// named features only.
    #[serde(default, deserialize_with = "nan_if_null")]
    pub transition_percent: f64,
    /// `Elev Pt Tolerance` (optional, default 0; `null` = NaN). Named
    /// features join only with equal tolerances.
    #[serde(default, deserialize_with = "nan_if_null")]
    pub elev_pt_tolerance: f64,
}

/// Elevations sampled for a ground line without a stored profile. They are
/// carried beside the public [`GroundLine`], never in it, so a caller cannot
/// mark a stored profile as sampled.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SampledEnds {
    /// The stored profile is used.
    Stored,
    /// The single-source short-profile sampler's end elevations: a stored
    /// two-station profile, densified as any other.
    Short([f64; 2]),
    /// RAS Mapper's default profile (the terrain at the two end vertices,
    /// 7.0.1 terrain profiler), which is not densified.
    Default([f32; 2]),
}

fn nan_if_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.unwrap_or(f64::NAN))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Polygon {
    pub elevation_type: ElevationType,
    pub elevation: f64,
    /// Rings of `[x, y]`. Exactly one ring is qualified; a polygon with an
    /// interior ring or several parts is refused in [`validate`].
    pub rings: Vec<Vec<[f64; 2]>>,
    /// `Generate Boundary Elevations` (optional, default false).
    #[serde(default)]
    pub generate_boundary: bool,
    /// `Use ShapeFile Z Elevations` (optional, default false).
    #[serde(default)]
    pub use_shape_z: bool,
    /// Stored perimeter profile `[station, elevation]` (optional).
    #[serde(default)]
    pub profile: Vec<[f64; 2]>,
    /// Vertex z of the (single) ring, one per ring vertex (shape Z).
    #[serde(default)]
    pub vertex_z: Vec<f64>,
    /// `Elev Pt Tolerance` (optional, default 0; `null` = NaN).
    #[serde(default, deserialize_with = "nan_if_null")]
    pub elev_pt_tolerance: f64,
}

/// A point of a layer's `Control Points` group.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlPoint {
    pub x: f64,
    pub y: f64,
    /// `null` = NaN (ignored, as RAS Mapper does).
    #[serde(deserialize_with = "nan_if_null")]
    pub elevation: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ellipse {
    pub elevation_type: ElevationType,
    pub elevation: f64,
    pub center: [f64; 2],
    pub radius_x: f64,
    pub radius_y: f64,
    /// Rotation in degrees as stored (`Circles` column 5). Default 0.
    #[serde(default)]
    pub rotation: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rectangle {
    pub elevation_type: ElevationType,
    pub elevation: f64,
    pub center: [f64; 2],
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub rotation: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Triangle {
    pub elevation_type: ElevationType,
    pub elevation: f64,
    pub center: [f64; 2],
    pub vertices: [[f64; 2]; 3],
    #[serde(default)]
    pub rotation: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layer {
    GroundLine {
        name: String,
        priority: i64,
        subtype: GroundLineSubtype,
        /// Default `feet`.
        #[serde(default)]
        length_units: LengthUnits,
        features: Vec<GroundLine>,
        /// The layer's control points (optional).
        #[serde(default)]
        control_points: Vec<ControlPoint>,
    },
    Polygon {
        name: String,
        priority: i64,
        features: Vec<Polygon>,
        /// The layer's control points (optional).
        #[serde(default)]
        control_points: Vec<ControlPoint>,
        /// Default `feet` (sets the 0.01 / 0.1 profile and TIN tolerances).
        #[serde(default)]
        length_units: LengthUnits,
    },
    Ellipse {
        name: String,
        priority: i64,
        features: Vec<Ellipse>,
    },
    Rectangle {
        name: String,
        priority: i64,
        features: Vec<Rectangle>,
    },
    Triangle {
        name: String,
        priority: i64,
        features: Vec<Triangle>,
    },
    Pier {
        name: String,
        priority: i64,
        features: Vec<Pier>,
    },
    Tree {
        name: String,
        priority: i64,
        features: Vec<Tree>,
    },
    EncroachmentPolygon {
        name: String,
        priority: i64,
        features: Vec<EncroachmentTin>,
    },
    PreparedLevee {
        name: String,
        priority: i64,
        /// Exact release that generated the development TIN.
        release: String,
        features: Vec<EncroachmentTin>,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EncroachmentTin {
    pub points: Vec<[f64; 3]>,
    pub triangles: Vec<[i32; 3]>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tree {
    pub center: [f64; 2],
    pub diameter: f64,
    pub length: f64,
    pub root_width: f64,
    pub root_length: f64,
    pub rotation: f64,
    pub elevation: f64,
    pub elevation_type: ElevationType,
}

impl Layer {
    pub fn priority(&self) -> i64 {
        match self {
            Layer::GroundLine { priority, .. }
            | Layer::Polygon { priority, .. }
            | Layer::Ellipse { priority, .. }
            | Layer::Rectangle { priority, .. }
            | Layer::Triangle { priority, .. }
            | Layer::Pier { priority, .. }
            | Layer::Tree { priority, .. }
            | Layer::EncroachmentPolygon { priority, .. }
            | Layer::PreparedLevee { priority, .. } => *priority,
        }
    }
    pub fn name(&self) -> &str {
        match self {
            Layer::GroundLine { name, .. }
            | Layer::Polygon { name, .. }
            | Layer::Ellipse { name, .. }
            | Layer::Rectangle { name, .. }
            | Layer::Triangle { name, .. }
            | Layer::Pier { name, .. }
            | Layer::Tree { name, .. }
            | Layer::EncroachmentPolygon { name, .. }
            | Layer::PreparedLevee { name, .. } => name,
        }
    }
}

/// Schema of [`forms_record`], advertised as `effective_terrain.supported_forms`
/// by `ras2fim-batch method`. An engine without the field predates it: a
/// caller should assume none of the forms below that 0.22.0 refused.
pub const FORMS_SCHEMA: &str = "rasmapper-effective-terrain-forms/1";

/// Stable form identifiers (`supported_forms.forms` keys). An identifier is
/// never reused for another form; a form whose rule changes gets a new one.
pub mod form {
    pub const GROUND_LINE_STORED_PROFILE: &str = "ground_line_stored_profile";
    pub const GROUND_LINE_CONTROL_POINTS: &str = "ground_line_control_points";
    pub const NAMED_GROUND_LINE_SYSTEM: &str = "named_ground_line_system";
    pub const DEFAULT_GROUND_LINE_PROFILE: &str = "default_ground_line_profile";
    pub const REPEATED_GROUND_LINE_VERTICES: &str = "repeated_ground_line_vertices";
    pub const POLYGON_CONSTANT: &str = "polygon_constant";
    pub const POLYGON_INTERIOR_CONTROL_POINTS: &str = "polygon_interior_control_points";
    pub const PERIMETER_CONTROL_POINT_BOUNDARY: &str = "perimeter_control_point_boundary";
    pub const STORED_PROFILE_BOUNDARY: &str = "stored_profile_boundary";
    pub const TERRAIN_SAMPLED_BOUNDARY: &str = "terrain_sampled_boundary";
    pub const ELLIPSE: &str = "ellipse";
    pub const PINNED_NAD83_REALIZATION_SOURCE: &str = "pinned_nad83_realization_source";
}

/// The forms this engine draws, each with the `hecras_version` rules
/// ([`RasVersion::rule`]) under which it is drawn and qualified. A caller
/// lifts its own refusal of a form only when the form is listed here with the
/// request's rule. `kind: "source"` forms concern the terrain sources, not a
/// modification layer, and do not depend on the rule.
pub fn forms_record() -> Value {
    const ALL: [&str; 3] = ["6.6", "6.7", "7.0.1"];
    let m = |rules: &[&str], what: &str| json!({"kind": "modification", "hecras_rules": rules, "summary": what});
    json!({
        "schema": FORMS_SCHEMA,
        "forms": {
            form::GROUND_LINE_STORED_PROFILE: m(&ALL, "unnamed levee or channel ground line with a stored profile of >= 2 stations, no layer control points"),
            form::GROUND_LINE_CONTROL_POINTS: m(&ALL, "unnamed ground line whose profile is set by layer control points within Elev Pt Tolerance"),
            form::NAMED_GROUND_LINE_SYSTEM: m(&["7.0.1"], "named ground lines joined into systems, finite template, no layer control points, with a stored profile"),
            form::DEFAULT_GROUND_LINE_PROFILE: m(&["7.0.1"], "unnamed ground line without a profile in a layer without control points: the unmodified terrain at the two end vertices, not densified"),
            form::REPEATED_GROUND_LINE_VERTICES: m(&["7.0.1"], "ground line with consecutive repeated vertices, drawn without the repeats (at least two distinct vertices)"),
            form::POLYGON_CONSTANT: m(&ALL, "one-ring polygon without boundary elevations and without interior control points: constant fill"),
            form::POLYGON_INTERIOR_CONTROL_POINTS: m(&ALL, "one-ring polygon TIN with interior control points as mass points"),
            form::PERIMETER_CONTROL_POINT_BOUNDARY: m(&ALL, "boundary elevations from control points within Elev Pt Tolerance of the perimeter"),
            form::STORED_PROFILE_BOUNDARY: m(&["6.7", "7.0.1"], "boundary elevations from a stored perimeter profile, no perimeter control point"),
            form::TERRAIN_SAMPLED_BOUNDARY: m(&["7.0.1"], "boundary elevations without a stored profile or perimeter control point: the unmodified terrain sampled along the ring by RAS Mapper's terrain profiler (sources, then the request's stitch_tin)"),
            form::ELLIPSE: m(&ALL, "ellipse or circle, any rotation"),
            form::PINNED_NAD83_REALIZATION_SOURCE: {"kind": "source", "summary": "a source whose EPSG code differs from the session's, pinned by crs_identity caller_verified_wkt (another NAD83 realization of the same projection and units), drawn unchanged; qualified on HEC-RAS 7.0.1 exports"}
        }
    })
}

pub fn method_record() -> Value {
    let tree = json!({
        "elevation_types": ["SetValue", "SetIfHigher", "SetIfLower"],
        "requires": "rectangular trunk (type 0), positive finite dimensions and root wad; rotated pixel-center edge ties require the qualified native rectangle path",
        "native_affine_edges": {"releases": ["6.6", "7.0.1"], "epsg": 2275, "cell_size_ft": 4.0,
                                "basis": "export", "sources": 1, "downsample_factor": 1, "full_extent": true,
                                "angles_deg_measured": [0.02, 180.0], "rule": "shared-pivot rectangles in the native Float32 small-sine branch"}
    });
    json!({
        "basis": "ground lines, ellipses and the terrain profiler: interoperability study of RasMapperLib 7.0.1 (no vendor code used or copied; the profiler ported from ras-commander-fast-preprocess's Stage 1 port, MIT); polygons: fitted against HEC-RAS 7.0.1 exports",
        "supported": {
            "ground_line": {"subtypes": ["levee", "channel"], "elevation_types": ["SetValue", "SetIfHigher", "SetIfLower", "Add"],
                             "requires": "one part; a stored profile of >= 2 stations, or none (with layer control points: the points set it; without: the 7.0.1 rule's default profile, the unmodified terrain at the end vertices, not densified; refused under the 6.6 and 6.7 rules unless short_profiles applies and refused for named features); named features: stored profile >= 2 stations, finite template, and no layer control points",
                             "single_station_profile": {"length_units": "feet", "rules": ["6.6", "7.0.1"],
                                                        "requires": "unnamed features without layer controls; the stored elevation is constant and does not require a terrain sampler"},
                             "short_profiles": {"basis": "export", "sources": 1, "downsample_factor": 1,
                                                "length_units": "feet", "rules": ["6.6", "7.0.1"],
                                                "requires": "unnamed features and no layer controls; one stored station is constant; an empty profile samples both ends from level zero without reading the stitch TIN under the 6.6 rule, and takes the terrain profiler's default profile (opening supplied stitch files and consulting them outside valid source blocks, also with sample_terrain_boundaries) under the 7.0.1 rule"},
                             "control_points": "layer control_points within the feature's elev_pt_tolerance of an unnamed centerline set the profile",
                             "named_system_6_6": {"release": "6.6", "measured_beta_releases": ["6.7 Beta 4", "6.7 Beta 5"],
                                                  "basis": "export", "sources": 1, "downsample_factor": 1,
                                                  "full_extent": true, "epsg": 2275, "cell_size_ft": 4.0,
                                                  "requires": "two joined two-vertex SetIfHigher levees with finite templates, common reach and slopes, changing width and up to one interior control on the first member"},
                             "named_controls": {"rule": "7.0.1", "requires": "finite nonnegative distance tolerance; accepted points are strictly inside the joined system and do not coincide with template stations"},
                             "nan_template": "NaN Max Reach draws nothing, NaN slope read as 3; NaN Top Width with a finite Max Reach refused (RAS Mapper's export fails)",
                             "named": "non-empty system_name: joined systems through RAS Mapper's system path (transition_percent, elev_pt_tolerance optional; null = NaN)",
                             "length_units": "feet (default) or meters: profile densification every 100 ft (single features 100/3.281 m, systems 30.48 m)"},
            "polygon": {"elevation_types": ["SetValue", "SetIfHigher", "SetIfLower", "Add"],
                        "constant": "no boundary elevations and no control point inside: constant fill",
                        "tin": "boundary elevations from perimeter control points, else a stored perimeter profile, else (7.0.1 rule, or explicit sample_terrain_boundaries) the unmodified terrain sampled along the perimeter by RAS Mapper's terrain profiler (sources and the stored stitch TIN, filter 0.01); interior control points as mass points, inserted in the quadtree's query order",
                        "shape_z": "one finite Float32-representable vertex_z per vertex of a single ring with generate_boundary=false; a closed ring repeats the first elevation",
                        "disjoint_rectangles": {"releases": ["6.6", "7.0.1"], "epsg": 2275, "cell_size_ft": 4.0,
                                                "basis": "export", "sources": 1, "downsample_factor": 1, "full_extent": true,
                                                "requires": "Commander stages two disjoint closed axis-aligned constant SetValue rectangles as two single-ring features with inclusive edges"},
                        "disjoint_rectangle_parallelogram": {
                            "releases": ["6.6", "7.0.1"], "epsg": 2275, "cell_size_ft": 4.0,
                            "basis": "export", "sources": 1, "downsample_factor": 1, "full_extent": true,
                            "requires": "Commander stages a closed axis-aligned rectangle first and a disjoint closed oblique parallelogram second as ordered single-ring constant SetValue features"
                        },
                        "requires": "one ring (no interior ring, one part)"},
            "ellipse": {"elevation_types": ["SetValue", "SetIfHigher", "SetIfLower"], "rotation": "degrees, any; positive turns the RadiusX axis clockwise in map view"},
            "rectangle": {"elevation_types": ["SetValue", "SetIfHigher", "SetIfLower"],
                          "requires": "finite center and positive width and height. The legacy affine path refuses samples near edges"},
            "triangle": {"elevation_types": ["SetValue", "SetIfHigher", "SetIfLower"],
                         "requires": "finite center and three noncollinear vertices. The legacy affine path refuses samples near edges"},
            "pier": {"elevation_types": ["SetValue", "SetIfHigher", "SetIfLower"],
                     "requires": "positive rectangular body",
                     "noses": {"kinds": ["ellipse", "triangle"], "releases": ["6.6", "7.0.1"],
                               "requires": "single-source, uncropped factor-1 export on a 4 ft grid in projected US survey feet"}},
            "tree": tree,
            "encroachment_polygon": {"elevation_types": ["SetIfHigher"],
                     "requires": "one cached native TIN, finite nondegenerate counter-clockwise triangles, no other modification layer or covered terrain void"},
            "prepared_levee": {"elevation_types": ["SetIfHigher"], "releases": ["6.6", "7.0.1"],
                     "requires": "one release-matched native Levee1 development TIN with finite nondegenerate counter-clockwise triangles, one source, factor-1 export, no other modification layer or covered terrain void"}
        },
        "ground_line_rule": "profile: binary32 stations shifted to start at 0, clamped to the length when more than 0.01 beyond it, first value per station, layer control points within Elev Pt Tolerance in RAS Mapper's quadtree query order (box = centerline extent + 2 x tolerance; last at a shared station wins), 100 ft (100/3.281 m) densification from a running start that only advances over segments longer than the spacing, length appended when the last station is > 0.01 short; binary32 linear query (slope = (y2 - y1)/(x2 - x1), y1 + slope (x - x1)), clamped at both ends. Offset lines: toes at Max Reach/2, ridges at Top Width/2, M = centerline station; joints meet at the offset-segment intersection (M averaged) or get the previous end, an arc split while chord-mid/r < 0.95, and the next start; square ends; self-intersections trimmed (farthest crossing later segment, M averaged); profile stations injected by M fraction. Centre and ridges z = profile(station); toes z = profile -/+ (Max Reach/2 - Top Width/2)/slope (binary32 half-widths, binary64 product), slope 0 read as 0.001; Max Reach <= Top Width folds the toes inside the ridges (those strips draw nothing). Ribbon TIN (left toe, left ridge, centre, right ridge, right toe; 0.01 dedupe; shorter diagonal, ties advance the right ribbon; fan at the end), rasterized per 256-pixel output tile with the export TIN rasterizer (inclusive, last triangle wins, clockwise triangles draw nothing). Top Width <= 0 or Max Reach <= 0: no change",
        "system_rule": "named features joined in feature-ID order (same name, elevation type and Elev Pt Tolerance; end-to-start within 60 ft; nearest first), centerline = members' vertices concatenated; profile = member profiles offset by the running last station, each member's first point a control cross section (Max Reach <= 0 read as 2 x Top Width) that enters the centre profile first (the next feature's start elevation wins at a junction); a closing cross section at the system end; per section, cross-section lines perpendicular to the chord half a reach up and down the centerline carry the trapezoid (Top Width = Max Reach narrowed by 0.01), a changing template with positive Transition Percent ends its section Top Width x Transition Percent early (NaN adds nothing); toe and ridge stream lines grown in 4-16 lateral steps (resample, smooth blend, Douglas-Peucker, crossing trims), M-fraction injection, template values interpolated by station; same ribbon TIN and rasterizer; drawn at the highest member feature ID",
        "polygon_rule": "constant: pixel centre inside (even-odd). TIN: perimeter profile from control points within Elev Pt Tolerance of the perimeter (boundary elevations on; the layer quadtree's query order over the polygon extent + 2 x tolerance, first per station wins), else the stored profile (on), else the terrain-sampled profile (7.0.1 rule or explicit sample_terrain_boundaries), vertex elevations at perimeter stations for shape Z (boundary elevations off), or the constant Elevation Value; Douglas-Peucker filtered at 0.01 ft (binary32); perimeter points with z from the profile (wrapping across the ring start); Delaunay factory of the export TIN at 0.1 ft (binary32 widened), extent of perimeter and mass points (10 x tolerance, 1:8) widened to 3 x the perimeter's, perimeter then interior control points inserted, perimeter enforced, triangles touching the super polygon deleted and the deletion flooded across non-perimeter edges; rasterized per output tile in RAS Mapper's spatial-index order over the cells holding the polygon's extent",
        "ellipse_rule": "per output-tile pixel centre: circle (equal radii) distance <= radius; otherwise (c dx + s dy)^2/rx^2 + (s dx - c dy)^2/ry^2 <= 1 with c, s = cos, sin(-rotation degrees), so a positive rotation turns the RadiusX axis clockwise in map view (y up), as in HEC-RAS 6.6 and 7.0.1 exports",
        "rectangle_triangle_pier_rule": "constant elevation at output-tile pixel centers after clockwise rotation in map view. Angles must lie in [-360, 360] degrees. Full single-source 4-ft EPSG:2275 exports under the 6.6 and 7.0.1 rules rotate geometry in binary32. Rectangles and nose-free piers use the eight-vertex footprint, and triangles use inclusive barycentric weights from -1e-6 through 1+1e-6. Other affine paths refuse samples near an edge",
        "combine": "binary32 on the unrounded terrain (the mosaic and export TIN hold binary32 values; 1/32 rounding once after all modifications): a nodata terrain pixel takes the modification value; SetValue replaces; Add adds; SetIfHigher/SetIfLower replace when strictly higher/lower; layers stable-sorted by ascending Priority and applied in reverse (Priority 0 last, so it wins); within a layer, features in stored order, except polygon layers, whose features are drawn per output tile in the layer spatial index's order (see polygon_rule), so a lower feature ID can overwrite a higher one",
        "rounding": "binary32 throughout, then nearest 1/32 (ties to even) once at the end",
        "hecras_version": "a HEC-RAS release label from effective_terrain.hecras_versions (omitted: the 7.0.1 rule); any other label is refused before any read. Rules: 7.0.1 (7.0, 7.0.0, 7.0.1, 7.0.2); 6.6 (measured on HEC-RAS 6.6 exports): ground lines with Max Reach not wider than one output-tile cell are not drawn, the qualified two-member named levee system uses the nominal station for its shortened downstream section; boundary elevations without perimeter control points require terrain sampling, all else as 7.0.1; 6.7 (6.7, 6.7 Beta 4, 6.7 Beta 5): the exact Beta 4 and Beta 5 labels enable the same qualified named system as 6.6, and a generic 6.7 label refuses it; otherwise the 6.6 rule, except that boundary elevations without perimeter control points come from the stored profile as under 7.0.1 (a polygon with neither is still refused). Releases before 6.6 and after 7.0.2 are not qualified",
        "qualified": {
            "scope": "fast-map 0.16.0 working tree, ras2fim-batch effective-terrain, request schema 2, HEC-RAS 7.0.1 exports with rasterize_modifications=True, downsample_factor=1, whole terrain",
            "real terrains A and B1-B4 (pixels where two exports differ excluded; unnamed ground lines, constant polygons, circles)": "no difference inside any modification footprint: B1 0 values (was 3 at 1/32 ft), B2 0 values (was 443, max 1.47 ft), B3 and B4 0; the remaining pixels (A 322 values, max 0.53 ft; B1, B2 and B3 2 mask pixels each) lie outside every footprint, in export-TIN gap fills",
            "real terrain C, previous round (2 ft, 379.0M px in the source extent; HDF copy reduced to its 10 then-accepted layers, including systems of 3, 2 and lone named channels and a SetValue channel layer; two base and two modified exports, which agree)": "0 mask and 4 value differences, all at 1/32 ft; per layer 0 except 1 pixel at 1/32 ft in the SetValue channel layer",
            "synthetic T2 terrain, 20 ft (one export each)": "named writer cases (22.5 km channel, 21.2 km levee, channel + polygon + levee): 0 modified pixels differ (2 edge pixels differ in the base export); three joined channels with differing templates and profiles, a 20 ft junction gap and Transition Percent 0 / 0.5, a lone channel with NaN Transition Percent and an unnamed channel: 1 of 7,118 pixels at 1/32 ft; levee systems split by elevation type (Transition Percent 1, a profile starting at station 10, SetValue members): 0 of 2,494; a SetValue channel system in scrambled feature order: 0 of 4,567; blank-name cases (sharp bends, short segments, SetValue, Max Reach <= Top Width, ellipses) as before",
            "control points, boundary elevations, Add, NaN templates": "real terrain C, all 13 layers (2 ft, 379.0M px): 0 mask, 4 values at 1/32 ft; real terrain E without its terrain-sampled polygon layer (3 ft, 1.14G px; a 14-feature levee layer with 2,862 control points): 0 mask, 3 values at 1/32 ft; real terrain D without its terrain-sampled polygon layer (228 layers, 924.6M px; 202 boundary-elevation polygon layers with perimeter control points, 20 channel layers with control points): 0 mask, 3 values at 1/32 ft; synthetic polygons (interior points, stored profile, perimeter points, one point, Add): 2 of 12,805 px at 1/32 ft; synthetic ground lines with control points and Add: 1 of 2,499 px at 1/32 ft; NaN and negative templates: exact",
            "hecras_version 6.6": "HEC-RAS 6.6 exports of the synthetic cases: narrow ground lines 474 of 474 px, bends, short segments, SetValue, narrow templates, ellipses, control points, NaN templates, constant polygons: at most 2 px at 1/32 ft per case",
            "hecras_versions (per-release qualification, 2026-11-12; this engine, ras2fim-batch effective-terrain, request schema 2, layers staged by the ras-commander reader with the release's rule; RAS Mapper exports with rasterize_modifications=True, downsample_factor=1, two repeats per release, identical)": "HEC-RAS 6.6, 6.7 Beta 4, 6.7 Beta 5, 7.0, 7.0.1 and 7.0.2 on a 20 ft single-source terrain (28 forms, 2 fixture-invalid excluded; 9 perimeter-control-point and control-point-line forms; 5 writer-authored perimeter-control-point polygons; the same 28 forms in a window whose minimum-Y edge cuts 8 ellipses and 5 polygons), Bald Eagle Terrain50 windows (8 rotated ellipses; 4 notebook-321 layers) and Helena 1 m (2 channel lines): every layer the release's rule accepts has 0 mask and 0 value differences against both exports (6.6 rule 18 of the 26 synthetic forms, 6.7 rule 23 including 5 stored-profile boundary polygons, 7.0.1 rule 26), and the base terrain is exact. Each release label gives the same bits as its rule. HEC-RAS 6.5 and earlier match neither rule (ground lines with control points, base interpolation at non-integer cell sizes) and are refused",
            "ellipse rotation and multi-part polygons (Bald Eagle Creek copy, 20 ft, 300 x 300 px extent exports, HEC-RAS 6.6 and 7.0.1, two repeats agree)": "ellipses 420 x 110 ft at rotations 0, 30, 90, -30, 45, 150, 120, -63.5: 0 mask and 0 value differences in both versions (a counter-clockwise reading would differ by 444-487 px at every rotation but 0 and 90). Multi-part constant polygons (holes in all four windings, disjoint parts, overlapping parts, hole ring first, hole with an island): even-odd fill differed by 70-467 px per case; the exports fill holes and islands, join overlaps and draw triangulation artefacts for disjoint parts and a leading hole ring, identically in 6.6 and 7.0.1; refused"
        },
        "terrain_sampled (2026-11-27, HEC-RAS 7.0.1 extent exports, two repeats, pixels where they disagree excluded)": "real terrain E, whole terrain with all 6 layers (1.14G px, 507,146 modified px): 0 mask and 2 value differences, both one 1/32 ft step on levee side slopes at inner bends (unexplained ties); its boundary-elevation polygon layer (14 polygons: 9 sampled from the terrain, 5 with perimeter and interior control points): 0 mask and 0 value differences; polygons with control points checked one per layer because RAS Mapper's export is not deterministic when several are drawn together (repeat exports differ by up to 10 ft); real terrain K (1 m DEM in feet, 806 channels, 130 without a profile): seven windows including a 1.86M px window with profiled, bent and profile-less channels, 0 differences; corpus L (nine layers including a 121-polygon constant layer, culvert channels with repeated vertices and a source in another NAD83 realization): five windows, 484,261 modified px, 0 differences; Bald Eagle sampled and stored boundary polygons, 2,441 px, 0 differences",
        "known_differences": "Two levee side-slope pixels at inner bends whose modification value is just above a 1/32 tie (terrain E, 2 px at 1/32 ft): RAS Mapper's export rounds them up. The engine's ribbon TINs of terrain E's 27 ground-line features are bit-identical to RasMapperLib's ComputeTin (points and triangle order), and RasMapperLib's in-memory rasterization of them gives the engine's binary32 tie at both pixels; only the terrain export holds a value one binary32 step higher; not explained, and accepted by the maintainer as a documented known difference (2026-11-28). The stored-station clamp tolerance (0.01) is inferred from exports, which bound it between 0.00045 and 32.3 ft. RasMapperLib's ComputeTin applies the strict test (it clamps corpus L's channel, one binary32 step on 35 of 80 TIN points), but the export does not, and the engine follows the export. RAS Mapper's export of a polygon layer with several control-point polygons is not repeatable (a native race). RasMapperLib's binary64 powers (.NET Framework Math.Pow, e.g. distances as Pow(x, 0.5)) are not correctly rounded; this engine uses correctly rounded square roots and products. On terrain C's 3-feature system this moves 4 stream-line points by up to 6e-5 ft; no pixel changed in the measured cases",
        "refused": "boundary elevations sampled from the terrain under the 6.6 and 6.7 rules unless the export request explicitly enables sampling, ground lines without a profile under the 6.6 and 6.7 rules unless short_profiles applies, multi-part polygons (an interior ring or several parts: RAS Mapper joins the parts into one perimeter-TIN ring, filling holes, with triangulation artefacts that depend on part order and placement), named ground lines with a NaN template or in a layer with control points, a NaN Top Width with a finite Max Reach, multi-part features, any other modification type (the caller also refuses duplicate priorities)"
    })
}

fn invalid(msg: impl Into<String>) -> MapError {
    MapError::Invalid(msg.into())
}

fn finite(v: f64) -> bool {
    v.is_finite()
}

pub fn validate(layers: &[Layer]) -> Result<(), MapError> {
    validate_with_short_ground_profiles(layers, false)
}

pub(crate) fn validate_with_short_ground_profiles(
    layers: &[Layer],
    _can_use_short_profiles: bool,
) -> Result<(), MapError> {
    for l in layers {
        match l {
            Layer::GroundLine {
                features,
                name,
                length_units,
                control_points,
                ..
            } => {
                let with_cps = !control_points.is_empty();
                if control_points
                    .iter()
                    .any(|c| !(finite(c.x) && finite(c.y)) || c.elevation.is_infinite())
                {
                    return Err(invalid(format!(
                        "ground line layer {name:?}: non-finite control point"
                    )));
                }
                for f in features {
                    // With control points RAS Mapper builds the profile from
                    // them, so a stored profile may be empty.
                    // Without control points an empty profile is RAS Mapper's
                    // default profile (the terrain at the end vertices), and a
                    // single-station profile is allowed for unnamed features in
                    // feet without control points. Named features always need
                    // a stored profile of two or more stations: the system path
                    // reads it even when the layer has control points.
                    let named = !f.system_name.trim().is_empty();
                    if f.profile.is_empty() && named {
                        return Err(MapError::Unsupported(format!(
                            "ground line layer {name:?}: named ground lines without a stored profile are not qualified"
                        )));
                    }
                    let one_station = *length_units == LengthUnits::Feet
                        && !named
                        && !with_cps
                        && f.profile.len() == 1;
                    let empty_ok = !named && (with_cps || f.profile.is_empty());
                    if f.points.len() < 2 || (f.profile.len() < 2 && !one_station && !empty_ok) {
                        return Err(invalid(format!(
                            "ground line layer {name:?}: needs >= 2 points and 0 or >= 2 profile stations"
                        )));
                    }
                    if with_cps
                        && named
                        && (!(f.elev_pt_tolerance as f32).is_finite() || f.elev_pt_tolerance < 0.0)
                    {
                        return Err(MapError::Unsupported(format!(
                            "ground line layer {name:?}: named ground-line controls need a finite nonnegative distance tolerance"
                        )));
                    }
                    let template = [f.top_width, f.left_slope, f.right_slope, f.max_reach];
                    let ok = template.iter().all(|v| !v.is_infinite())
                        && f.points.iter().flatten().all(|v| finite(*v))
                        && f.profile.iter().flatten().all(|v| finite(*v));
                    if !ok {
                        return Err(invalid(format!(
                            "ground line layer {name:?}: non-finite geometry, template or profile"
                        )));
                    }
                    if named && template.iter().any(|v| v.is_nan()) {
                        return Err(MapError::Unsupported(format!(
                            "ground line layer {name:?}: named ground lines with a NaN template are not qualified"
                        )));
                    }
                    // Measured on HEC-RAS 7.0.1: a NaN Top Width with a finite
                    // Max Reach makes the export itself fail.
                    if f.top_width.is_nan() && !f.max_reach.is_nan() {
                        return Err(MapError::Unsupported(format!(
                            "ground line layer {name:?}: a NaN Top Width with a finite Max Reach fails in RAS Mapper's export"
                        )));
                    }
                    // Repeated vertices are dropped (`dedupe_vertices`); a line
                    // must keep two distinct ones.
                    if f.points.windows(2).all(|w| w[0] == w[1]) {
                        return Err(MapError::Unsupported(format!(
                            "ground line layer {name:?}: a ground line with a single distinct vertex"
                        )));
                    }
                }
            }
            Layer::Polygon {
                features,
                name,
                control_points,
                ..
            } => {
                // Match ground-line control validation: NaN elevation means
                // ignored, but invalid coordinates and infinite elevations
                // must never reach perimeter projection or TIN insertion.
                if control_points
                    .iter()
                    .any(|c| !(finite(c.x) && finite(c.y)) || c.elevation.is_infinite())
                {
                    return Err(invalid(format!(
                        "polygon layer {name:?}: non-finite control point"
                    )));
                }
                for f in features {
                    if f.profile.iter().flatten().any(|v| !finite(*v)) {
                        return Err(invalid(format!(
                            "polygon layer {name:?}: non-finite perimeter profile"
                        )));
                    }
                    if !finite(f.elevation)
                        || f.rings.is_empty()
                        || f.rings
                            .iter()
                            .any(|r| r.len() < 3 || r.iter().flatten().any(|v| !finite(*v)))
                    {
                        return Err(invalid(format!("polygon layer {name:?}: invalid polygon")));
                    }
                    if f.rings.len() > 1 {
                        // HEC-RAS 6.6 and 7.0.1 exports join a feature's parts
                        // into one perimeter-TIN ring: holes are filled and,
                        // depending on part order and placement, triangulation
                        // artefacts appear that are not reproduced. Refused
                        // here, before any read or write.
                        return Err(MapError::Unsupported(format!(
                            "polygon layer {name:?}: multi-part polygons (an interior ring or several parts) are not qualified; RAS Mapper fills holes"
                        )));
                    }
                    if f.use_shape_z {
                        let ring = &f.rings[0];
                        if f.vertex_z.len() != ring.len()
                            || f.vertex_z.iter().any(|&z| !(z as f32).is_finite())
                        {
                            return Err(invalid(format!(
                                "polygon layer {name:?}: shape Z needs one finite Float32 vertex_z per vertex"
                            )));
                        }
                        if !f.generate_boundary {
                            if ring.first() == ring.last()
                                && f.vertex_z.first() != f.vertex_z.last()
                            {
                                return Err(invalid(format!(
                                    "polygon layer {name:?}: a closed shape-Z ring must repeat its first elevation"
                                )));
                            }
                            let perimeter: f64 = ring
                                .iter()
                                .zip(ring.iter().cycle().skip(1))
                                .map(|(&[x, y], &[u, v])| dist(Pm::xy(x, y), Pm::xy(u, v)))
                                .sum();
                            if !perimeter.is_finite() || perimeter > f32::MAX as f64 {
                                return Err(invalid(format!(
                                    "polygon layer {name:?}: shape-Z perimeter exceeds Float32 station range"
                                )));
                            }
                        }
                    }
                }
            }
            Layer::Ellipse { features, name, .. } => {
                for f in features {
                    if !(finite(f.elevation)
                        && f.center.iter().all(|v| finite(*v))
                        && f.radius_x > 0.0
                        && f.radius_y > 0.0
                        && finite(f.radius_x)
                        && finite(f.radius_y)
                        && finite(f.rotation))
                    {
                        return Err(invalid(format!("ellipse layer {name:?}: invalid ellipse")));
                    }
                }
            }
            Layer::Rectangle { features, name, .. } => {
                for f in features {
                    f.footprint(name)?;
                }
            }
            Layer::Pier { features, name, .. } => {
                for f in features {
                    f.validate(name)?;
                }
            }
            Layer::Triangle { features, name, .. } => {
                for f in features {
                    f.footprint(name)?;
                }
            }
            Layer::Tree { features, name, .. } => {
                for feature in features {
                    feature.validate(name)?;
                }
            }
            Layer::EncroachmentPolygon { features, name, .. } => {
                if features.len() != 1 || layers.len() != 1 {
                    return Err(MapError::Unsupported(format!(
                        "encroachment layer {name:?}: one cached feature without other modification layers is required"
                    )));
                }
                features[0].validate("encroachment", name)?;
            }
            Layer::PreparedLevee { features, name, .. } => {
                if features.len() != 1 || layers.len() != 1 {
                    return Err(MapError::Unsupported(format!(
                        "prepared levee layer {name:?}: one feature without other modification layers is required"
                    )));
                }
                features[0].validate("prepared levee", name)?;
            }
        }
    }
    Ok(())
}

/// Rounding of every stored terrain value (binary32, then 1/32 ties to even).
#[cfg(test)]
fn quantize(v: f64) -> f32 {
    let f = v as f32 as f64;
    ((f * 32.0).round_ties_even() / 32.0) as f32
}

/// Window of pixels whose centres may fall in `[xmin, xmax] x [ymin, ymax]`.
struct Window {
    r0: usize,
    r1: usize,
    c0: usize,
    c1: usize,
}

fn window(grid: &Grid, b: [f64; 4]) -> Option<Window> {
    let cs = grid.cell_size;
    let c0 = ((b[0] - grid.origin_x) / cs - 0.5).floor().max(0.0);
    let c1 = ((b[2] - grid.origin_x) / cs + 0.5)
        .ceil()
        .min(grid.width as f64);
    let r0 = ((grid.origin_y - b[3]) / cs - 0.5).floor().max(0.0);
    let r1 = ((grid.origin_y - b[1]) / cs + 0.5)
        .ceil()
        .min(grid.height as f64);
    if !(c1 > c0 && r1 > r0) {
        return None;
    }
    Some(Window {
        r0: r0 as usize,
        r1: r1 as usize,
        c0: c0 as usize,
        c1: c1 as usize,
    })
}

#[inline]
fn centre(grid: &Grid, r: usize, c: usize) -> (f64, f64) {
    (
        grid.origin_x + (c as f64 + 0.5) * grid.cell_size,
        grid.origin_y - (r as f64 + 0.5) * grid.cell_size,
    )
}

/// RAS Mapper's per-pixel replacement in binary32 on the unrounded terrain
/// (the caller rounds to 1/32 once, after every modification).
fn combine(base: f32, m: f32, et: ElevationType) -> f32 {
    if base == NODATA {
        return m;
    }
    if m == NODATA {
        return base;
    }
    match et {
        ElevationType::SetValue => m,
        ElevationType::Add => base + m,
        ElevationType::SetIfHigher => {
            if m > base {
                m
            } else {
                base
            }
        }
        ElevationType::SetIfLower => {
            if m < base {
                m
            } else {
                base
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ground-line geometry
// ---------------------------------------------------------------------------

/// A point with z and m (NaN when absent).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pm {
    x: f64,
    y: f64,
    z: f64,
    m: f64,
}

impl Pm {
    fn xy(x: f64, y: f64) -> Pm {
        Pm {
            x,
            y,
            z: f64::NAN,
            m: f64::NAN,
        }
    }
}

#[inline]
fn dist(a: Pm, b: Pm) -> f64 {
    let (dx, dy) = (a.x - b.x, a.y - b.y);
    (dx * dx + dy * dy).sqrt()
}

/// `a + t (b - a)` on every ordinate.
#[inline]
fn lerp(a: Pm, b: Pm, t: f64) -> Pm {
    Pm {
        x: a.x + t * (b.x - a.x),
        y: a.y + t * (b.y - a.y),
        z: a.z + t * (b.z - a.z),
        m: a.m + t * (b.m - a.m),
    }
}

fn length(p: &[Pm]) -> f64 {
    let mut l = 0.0;
    for w in p.windows(2) {
        l += dist(w[0], w[1]);
    }
    l
}

/// Segment intersection with a 1e-6 slack on the bounding boxes and on the
/// parameters (clamped into [0, 1] when only the slack admits them). Returns
/// the point on the first segment at the unclamped parameter, and both
/// parameters.
fn intersect(a0: Pm, a1: Pm, b0: Pm, b1: Pm) -> Option<(f64, f64, f64, f64)> {
    const EPS: f64 = 1e-6;
    if a0.x.max(a1.x) + EPS < b0.x.min(b1.x)
        || a0.x.min(a1.x) - EPS > b0.x.max(b1.x)
        || a0.y.min(a1.y) - EPS > b0.y.max(b1.y)
        || a0.y.max(a1.y) + EPS < b0.y.min(b1.y)
    {
        return None;
    }
    let (dx, dy) = (a1.x - a0.x, a1.y - a0.y);
    let (ex, ey) = (b1.x - b0.x, b1.y - b0.y);
    let den = ey * dx - ex * dy;
    if den == 0.0 {
        return None;
    }
    let (oy, ox) = (a0.y - b0.y, a0.x - b0.x);
    let t1 = (ex * oy - ey * ox) / den;
    let t2 = (dx * oy - dy * ox) / den;
    let (x, y) = (a0.x + t1 * dx, a0.y + t1 * dy);
    let unit = |t: f64| (0.0..=1.0).contains(&t);
    if unit(t1) && unit(t2) {
        return Some((x, y, t1, t2));
    }
    let slack = |t: f64| t > -EPS && t < 1.0 + EPS;
    if slack(t1) && slack(t2) {
        return Some((x, y, t1.clamp(0.0, 1.0), t2.clamp(0.0, 1.0)));
    }
    None
}

fn sign(v: f64) -> f64 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// Left unit normal of `a -> b`.
fn left_normal(a: Pm, b: Pm) -> (f64, f64) {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    if dx == 0.0 {
        (sign(-dy), 0.0)
    } else if dy != 0.0 {
        let l = (dy * dy + dx * dx).sqrt();
        (-dy / l, dx / l)
    } else {
        (0.0, sign(dx))
    }
}

/// Arc points from `s` to `e` around `c` (radius `r`), chord split while the
/// chord midpoint is within `tol * r` of the centre; `e` is emitted at every
/// level of the split.
fn arc(r: f64, c: Pm, s: Pm, e: Pm, out: &mut Vec<Pm>, tol: f64, last: f64) {
    let mid = lerp(s, e, 0.5);
    let ratio = dist(c, mid) / r;
    if ratio != 0.0 && last != ratio {
        if ratio < tol {
            let on = lerp(c, mid, 1.0 / ratio);
            let p = Pm {
                z: mid.z,
                m: mid.m,
                ..on
            };
            arc(r, c, s, p, out, tol, ratio);
            arc(r, c, p, e, out, tol, ratio);
        }
        out.push(e);
    }
}

/// Removes loops: for each segment, the farthest later (non-adjacent) segment
/// that crosses it is joined at the crossing (M averaged).
fn trim_self_intersections(p: &mut Vec<Pm>) {
    if p.len() <= 3 {
        return;
    }
    let mut i = 0;
    while i + 2 < p.len() {
        let (a0, a1) = (p[i], p[i + 1]);
        let nseg = p.len() - 1;
        for k in (i + 2..nseg).rev() {
            let (b0, b1) = (p[k], p[k + 1]);
            if let Some((x, y, t1, t2)) = intersect(a0, a1, b0, b1) {
                let (pa, pb) = (lerp(a0, a1, t1), lerp(b0, b1, t2));
                p[i + 1] = Pm {
                    x,
                    y,
                    z: (pa.z + pb.z) * 0.5,
                    m: (pa.m + pb.m) * 0.5,
                };
                p.drain(i + 2..=k);
                break;
            }
        }
        i += 1;
    }
}

/// Left and right offset lines at `width / 2`, M = cumulative centerline
/// distance.
fn simple_offset(stream: &[Pm], width: f64) -> (Vec<Pm>, Vec<Pm>) {
    let r = width * 0.5;
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut m = 0.0;
    let mut prev: [[Pm; 2]; 2] = [[Pm::xy(0.0, 0.0); 2]; 2];
    let mut cur = prev;
    for i in 0..stream.len() - 1 {
        let (a, b) = (stream[i], stream[i + 1]);
        let (nx, ny) = left_normal(a, b);
        let (dx, dy) = (nx * r, ny * r);
        let len = dist(a, b);
        let m0 = m;
        m += len;
        let at = |p: Pm, sx: f64, sy: f64, mm: f64| Pm {
            x: p.x + sx,
            y: p.y + sy,
            z: p.z,
            m: mm,
        };
        cur = [
            [at(a, dx, dy, m0), at(b, dx, dy, m)],
            [at(a, -dx, -dy, m0), at(b, -dx, -dy, m)],
        ];
        if i == 0 {
            left.push(cur[0][0]);
            right.push(cur[1][0]);
        } else if len != 0.0 {
            for (side, out) in [&mut left, &mut right].into_iter().enumerate() {
                let (p, c) = (prev[side], cur[side]);
                if let Some((x, y, t1, t2)) = intersect(p[0], p[1], c[0], c[1]) {
                    let (pa, pb) = (lerp(p[0], p[1], t1), lerp(c[0], c[1], t2));
                    out.push(Pm {
                        x,
                        y,
                        z: (pa.z + pb.z) * 0.5,
                        m: (pa.m + pb.m) * 0.5,
                    });
                } else {
                    out.push(p[1]);
                    arc(r, a, p[1], c[0], out, 0.95, 0.0);
                }
            }
        }
        prev = cur;
    }
    left.push(cur[0][1]);
    right.push(cur[1][1]);
    trim_self_intersections(&mut left);
    trim_self_intersections(&mut right);
    (left, right)
}

/// A stored station is moved onto the line length only when it lies more than
/// this beyond it (feet or meters, as the profile). Inferred from exports:
/// corpus L keeps a station 0.00045 ft beyond the length where it is
/// (clamping it flips 3 ties under the binary32 query), terrain E clamps one
/// 32.3 ft beyond; 0.01 is the closing-station tolerance of the same profile.
/// The study's strict test (`(double)station > Length`, L.1) was re-run in
/// round 5: the raw stored vertices of L's channel (two, no repeats) give a
/// Pow-sum length of 1,464.8995737 ft, below its stored 1,464.90002, and the
/// strict test brings back exactly those 3 pixels on every retained case.
/// Round 6 (diagnostic oracle, read-only): RasMapperLib's own
/// `GroundLineModificationLayer.ComputeTin` on that channel does apply the
/// strict clamp (its end-station TIN points take the stored end value
/// exactly, 35 of 80 points one binary32 step above this engine's), yet the
/// terrain export keeps the station; the export builds this profile
/// differently from `ComputeTin`, so its threshold cannot be read from it.
const STATION_CLAMP_TOLERANCE: f64 = 0.01;

/// Binary32 profile `(station, value)`, sorted.
type Profile = Vec<(f32, f32)>;

/// RAS Mapper's `Point2DCollection.Query`: binary32 throughout, slope first
/// (`slope = (y2 - y1) / (x2 - x1)`, `d = x - x1`, `y1 + slope * d`);
/// clamped at both ends (the first station above `x` bounds the interval).
fn query(p: &[(f32, f32)], x: f32) -> f32 {
    for (i, s) in p.iter().enumerate() {
        if x < s.0 {
            if i == 0 {
                return s.1;
            }
            let a = p[i - 1];
            let slope = (s.1 - a.1) / (s.0 - a.0);
            let d = x - a.0;
            return a.1 + slope * d;
        }
    }
    p[p.len() - 1].1
}

fn sort_stations(p: &mut Profile) {
    p.sort_by(|a, b| a.0.total_cmp(&b.0));
}

/// The centre profile RAS Mapper derives from the stored profile (no control
/// points).
fn levee_profile(
    stored: &[[f64; 2]],
    line: &[Pm],
    len: f64,
    spacing: f64,
    cps: Option<(&[ControlPoint], f32)>,
) -> Profile {
    // A lone saved elevation extends over the whole line. Its saved station
    // does not locate a break in the profile and needs no terrain sample.
    if let ([[_, elevation]], None) = (stored, cps) {
        return seeded_profile(&[], &[(0.0, *elevation as f32)], line, len, spacing, None);
    }
    let stored: Profile = stored.iter().map(|s| (s[0] as f32, s[1] as f32)).collect();
    seeded_profile(&[], &stored, line, len, spacing, cps)
}

/// RAS Mapper's default ground-line profile (empty stored profile, no
/// control point in the layer): the unmodified terrain at the first and last
/// vertex at stations 0 and the length, not densified.
fn default_levee_profile(z0: f32, z1: f32, len: f64) -> Profile {
    vec![(0.0, z0), (len as f32, z1)]
}

/// `seed` stations (control cross sections) are entered first; then the
/// stored stations, shifted so the first is 0 and clamped to the length when
/// more than `STATION_CLAMP_TOLERANCE` beyond it; the
/// first value per station wins. Then the long-segment densification and the
/// appended length.
fn seeded_profile(
    seed: &[(f32, f32)],
    stored: &[(f32, f32)],
    line: &[Pm],
    len: f64,
    spacing: f64,
    cps: Option<(&[ControlPoint], f32)>,
) -> Profile {
    let mut keys: Profile = Vec::with_capacity(seed.len() + stored.len());
    let put = |keys: &mut Profile, x: f32, y: f32| {
        if !keys.iter().any(|k| k.0 == x) {
            keys.push((x, y));
        }
    };
    for &(x, y) in seed {
        put(&mut keys, x, y);
    }
    if let Some(&(first, _)) = stored.first() {
        let shift = if first != 0.0 { -first } else { 0.0 };
        for &(x0, y) in stored {
            let x = if x0 as f64 > len + STATION_CLAMP_TOLERANCE {
                len as f32
            } else {
                x0 + shift
            };
            put(&mut keys, x, y);
        }
    }
    if let Some((cps, tol)) = cps {
        control_point_stations(&mut keys, stored.is_empty(), cps, tol, line, len);
    }
    let mut prof = keys.clone();
    sort_stations(&mut prof);
    let mut extra = Vec::new();
    let mut start = 0.0;
    for w in line.windows(2) {
        let l = dist(w[0], w[1]);
        if l <= spacing {
            continue;
        }
        let n = (l / spacing).floor() as i64 - 1;
        for k in 0..=n {
            let s = (start + (k + 1) as f64 * spacing) as f32;
            if !keys.iter().any(|q| q.0 == s) {
                extra.push((s, query(&prof, s)));
            }
        }
        // Advances only over long segments (as RAS Mapper does).
        start += l;
    }
    prof.extend(extra);
    sort_stations(&mut prof);
    let last = prof[prof.len() - 1];
    if (last.0 as f64 - len).abs() > 0.01 {
        prof.push((len as f32, last.1));
    }
    prof
}

/// Running position for repeated distance queries along a polyline.
struct Walk {
    seg: usize,
    sum: f64,
}

fn point_at_distance(p: &[Pm], total: f64, d: f64, w: &mut Walk) -> Pm {
    let nseg = p.len() - 1;
    if d <= 0.0 {
        w.seg = 0;
        return p[0];
    }
    if d >= total {
        w.seg = nseg - 1;
        return p[nseg];
    }
    for i in w.seg..nseg {
        let start = w.sum;
        let l = dist(p[i], p[i + 1]);
        w.sum += l;
        if w.sum >= d {
            w.sum = start;
            w.seg = i;
            return lerp(p[i], p[i + 1], (d - start) / l);
        }
    }
    w.seg = nseg - 1;
    p[nseg]
}

/// Centerline with the interior profile stations injected; z from the
/// profile.
fn centre_line(line: &[Pm], prof: &[(f32, f32)], total: f64) -> Vec<Pm> {
    let nseg = line.len() - 1;
    let mut out = vec![Pm {
        z: query(prof, 0.0) as f64,
        m: 0.0,
        ..line[0]
    }];
    let (mut k, mut seg, mut cum) = (1, 0, 0.0);
    let mut walk = Walk { seg: 0, sum: 0.0 };
    loop {
        let rel = if k < prof.len() - 1 {
            (prof[k].0 as f64 - cum) as f32
        } else {
            f32::INFINITY
        };
        let l = dist(line[seg], line[seg + 1]);
        let vertex = |cum: f64| {
            let s = (l + cum) as f32;
            Pm {
                z: query(prof, s) as f64,
                m: s as f64 / total,
                ..line[seg + 1]
            }
        };
        if (rel as f64 - l).abs() < 1e-5 {
            out.push(vertex(cum));
            cum += l;
            k += 1;
            seg += 1;
            if seg == nseg {
                break;
            }
        } else if (rel as f64) < l {
            let q = point_at_distance(line, total, rel as f64 + cum, &mut walk);
            out.push(Pm {
                x: q.x,
                y: q.y,
                z: prof[k].1 as f64,
                m: prof[k].0 as f64 / total,
            });
            k += 1;
        } else {
            out.push(vertex(cum));
            cum += l;
            seg += 1;
            if seg == nseg {
                break;
            }
        }
    }
    out
}

/// Injects a point wherever the offset line's M crosses one of the interior
/// `fractions` (segments of constant M, such as arcs, are skipped). The
/// along-ribbon distance is cast to binary32 before use (study L.2; dropping
/// the cast breaks E pixels). The first fraction is measured on the first
/// non-constant segment without searching for the segment that holds it;
/// searching for it (L.2's literal reading) leaves 193 differing pixels on
/// terrain E instead of 2 (round 5).
fn inject_fractions(p: &[Pm], fr: &[f64]) -> Vec<Pm> {
    if fr.len() < 2 || p.len() < 2 {
        return p.to_vec();
    }
    let nseg = p.len() - 1;
    let total = length(p);
    let seg_len = |k: usize| dist(p[k], p[k + 1]);
    let mut out = vec![Pm { m: 0.0, ..p[0] }];
    let (mut k, mut mseg, mut gseg) = (1, 0, 0);
    let (mut gcum, mut mcum) = (0.0, 0.0);
    let mut walk = Walk { seg: 0, sum: 0.0 };
    let advance = |mseg: &mut usize, mcum: &mut f64, f: f64| {
        while *mseg + 1 < nseg && !(p[*mseg].m <= f && f < p[*mseg + 1].m) {
            *mcum += seg_len(*mseg);
            *mseg += 1;
        }
    };
    loop {
        let mut at = f32::MAX;
        if k < fr.len() - 1 {
            while mseg < nseg && p[mseg].m == p[mseg + 1].m {
                mcum += seg_len(mseg);
                mseg += 1;
            }
            if mseg < nseg {
                let (a, b) = (p[mseg], p[mseg + 1]);
                let t = (fr[k] - a.m) / (b.m - a.m);
                at = (mcum + dist(a, lerp(a, b, t))) as f32;
            }
        }
        let end = gcum + seg_len(gseg);
        if (at as f64 - end).abs() < 1e-5 {
            out.push(p[gseg + 1]);
            gcum = end;
            k += 1;
            gseg += 1;
            advance(&mut mseg, &mut mcum, fr[k]);
            if gseg == nseg {
                break;
            }
        } else if (at as f64) < end {
            let q = point_at_distance(p, total, at as f64, &mut walk);
            out.push(Pm {
                x: q.x,
                y: q.y,
                z: f64::NAN,
                m: fr[k],
            });
            k += 1;
            advance(&mut mseg, &mut mcum, fr[k]);
        } else {
            out.push(p[gseg + 1]);
            gcum = end;
            gseg += 1;
            if gseg == nseg {
                break;
            }
        }
    }
    out
}

fn dedupe_xy(line: &[Pm], tol: f64) -> Vec<Pm> {
    let mut out = vec![line[0]];
    for &p in &line[1..] {
        if dist(p, *out.last().unwrap()) >= tol {
            out.push(p);
        }
    }
    out
}

/// Zips adjacent ribbons into triangles (shorter diagonal; ties advance the
/// right ribbon; fan when one ribbon is exhausted).
fn ribbon_tin(ribbons: &[Vec<Pm>], tol: f64) -> CleanTin {
    let mut pts: Vec<[f64; 3]> = Vec::new();
    let mut spans = Vec::with_capacity(ribbons.len());
    for rb in ribbons {
        let start = pts.len();
        for (i, p) in rb.iter().enumerate() {
            let keep = i == 0 || {
                let q = pts[pts.len() - 1];
                !export_tin::close_to(q[0], q[1], p.x, p.y, tol)
            };
            if keep {
                pts.push([p.x, p.y, p.z]);
            }
        }
        spans.push((start, pts.len() - start));
    }
    let d = |a: usize, b: usize| {
        let (p, q) = (pts[a], pts[b]);
        ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt()
    };
    let mut tris = Vec::new();
    for w in spans.windows(2) {
        let ((a0, na), (b0, nb)) = (w[0], w[1]);
        let (mut i, mut j) = (a0, b0);
        while i - a0 != na - 1 || j - b0 != nb - 1 {
            let (i1, j1) = (i + 1, j + 1);
            if i1 - a0 >= na {
                tris.push([i, j, j1]);
                j += 1;
            } else if j1 - b0 >= nb || d(i, j1) > d(j, i1) {
                tris.push([i, j, i1]);
                i += 1;
            } else {
                tris.push([i, j, j1]);
                j += 1;
            }
        }
    }
    CleanTin {
        points: pts,
        triangles: tris.into_iter().map(|t| t.map(|v| v as i32)).collect(),
        crossings: 0,
    }
}

/// The ribbon TIN of one ground-line feature; `None` when RAS Mapper builds
/// none (Top Width or Max Reach not positive).
fn draws_unnamed_ground_line(feature: &GroundLine) -> bool {
    let reach = feature.max_reach as f32;
    let top = feature.top_width as f32;
    // RAS Mapper skips nonpositive widths and reaches. A NaN reach draws nothing.
    reach > 0.0 && (top > 0.0 || top.is_nan())
}

pub(crate) fn ground_line_tin(
    f: &GroundLine,
    subtype: GroundLineSubtype,
    units: LengthUnits,
    cps: &[ControlPoint],
    sampled_ends: SampledEnds,
) -> Option<CleanTin> {
    let reach = f.max_reach as f32;
    let top = f.top_width as f32;
    if !draws_unnamed_ground_line(f) {
        return None;
    }
    let line: Vec<Pm> = f.points.iter().map(|p| Pm::xy(p[0], p[1])).collect();
    let total = length(&line);
    let end_profile = match sampled_ends {
        SampledEnds::Short([start, end]) => Some([[0.0, start], [f64::from(total as f32), end]]),
        SampledEnds::Stored | SampledEnds::Default(_) => None,
    };
    let stored = end_profile
        .as_ref()
        .map_or(f.profile.as_slice(), |p| p.as_slice());
    let cp = if cps.is_empty() {
        None
    } else {
        Some((cps, f.elev_pt_tolerance as f32))
    };
    let prof = if let SampledEnds::Default([z0, z1]) = sampled_ends {
        default_levee_profile(z0, z1, total)
    } else {
        levee_profile(stored, &line, total, units.profile_spacing(), cp)
    };
    let stream = dedupe_xy(&line, 0.001_f32 as f64);
    if stream.len() < 2 {
        return None;
    }
    let scale = |v: Vec<Pm>| -> Vec<Pm> {
        v.into_iter()
            .map(|p| Pm {
                m: if p.m.is_nan() { p.m } else { p.m / total },
                ..p
            })
            .collect()
    };
    let (lt, rt) = simple_offset(&stream, reach as f64);
    let (lr, rr) = simple_offset(&stream, top as f64);
    let (lt, rt, lr, rr) = (scale(lt), scale(rt), scale(lr), scale(rr));
    if [&lt, &rt, &lr, &rr].iter().any(|v| v.len() < 2) {
        return None;
    }
    let centre = centre_line(&line, &prof, total);
    let centre_len = length(&centre);
    let fractions: Vec<f64> = prof.iter().map(|p| p.0 as f64 / total).collect();
    let station = |p: &Pm| query(&prof, (p.m * centre_len) as f32);
    let ridge = |v: &[Pm]| -> Vec<Pm> {
        inject_fractions(v, &fractions)
            .into_iter()
            .map(|p| Pm {
                z: station(&p) as f64,
                ..p
            })
            .collect()
    };
    let usable = |s: f64| {
        let s = s as f32;
        if s.is_nan() {
            3.0_f32
        } else if s == 0.0 {
            0.001_f32
        } else {
            s
        }
    };
    let (mut ls, mut rs) = (usable(f.left_slope), usable(f.right_slope));
    match subtype {
        GroundLineSubtype::Channel => ls = -ls,
        GroundLineSubtype::Levee => rs = -rs,
    }
    let run = reach / 2.0 - top / 2.0;
    let toe = |v: &[Pm], slope: f32, side: f64| -> Vec<Pm> {
        inject_fractions(v, &fractions)
            .into_iter()
            .map(|p| Pm {
                z: station(&p) as f64 + side * (run as f64 * (1.0 / slope as f64)),
                ..p
            })
            .collect()
    };
    let ribbons = [
        toe(&lt, ls, -1.0),
        ridge(&lr),
        centre,
        ridge(&rr),
        toe(&rt, rs, 1.0),
    ];
    Some(ribbon_tin(&ribbons, 0.01))
}

// ---------------------------------------------------------------------------
// Named ground lines (RAS Mapper's system path)
// ---------------------------------------------------------------------------

/// Joining radius between a feature end and the next feature's start.
const SYSTEM_SEARCH_RADIUS: f64 = 60.0;

/// A position on a polyline: point, segment index and fraction.
#[derive(Clone, Copy, Debug)]
struct Pop {
    p: Pm,
    seg: usize,
    frac: f64,
}

fn pop_less(a: &Pop, b: &Pop) -> bool {
    a.seg < b.seg || (a.seg == b.seg && a.frac < b.frac)
}

fn first_pop(p: &[Pm]) -> Pop {
    Pop {
        p: p[0],
        seg: 0,
        frac: 0.0,
    }
}

fn last_pop(p: &[Pm]) -> Pop {
    Pop {
        p: p[p.len() - 1],
        seg: p.len().saturating_sub(2),
        frac: 1.0,
    }
}

/// Position at distance `d` from the start (clamped to the ends).
fn pop_at_distance(p: &[Pm], total: f64, d: f64) -> Pop {
    if d <= 0.0 {
        return first_pop(p);
    }
    if d >= total {
        return last_pop(p);
    }
    let mut sum = 0.0;
    for i in 0..p.len() - 1 {
        let start = sum;
        let l = dist(p[i], p[i + 1]);
        sum += l;
        if sum >= d {
            let t = (d - start) / l;
            return Pop {
                p: lerp(p[i], p[i + 1], t),
                seg: i,
                frac: t,
            };
        }
    }
    last_pop(p)
}

/// Position at a fraction of the length (point-list variant).
fn pop_at_fraction(p: &[Pm], f: f64) -> Pop {
    if f <= 0.0 {
        return first_pop(p);
    }
    if f >= 1.0 {
        return last_pop(p);
    }
    let target = length(p) * f.clamp(0.0, 1.0);
    if target == 0.0 {
        return first_pop(p);
    }
    let mut sum = 0.0;
    for i in 0..p.len() - 1 {
        let start = sum;
        let l = dist(p[i], p[i + 1]);
        sum += l;
        if sum >= target {
            let t = (target - start) / l;
            return Pop {
                p: lerp(p[i], p[i + 1], t),
                seg: i,
                frac: t,
            };
        }
    }
    last_pop(p)
}

/// Start point, the vertices after it up to the end segment, and the end
/// point unless it sits at the start of its segment.
fn point_subsection(p: &[Pm], a: &Pop, b: &Pop) -> Vec<Pm> {
    let mut out = vec![a.p];
    for v in p.iter().take(b.seg + 1).skip(a.seg + 1) {
        out.push(*v);
    }
    if b.frac > 0.0 {
        out.push(b.p);
    }
    out
}

fn is_ring(p: &[Pm], tol: f64) -> bool {
    p.len() >= 2 && {
        let (a, b) = (p[0], p[p.len() - 1]);
        (a.x - b.x).abs() < tol && (a.y - b.y).abs() < tol
    }
}

/// Infinite-line intersection, as a point on the first line.
fn line_point(a0: Pm, a1: Pm, b0: Pm, b1: Pm) -> (f64, f64) {
    let (dx, dy) = (a1.x - a0.x, a1.y - a0.y);
    let (ex, ey) = (b1.x - b0.x, b1.y - b0.y);
    let den = ey * dx - ex * dy;
    if den == 0.0 {
        return (0.0, 0.0);
    }
    let (oy, ox) = (a0.y - b0.y, a0.x - b0.x);
    let t1 = (ex * oy - ey * ox) / den;
    (a0.x + t1 * dx, a0.y + t1 * dy)
}

/// A trapezoidal control cross section of a system.
#[derive(Clone, Copy, Debug)]
struct ControlXs {
    station: f32,
    elevation: f32,
    width: f32,
    left_slope: f32,
    right_slope: f32,
    reach: f32,
    transition: f32,
}

/// Cross-section line across `center` at `station`: perpendicular to the
/// chord between the points half a reach up and down the centerline,
/// centred on the centerline point.
fn xs_line(center: &[Pm], station: f32, width: f32, reach: f32) -> Vec<Pm> {
    let mut num = reach;
    if num.is_nan() || num < width {
        num = width;
    }
    if num.is_nan() {
        num = 100.0;
    }
    let total = length(center);
    let at = pop_at_distance(center, total, station as f64);
    let half = num as f64 / 2.0;
    let (mut up, mut down) = (station as f64 + half, station as f64 - half);
    if is_ring(center, half) {
        if up > total {
            up -= total;
        }
        if down < 0.0 {
            down += total;
        }
    }
    let b = pop_at_distance(center, total, up).p;
    let a = pop_at_distance(center, total, down).p;
    let mid = lerp(a, b, 0.5);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (hx, hy) = (dx * 0.5, dy * 0.5);
    let mut p0 = Pm::xy(mid.x - hy, mid.y + hx);
    let mut p1 = Pm::xy(mid.x + hy, mid.y - hx);
    let w = (num / 2.0) as f64;
    // Offset chords at +w and -w.
    let (nx, ny) = left_normal(a, b);
    let off = |d: f64| {
        (
            Pm::xy(a.x + nx * d, a.y + ny * d),
            Pm::xy(b.x + nx * d, b.y + ny * d),
        )
    };
    let (s1, s2) = (off(w), off(-w));
    // Extend the perpendicular by w / 2 at each end.
    let l = dist(p0, p1);
    let (ux, uy) = ((p1.x - p0.x) / l, (p1.y - p0.y) / l);
    let e = w / 2.0;
    (p0, p1) = (
        Pm::xy(p0.x - ux * e, p0.y - uy * e),
        Pm::xy(p1.x + ux * e, p1.y + uy * e),
    );
    let (x, y) = line_point(p0, p1, s1.0, s1.1);
    let (x2, y2) = line_point(p0, p1, s2.0, s2.1);
    let (tx, ty) = (at.p.x - mid.x, at.p.y - mid.y);
    vec![Pm::xy(x + tx, y + ty), Pm::xy(x2 + tx, y2 + ty)]
}

/// Cross-section profile: left toe, left ridge, right ridge, right toe.
fn xs_profile(
    subtype: GroundLineSubtype,
    elevation: f32,
    width: f32,
    ls: f32,
    rs: f32,
    reach: f32,
) -> Profile {
    let mut w = width;
    if w == reach && w != 0.0 {
        let mut k = 2;
        loop {
            w = (width as f64 - 10f64.powi(-k)) as f32;
            if w > 0.0 {
                break;
            }
            k += 1;
        }
    }
    let (mut l, mut r) = (ls, rs);
    match subtype {
        GroundLineSubtype::Channel => l = -l,
        GroundLineSubtype::Levee => r = -r,
    }
    let half = reach / 2.0;
    let run = half - w / 2.0;
    let toe = elevation - run / l;
    let ridge = toe + run / l;
    let x1 = run;
    let x2 = x1 + w;
    vec![
        (0.0, toe),
        (x1, ridge),
        (x2, ridge),
        (2.0 * half, ridge + run / r),
    ]
}

/// Polyline with z from `prof` by station; interior profile stations are
/// injected. `m_station`: M = station (else station / `total`).
fn z_from_profile(line: &[Pm], prof: &[(f32, f32)], total: f64, m_station: bool) -> Vec<Pm> {
    if prof.len() < 2 {
        return line.to_vec();
    }
    let mval = |s: f32| {
        if m_station {
            s as f64
        } else {
            s as f64 / total
        }
    };
    let nseg = line.len() - 1;
    let mut out = vec![Pm {
        z: query(prof, 0.0) as f64,
        m: 0.0,
        ..line[0]
    }];
    let (mut k, mut seg, mut cum) = (1, 0, 0.0);
    let mut walk = Walk { seg: 0, sum: 0.0 };
    loop {
        let rel = if k < prof.len() - 1 {
            (prof[k].0 as f64 - cum) as f32
        } else {
            f32::MAX
        };
        let l = dist(line[seg], line[seg + 1]);
        let vertex = |cum: f64| {
            let s = (l + cum) as f32;
            Pm {
                z: query(prof, s) as f64,
                m: mval(s),
                ..line[seg + 1]
            }
        };
        if (rel as f64 - l).abs() < 1e-5 {
            out.push(vertex(cum));
            cum += l;
            k += 1;
            seg += 1;
            if seg == nseg {
                break;
            }
        } else if (rel as f64) < l {
            let q = point_at_distance(line, total, rel as f64 + cum, &mut walk);
            out.push(Pm {
                x: q.x,
                y: q.y,
                z: prof[k].1 as f64,
                m: mval(prof[k].0),
            });
            k += 1;
        } else {
            out.push(vertex(cum));
            cum += l;
            seg += 1;
            if seg == nseg {
                break;
            }
        }
    }
    out
}

/// M = cumulative binary32 station / length.
fn m_fraction(line: &[Pm]) -> Vec<Pm> {
    let total = length(line);
    let mut s = 0.0_f32;
    let mut out = Vec::with_capacity(line.len());
    for (i, p) in line.iter().enumerate() {
        if i > 0 {
            s += dist(line[i - 1], *p) as f32;
        }
        out.push(Pm {
            m: s as f64 / total,
            ..*p
        });
    }
    out
}

/// Crossings of `xs` (by its segment order) with the centerline:
/// `(point, centerline segment, fraction, xs segment, fraction)`.
fn xs_crossings(center: &[Pm], xs: &[Pm]) -> Vec<(f64, f64, usize, f64, usize, f64)> {
    let mut out: Vec<(f64, f64, usize, f64, usize, f64)> = Vec::new();
    for i in 0..xs.len().saturating_sub(1) {
        for c in 0..center.len() - 1 {
            if let Some((x, y, t1, t2)) = intersect(center[c], center[c + 1], xs[i], xs[i + 1]) {
                if out.last().is_some_and(|l| l.0 == x && l.1 == y) {
                    continue;
                }
                out.push((x, y, c, t1, i, t2));
            }
        }
    }
    out
}

fn compute_length(p: &[Pm]) -> f64 {
    let mut s = 0.0;
    for i in 1..p.len() {
        s += dist(p[i], p[i - 1]);
    }
    s
}

/// Douglas-Peucker filter keeping the first and last points.
fn filter_xy(p: &mut Vec<Pm>, tol: f64) {
    if tol.is_nan() || p.len() <= 2 {
        return;
    }
    let last = p.len() - 1;
    let mut keep = vec![0, last];
    let mut last_unique = last;
    for j in (0..=last).rev() {
        if !(p[0].x == p[j].x && p[0].y == p[j].y) {
            last_unique = j;
            break;
        }
    }
    let tol = tol.max(1e-12);
    fn dp(p: &[Pm], first: usize, lu: usize, tl: usize, tol: f64, keep: &mut Vec<usize>) {
        if tl - first <= 1 {
            return;
        }
        let (mut best, mut at) = (0.0, 0);
        let (ax, ay) = (p[lu].x - p[first].x, p[lu].y - p[first].y);
        for (i, q) in p.iter().enumerate().take(tl + 1).skip(first + 1) {
            let v = (ax * (q.y - p[first].y) - ay * (q.x - p[first].x)).abs();
            if v > best {
                best = v;
                at = i;
            }
        }
        let n = (ax.powf(2.0) + ay.powf(2.0)).sqrt();
        if best / n > tol {
            keep.push(at);
            dp(p, first, at, at, tol, keep);
            dp(p, at, lu, tl, tol, keep);
        }
    }
    dp(p, 0, last_unique, last, tol, &mut keep);
    keep.sort_unstable();
    keep.dedup();
    if keep.len() >= p.len() {
        return;
    }
    let kept: Vec<Pm> = keep.iter().map(|&i| p[i]).collect();
    *p = kept;
}

/// Even resampling at about `spacing`, keeping both ends.
fn resample(p: &[Pm], spacing: f64) -> Vec<Pm> {
    if p.is_empty() {
        return Vec::new();
    }
    let total = compute_length(p);
    if p.len() == 1 || total == 0.0 {
        return vec![p[0]];
    }
    let n = (total / spacing).ceil() as usize;
    let step = total / n as f64;
    let mut out = vec![p[0]];
    let (mut at, mut start) = (step, 0.0);
    for i in 0..p.len() - 1 {
        let l = dist(p[i], p[i + 1]);
        while at <= start + l {
            if out.len() < n {
                out.push(lerp(p[i], p[i + 1], (at - start) / l));
            }
            at += step;
        }
        start += l;
    }
    out.push(p[p.len() - 1]);
    out
}

fn close_xy(a: Pm, b: Pm, d: f64) -> bool {
    export_tin::close_to(a.x, a.y, b.x, b.y, d)
}

/// Distance from `q` to segment `a b`.
fn seg_distance(a: Pm, b: Pm, q: Pm) -> f64 {
    let l = dist(a, b);
    let to = |u: Pm| ((u.x - q.x).powi(2) + (u.y - q.y).powi(2)).sqrt();
    if l == 0.0 {
        return to(a);
    }
    let along = ((b.x - a.x) * (q.x - a.x) + (b.y - a.y) * (q.y - a.y)) / l;
    if along < 0.0 {
        return to(a);
    }
    if along > l {
        return to(b);
    }
    let h = to(a);
    let v = h * h - along * along;
    if v > 0.0 { v.sqrt() } else { 0.0 }
}

/// Appends `q`, replacing the last point when `q` is within `tol` of it or
/// the last point is within `tol` of the new last segment.
fn push_colinear(v: &mut Vec<Pm>, q: Pm, tol: f64) {
    if v.len() <= 1 {
        v.push(q);
        return;
    }
    let n = v.len();
    if close_xy(v[n - 1], q, tol) || seg_distance(v[n - 2], q, v[n - 1]) < tol {
        v[n - 1] = q;
    } else {
        v.push(q);
    }
}

fn trim_beginning(v: &mut Vec<Pm>, at: &Pop) {
    if v.len() <= 1 {
        return;
    }
    if at.seg == 0 {
        if at.frac > 0.0 {
            v[0] = at.p;
        }
    } else {
        v[0] = at.p;
        v.drain(1..1 + at.seg);
    }
}

fn trim_end(v: &mut Vec<Pm>, at: &Pop) {
    if at.seg + 2 == v.len() {
        if at.frac < 1.0 {
            let n = v.len();
            v[n - 1] = at.p;
        }
    } else {
        v.truncate(at.seg + 1);
        v.push(at.p);
    }
}

/// All crossings of `a` with `b`: `(A position on a, B position on b)`.
fn crossings(a: &[Pm], b: &[Pm]) -> Vec<(Pop, Pop)> {
    let mut out = Vec::new();
    for i in 0..a.len().saturating_sub(1) {
        for j in 0..b.len().saturating_sub(1) {
            if let Some((x, y, t1, t2)) = intersect(a[i], a[i + 1], b[j], b[j + 1]) {
                let p = Pm::xy(x, y);
                out.push((
                    Pop {
                        p,
                        seg: i,
                        frac: t1,
                    },
                    Pop {
                        p,
                        seg: j,
                        frac: t2,
                    },
                ));
            }
        }
    }
    out
}

fn last_by_b(mut v: Vec<(Pop, Pop)>) -> (Pop, Pop) {
    v.sort_by(|x, y| {
        (x.1.seg, x.1.frac)
            .partial_cmp(&(y.1.seg, y.1.frac))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    v[v.len() - 1]
}

/// Stream line between two cross-section parts: the centerline part is
/// moved laterally in steps towards the cross-section points, smoothly from
/// the upstream to the downstream offset.
fn stream_offset(stream: &[Pm], usxs: &[Pm], dsxs: &[Pm]) -> Vec<Pm> {
    let mut st = stream.to_vec();
    let mut us = usxs.to_vec();
    let mut ds = dsxs.to_vec();
    if us.is_empty() {
        us.push(st[0]);
    }
    if ds.is_empty() {
        ds.push(st[st.len() - 1]);
    }
    let n = compute_length(&st);
    let (n2, n3) = (compute_length(&us), compute_length(&ds));
    let mean = 0.5 * (n2 + n3);
    if n2 < 0.1 && n3 < 0.1 {
        return st;
    }
    let mut steps = 4_usize;
    let mut cnt = (n / (mean / steps as f64)).round_ties_even();
    while !(cnt >= 8.0 || steps == 16) {
        steps += 1;
        cnt = (n / (mean / steps as f64)).round_ties_even();
    }
    let tol = (mean / 64.0).max(0.001);
    filter_xy(&mut st, tol);
    filter_xy(&mut us, tol);
    filter_xy(&mut ds, tol);
    let mut offset = Vec::new();
    for i in 1..=steps {
        let f = 1.0 / (steps - i + 1) as f64;
        let pu = pop_at_fraction(&us, f);
        let pd = pop_at_fraction(&ds, f);
        let d0 = dist(pu.p, st[0]);
        let d1 = dist(pd.p, st[st.len() - 1]);
        let rs = resample(&st, (d0 + d1) * 0.5);
        let (mut a, mut b) = (d0, d1);
        if rs.len() >= 2 {
            let k = rs.len();
            a = perp_signed(rs[0], rs[1], pu.p);
            b = perp_signed(rs[k - 2], rs[k - 1], pd.p);
        }
        let delta = b - a;
        offset.clear();
        offset.push(pu.p);
        let k = rs.len() as i64;
        for j in 2..=(k - 3) {
            let (s0, s1) = (rs[(j - 1) as usize], rs[(j + 1) as usize]);
            let fa = j as f64 / k as f64;
            let factor = a + delta * (-2.0 * fa.powf(3.0) + 3.0 * fa.powf(2.0));
            let (nx, ny) = left_normal(s0, s1);
            let mid = lerp(s0, s1, 0.5);
            let q = Pm {
                x: mid.x + nx * factor,
                y: mid.y + ny * factor,
                z: mid.z + 0.0 * factor,
                m: mid.m + 0.0 * factor,
            };
            push_colinear(&mut offset, q, 1e-6);
        }
        push_colinear(&mut offset, pd.p, 1e-6);
        trim_beginning(&mut us, &pu);
        trim_beginning(&mut ds, &pd);
        trim_self_intersections(&mut offset);
        let hits = crossings(&offset, &us);
        if hits.len() > 1 {
            let (pa, pb) = last_by_b(hits);
            trim_beginning(&mut offset, &pa);
            trim_beginning(&mut us, &pb);
        }
        let hits = crossings(&offset, &ds);
        if hits.len() > 1 {
            let (pa, pb) = last_by_b(hits);
            trim_end(&mut offset, &pa);
            trim_beginning(&mut ds, &pb);
        }
        if i == steps {
            filter_xy(&mut offset, tol);
        } else {
            st = offset.clone();
        }
    }
    offset
}

fn perp_signed(a: Pm, b: Pm, p: Pm) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let l = (dx * dx + dy * dy).sqrt();
    if l == 0.0 {
        return ((a.x - p.x).powi(2) + (a.y - p.y).powi(2)).sqrt();
    }
    ((0.0 - (p.x - a.x)) * dy + (p.y - a.y) * dx) / l
}

/// Offset between the upstream and downstream cross sections towards the
/// given cross-section points.
#[allow(clippy::too_many_arguments)]
fn section_offset(
    stream: &[Pm],
    us_at: &Pop,
    ds_at: &Pop,
    us_line: &[Pm],
    us_pt: &Pop,
    ds_line: &[Pm],
    ds_pt: &Pop,
) -> Vec<Pm> {
    let part = |line: &[Pm], at: &Pop, pt: &Pop| {
        if pop_less(at, pt) {
            point_subsection(line, at, pt)
        } else {
            let mut v = point_subsection(line, pt, at);
            v.reverse();
            v
        }
    };
    stream_offset(
        stream,
        &part(us_line, us_at, us_pt),
        &part(ds_line, ds_at, ds_pt),
    )
}

/// Missing or zero values: zeros become `zero_as`; NaNs take the previous
/// value, leading NaNs the first value (or `default`).
#[allow(clippy::needless_range_loop)]
fn fill_values(v: &mut [f32], default: f32, zero_as: f32) {
    let f = |x: f32| if x == 0.0 { zero_as } else { x };
    let mut prev = f32::NAN;
    let mut found = false;
    for i in 0..v.len() {
        v[i] = f(v[i]);
        if v[i].is_nan() && prev.is_nan() {
            for j in i + 1..v.len() {
                v[j] = f(v[j]);
                if !v[j].is_nan() {
                    prev = v[j];
                    found = true;
                    break;
                }
            }
            if !found {
                prev = default;
            }
            v[i] = prev;
        } else if v[i].is_nan() {
            v[i] = prev;
        } else {
            found = true;
            prev = v[i];
        }
    }
}

/// One system: its centerline, the joined profile and the control cross
/// sections (one per feature, at the feature's first station).
struct System {
    line: Vec<Pm>,
    profile: Profile,
    xs: Vec<ControlXs>,
}

fn build_system(features: &[&GroundLine]) -> System {
    let mut profile: Profile = Vec::new();
    let mut xs = Vec::new();
    let mut line = Vec::new();
    for f in features {
        let prof: Profile = f
            .profile
            .iter()
            .map(|p| (p[0] as f32, p[1] as f32))
            .collect();
        if profile.is_empty() {
            profile.push(prof[0]);
        }
        let base = profile[profile.len() - 1].0;
        let top = f.top_width as f32;
        let reach = f.max_reach as f32;
        xs.push(ControlXs {
            station: base + prof[0].0,
            elevation: prof[0].1,
            width: top,
            left_slope: f.left_slope as f32,
            right_slope: f.right_slope as f32,
            reach: if reach.is_nan() || reach <= 0.0 {
                top * 2.0
            } else {
                reach
            },
            transition: f.transition_percent as f32,
        });
        for p in &prof[1..] {
            profile.push((base + p.0, p.1));
        }
        line.extend(f.points.iter().map(|p| Pm::xy(p[0], p[1])));
    }
    System { line, profile, xs }
}

/// The five ribbons of a system (left toe, left ridge, centre, right ridge,
/// right toe), or `None` where RAS Mapper builds no TIN.
// Negated comparisons keep RAS Mapper's NaN behaviour (a NaN Transition
// Percent passes `!(tp <= 0)`).
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn system_ribbons(
    sys: &System,
    subtype: GroundLineSubtype,
    units: LengthUnits,
    controls: Option<(&[ControlPoint], f32)>,
    version: RasVersion,
) -> Option<[Vec<Pm>; 5]> {
    let line = &sys.line;
    if line.len() < 2 {
        return None;
    }
    let total = length(line);
    let spacing = match units {
        LengthUnits::Feet => 100.0,
        LengthUnits::Meters => 100.0 * 0.3048,
    };
    let seed: Profile = sys.xs.iter().map(|x| (x.station, x.elevation)).collect();
    let profile = seeded_profile(&seed, &sys.profile, line, total, spacing, controls);
    // Control cross sections by station (stable), lines at their stations.
    let mut xs: Vec<(ControlXs, Vec<Pm>)> = sys
        .xs
        .iter()
        .map(|x| {
            let l = if x.reach > 0.0 {
                xs_line(line, x.station, x.width, x.reach)
            } else {
                Vec::new()
            };
            (*x, l)
        })
        .collect();
    xs.sort_by(|a, b| {
        a.0.station
            .partial_cmp(&b.0.station)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    if let Some(last) = xs.last().cloned()
        && (last.0.station as f64) < total
    {
        let at = total as f32;
        let mut x = last.0;
        x.station = at;
        x.elevation = profile[profile.len() - 1].1;
        xs.push((x, xs_line(line, at, last.0.width, last.0.reach)));
    }
    // Merge the profile and the cross sections (a cross section's elevation
    // replaces the profile at its station).
    let mut cp: Profile = Vec::new();
    let mut p2: Profile = Vec::new();
    let mut sel: Vec<&(ControlXs, Vec<Pm>)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < profile.len() || j < xs.len() {
        if i < profile.len() && (j == xs.len() || profile[i].0 < xs[j].0.station) {
            cp.push(profile[i]);
            i += 1;
        } else {
            let x = &xs[j];
            cp.push((x.0.station, x.0.elevation));
            p2.push((x.0.station, x.0.elevation));
            sel.push(x);
            j += 1;
        }
        let last = cp[cp.len() - 1].0;
        while i < profile.len() && profile[i].0 <= last {
            i += 1;
        }
        while j < xs.len() && xs[j].0.station <= last {
            j += 1;
        }
    }
    let n = sel.len();
    let mut tw: Vec<f32> = sel.iter().map(|x| x.0.width).collect();
    let mut mr: Vec<f32> = sel.iter().map(|x| x.0.reach).collect();
    let mut ls: Vec<f32> = sel.iter().map(|x| x.0.left_slope).collect();
    let mut rs: Vec<f32> = sel.iter().map(|x| x.0.right_slope).collect();
    let tp: Vec<f32> = sel.iter().map(|x| x.0.transition).collect();
    fill_values(&mut tw, 0.0, 0.0);
    fill_values(&mut mr, 0.0, 0.0);
    fill_values(&mut ls, 3.0, 0.001);
    fill_values(&mut rs, 3.0, 0.001);
    for k in 0..n {
        if mr[k] == 0.0 {
            mr[k] = tw[k];
        } else if tw[k] > mr[k] {
            tw[k] = mr[k];
        }
    }
    // Transition stations: a cross section that changes the template ends
    // its section Top Width x Transition Percent before the next one.
    if n >= 2 && version != RasVersion::V6_6 {
        for k in 0..=(n - 2).min(p2.len() - 2) {
            if !(tp[k] <= 0.0) && (tw[k] != tw[k + 1] || mr[k] != mr[k + 1]) {
                let (x, x2) = (p2[k].0, p2[k + 1].0);
                let s = f32_max(x, x2 - tw[k] * tp[k]);
                if !(s <= x) && !(s >= x2) && !cp.iter().any(|q| (q.0 - s).abs() <= 0.01) {
                    let v = query(&cp, s);
                    cp.push((s, v));
                }
            }
        }
    }
    sort_stations(&mut cp);
    if sel.iter().any(|x| x.1.len() < 2) {
        return None;
    }
    let mut xprof = Vec::with_capacity(n);
    for k in 0..n {
        if tw[k].is_nan() || (tw[k] == 0.0 && mr[k] == 0.0) {
            return None;
        }
        xprof.push(xs_profile(subtype, p2[k].1, tw[k], ls[k], rs[k], mr[k]));
    }
    match subtype {
        GroundLineSubtype::Channel => ls.iter_mut().for_each(|v| *v = -*v),
        GroundLineSubtype::Levee => rs.iter_mut().for_each(|v| *v = -*v),
    }
    let mm = m_fraction(line);
    let mut out: [Vec<Pm>; 4] = Default::default();
    let with_z = |l: &[Pm], prof: &Profile| -> Option<Vec<Pm>> {
        let len = length(l);
        let plen = (prof[prof.len() - 1].0 - prof[0].0) as f64;
        if (len - plen).abs() > 0.01 && plen > len {
            return None;
        }
        Some(z_from_profile(l, prof, len, true))
    };
    let set_m = |v: Vec<Pm>, m: f64| -> Vec<Pm> { v.into_iter().map(|p| Pm { m, ..p }).collect() };
    for m in 0..n.saturating_sub(1) {
        let x = p2[m].0;
        let us = set_m(with_z(&sel[m].1, &xprof[m])?, x as f64 / total);
        let x2 = p2[m + 1].0;
        let mut s2 = x2;
        if tp[m] > 0.0 && (tw[m] != tw[m + 1] || mr[m] != mr[m + 1]) {
            s2 = f32_max(x, x2 - tw[m] * tp[m]);
        }
        let ds_line = xs_line(&mm, s2, tw[m], mr[m]);
        // Both releases shorten XY. In 6.6 the downstream ribbon points
        // retain the nominal station for their M fraction and elevation.
        let station = if version == RasVersion::V6_6 { x2 } else { s2 };
        let ds = set_m(with_z(&ds_line, &xprof[m])?, station as f64 / total);
        let at = |hit: (f64, f64, usize, f64, usize, f64), st: f32| {
            let p = Pm {
                x: hit.0,
                y: hit.1,
                z: f64::NAN,
                m: st as f64 / total,
            };
            (
                Pop {
                    p,
                    seg: hit.2,
                    frac: hit.3,
                },
                Pop {
                    p,
                    seg: hit.4,
                    frac: hit.5,
                },
            )
        };
        let h0 = if m == 0 && x == 0.0 {
            (mm[0].x, mm[0].y, 0, 0.0, 0, 0.5)
        } else {
            *xs_crossings(&mm, &us).first()?
        };
        let (a0, b0) = at(h0, x);
        let h1 = if m == n - 2 {
            let k = mm.len() - 1;
            (mm[k].x, mm[k].y, k - 1, 1.0, 0, 0.5)
        } else {
            *xs_crossings(&mm, &ds).first()?
        };
        let (a1, b1) = at(h1, station);
        let stream = point_subsection(&mm, &a0, &a1);
        let us_tot = length(&us);
        let ds_tot = length(&ds);
        let targets = [
            (first_pop(&us), first_pop(&ds)),
            (last_pop(&us), last_pop(&ds)),
            (
                pop_at_distance(&us, us_tot, xprof[m][1].0 as f64),
                pop_at_distance(&ds, ds_tot, xprof[m][1].0 as f64),
            ),
            (
                pop_at_distance(&us, us_tot, xprof[m][2].0 as f64),
                pop_at_distance(&ds, ds_tot, xprof[m][2].0 as f64),
            ),
        ];
        for (k, (up, dn)) in targets.iter().enumerate() {
            let o = section_offset(&stream, &b0, &b1, &us, up, &ds, dn);
            if o.len() > 1 {
                out[k].extend(o);
            }
        }
    }
    let [mut lt, mut rt, mut lr, mut rr] = out;
    for v in [&mut lt, &mut lr, &mut rr, &mut rt] {
        let closed = v.len() >= 2 && is_ring(v, 0.01);
        let tail = if closed { v.pop() } else { None };
        trim_self_intersections(v);
        if let Some(t) = tail {
            v.push(t);
        }
    }
    let fr: Vec<f64> = cp.iter().map(|p| p.0 as f64 / total).collect();
    let station = |p: &Pm| (p.m * total) as f32;
    let ridge = |v: &[Pm]| -> Vec<Pm> {
        inject_fractions(v, &fr)
            .into_iter()
            .map(|p| Pm {
                z: query(&cp, station(&p)) as f64,
                ..p
            })
            .collect()
    };
    let along = |vals: &[f32]| -> Profile { p2.iter().zip(vals).map(|(a, &v)| (a.0, v)).collect() };
    let (pmr, ptw, pls, prs) = (along(&mr), along(&tw), along(&ls), along(&rs));
    let toe = |v: &[Pm], slopes: &Profile, side: f64| -> Vec<Pm> {
        inject_fractions(v, &fr)
            .into_iter()
            .map(|p| {
                let s = station(&p);
                let q = query(&cp, s);
                let run = query(&pmr, s) / 2.0 - query(&ptw, s) / 2.0;
                Pm {
                    z: q as f64 + side * (run as f64 * (1.0 / query(slopes, s) as f64)),
                    ..p
                }
            })
            .collect()
    };
    let centre = z_from_profile(&mm, &cp, total, false);
    Some([
        toe(&lt, &pls, -1.0),
        ridge(&lr),
        centre,
        ridge(&rr),
        toe(&rt, &prs, 1.0),
    ])
}

/// .NET `Math.Max` on binary32: NaN when either is NaN.
fn f32_max(a: f32, b: f32) -> f32 {
    if a > b || a.is_nan() { a } else { b }
}

/// Systems of a ground-line layer: named features joined end to start
/// (within 60 ft, same name, elevation type and Elev Pt Tolerance), in
/// joined order. Returns the system of each feature.
fn ground_line_systems(features: &[GroundLine]) -> (Vec<Option<usize>>, Vec<Vec<usize>>) {
    let n = features.len();
    let mut of: Vec<Option<usize>> = vec![None; n];
    let mut systems: Vec<Vec<usize>> = Vec::new();
    let first = |k: usize| Pm::xy(features[k].points[0][0], features[k].points[0][1]);
    let last = |k: usize| {
        let p = features[k].points[features[k].points.len() - 1];
        Pm::xy(p[0], p[1])
    };
    for i in 0..n {
        let name = features[i].system_name.trim();
        if of[i].is_some() || name.is_empty() {
            continue;
        }
        let id = systems.len();
        let mut chain = std::collections::VecDeque::from([i]);
        of[i] = Some(id);
        let joins = |k: usize, of: &[Option<usize>]| {
            k != i
                && of[k].is_none()
                && features[k].system_name.trim() == name
                && features[k].elevation_type == features[i].elevation_type
                && features[k].elev_pt_tolerance.to_bits()
                    == features[i].elev_pt_tolerance.to_bits()
        };
        for forward in [false, true] {
            let mut pt = if forward { last(i) } else { first(i) };
            loop {
                let mut best: Option<(usize, f64)> = None;
                for k in 0..n {
                    if !joins(k, &of) {
                        continue;
                    }
                    let d = dist(pt, if forward { first(k) } else { last(k) });
                    if d < SYSTEM_SEARCH_RADIUS && best.is_none_or(|b| d < b.1) {
                        best = Some((k, d));
                    }
                }
                let Some((k, _)) = best else { break };
                of[k] = Some(id);
                if forward {
                    chain.push_back(k);
                    pt = last(k);
                } else {
                    chain.push_front(k);
                    pt = first(k);
                }
            }
        }
        systems.push(chain.into_iter().collect());
    }
    (of, systems)
}

/// The 6.6 comparison covers an open pair of straight SetIfHigher levees.
fn legacy_named_levee(
    features: &[GroundLine],
    subtype: GroundLineSubtype,
    units: LengthUnits,
    controls: &[ControlPoint],
) -> bool {
    let [first, second] = features else {
        return false;
    };
    let supported = |feature: &GroundLine| {
        feature.points.len() == 2
            && feature.profile.len() >= 2
            && feature.profile[0][0] == 0.0
            && feature
                .profile
                .windows(2)
                .all(|pair| pair[0][0] < pair[1][0])
            && feature.elevation_type == ElevationType::SetIfHigher
            && feature.top_width > 0.0
            && feature.max_reach > feature.top_width
            && feature.left_slope > 0.0
            && feature.left_slope == feature.right_slope
            && (0.0..=1.0).contains(&feature.transition_percent)
            && (feature.elev_pt_tolerance as f32).is_finite()
            && feature.elev_pt_tolerance >= 0.0
    };
    subtype == GroundLineSubtype::Levee
        && units == LengthUnits::Feet
        && controls.len() <= 1
        && controls.iter().all(|p| p.elevation.is_finite())
        && supported(first)
        && supported(second)
        && first.profile.len() <= 3
        && second.profile.len() == 2
        && (controls.is_empty() || first.profile.len() == 2)
        && first.max_reach == second.max_reach
        && first.left_slope == second.left_slope
        && first.top_width != second.top_width
        && first.points[0] != second.points[1]
        && ground_line_systems(features).1 == [vec![0, 1]]
}

/// The ribbon TIN of one system.
fn system_tin(
    features: &[GroundLine],
    members: &[usize],
    subtype: GroundLineSubtype,
    units: LengthUnits,
    control_points: &[ControlPoint],
    version: RasVersion,
) -> Result<Option<CleanTin>, MapError> {
    let fs: Vec<&GroundLine> = members.iter().map(|&k| &features[k]).collect();
    let sys = build_system(&fs);
    let controls = if control_points.is_empty() {
        None
    } else {
        let tol = fs[0].elev_pt_tolerance as f32;
        let end = length(&sys.line) as f32;
        for point in control_points
            .iter()
            .filter(|point| !point.elevation.is_nan())
        {
            let (position, distance) = nearest_on(&sys.line, Pm::xy(point.x, point.y));
            if version == RasVersion::V6_6 && (distance > f64::from(tol) || position.seg != 0) {
                return Err(MapError::Unsupported(
                    "6.6 named levee control must project onto the first member".into(),
                ));
            }
            if distance <= f64::from(tol) {
                let station = distance_along(&sys.line, &position) as f32;
                if station <= 0.0
                    || station >= end
                    || (version == RasVersion::V6_6 && position.frac >= 1.0)
                    || sys.xs.iter().any(|xs| xs.station == station)
                {
                    return Err(MapError::Unsupported(
                        "named ground-line control coincides with a system endpoint or template station".into(),
                    ));
                }
            }
        }
        Some((control_points, tol))
    };
    Ok(system_ribbons(&sys, subtype, units, controls, version)
        .map(|ribbons| ribbon_tin(&ribbons, 0.01)))
}

// ---------------------------------------------------------------------------
// Control points and polygon TINs
// ---------------------------------------------------------------------------

/// Nearest position on `line` (first segment at the smallest distance) and
/// that distance.
fn nearest_on(line: &[Pm], q: Pm) -> (Pop, f64) {
    let (mut best, mut seg) = (f64::MAX, 0);
    for i in 0..line.len() - 1 {
        let d = seg_distance(line[i], line[i + 1], q);
        if d < best {
            best = d;
            seg = i;
        }
    }
    let (a, b) = (line[seg], line[seg + 1]);
    let l = dist(a, b);
    let (p, t) = if l == 0.0 {
        (a, 0.0)
    } else {
        let along = ((b.x - a.x) * (q.x - a.x) + (b.y - a.y) * (q.y - a.y)) / l;
        if along < 0.0 {
            (a, 0.0)
        } else if along > l {
            (b, 1.0)
        } else {
            let t = along / dist(a, b);
            (lerp(a, b, t), t)
        }
    };
    (Pop { p, seg, frac: t }, best)
}

/// Distance along `line` to `at` (segment lengths summed in order).
fn distance_along(line: &[Pm], at: &Pop) -> f64 {
    let mut s = 0.0;
    for i in 0..at.seg {
        s += dist(line[i], line[i + 1]);
    }
    s + dist(line[at.seg], line[at.seg + 1]) * at.frac
}

/// Cumulative segment ends.
fn cumulative(line: &[Pm]) -> Vec<f64> {
    let mut out = Vec::with_capacity(line.len().saturating_sub(1));
    let mut s = 0.0;
    for w in line.windows(2) {
        s += dist(w[0], w[1]);
        out.push(s);
    }
    out
}

/// Distance along with precomputed cumulative lengths.
fn distance_along_fast(line: &[Pm], cum: &[f64], at: &Pop) -> f64 {
    let base = if at.seg > 0 { cum[at.seg - 1] } else { 0.0 };
    base + dist(line[at.seg], line[at.seg + 1]) * at.frac
}

/// Vertex `i` as RAS Mapper lists polyline vertices: the first at the start
/// of segment 0, the others at the end of the previous segment.
fn vertex_pop(line: &[Pm], i: usize) -> Pop {
    if i == 0 {
        Pop {
            p: line[0],
            seg: 0,
            frac: 0.0,
        }
    } else {
        Pop {
            p: line[i],
            seg: i - 1,
            frac: 1.0,
        }
    }
}

/// Control-point stations of a ground line: points within the Elev Pt
/// Tolerance of the centerline set the profile at their nearest station
/// (overriding stored stations); with no stored profile the ends take the
/// elevations of the first and last such point.
fn control_point_stations(
    keys: &mut Profile,
    stored_empty: bool,
    cps: &[ControlPoint],
    tol: f32,
    line: &[Pm],
    len: f64,
) {
    let has = |keys: &Profile, x: f32| keys.iter().any(|k| k.0 == x);
    let mut at_start = has(keys, 0.0);
    let mut at_end = has(keys, len as f32);
    let (mut lo_v, mut lo_s, mut hi_v, mut hi_s) = (0.0_f32, f64::MAX, 0.0_f32, f64::MIN);
    let (first, last) = (line[0], line[line.len() - 1]);
    for cp in control_point_query_order(cps, tol, line)
        .into_iter()
        .map(|i| &cps[i as usize])
    {
        if cp.elevation.is_nan() {
            continue;
        }
        let e = cp.elevation as f32;
        let (at, d) = nearest_on(line, Pm::xy(cp.x, cp.y));
        if d <= tol as f64 {
            let s = distance_along(line, &at);
            let k = s as f32;
            match keys.iter_mut().find(|q| q.0 == k) {
                Some(q) => q.1 = e,
                None => keys.push((k, e)),
            }
            if s < lo_s {
                lo_s = s;
                lo_v = e;
            }
            if s > hi_s {
                hi_s = s;
                hi_v = e;
            }
            if at.p.x == first.x && at.p.y == first.y {
                at_start = true;
            }
            if at.p.x == last.x && at.p.y == last.y {
                at_end = true;
            }
        }
    }
    if !cps.is_empty() && stored_empty {
        if !at_start && !has(keys, 0.0) {
            keys.push((0.0, lo_v));
        }
        if !at_end {
            let (at, _) = nearest_on(line, last);
            let s = distance_along(line, &at) as f32;
            if !has(keys, s) {
                keys.push((s, hi_v));
            }
        }
    }
}

/// The control points a ground line considers, in RAS Mapper's order
/// (`ControlPoints.SpatialQueryFIDs` on the layer's point quadtree; study
/// sections H.2 and I.2): the line's extent grown by 2 x Elev Pt Tolerance on
/// every side. Later points overwrite earlier ones at a shared binary32
/// station, so this order picks the winner.
fn control_point_query_order(cps: &[ControlPoint], tol: f32, line: &[Pm]) -> Vec<u32> {
    let tree = control_point_tree(cps);
    query_grown(&tree, bbox_of(line.iter().map(|p| (p.x, p.y))), tol)
}

/// The layer's control-point quadtree, built from every point in stored
/// order (RAS Mapper's `PointFeatureLayer.CreateQuadTree`).
fn control_point_tree(cps: &[ControlPoint]) -> crate::cp_quadtree::QuadTree {
    crate::cp_quadtree::QuadTree::new(cps.iter().map(|c| [c.x, c.y]).collect())
}

/// `SpatialQueryFIDs` on a feature extent `[x0, y0, x1, y1]` grown by
/// 2 x Elev Pt Tolerance on every side, in the quadtree's query order.
///
/// A NaN or negative tolerance never shrinks the box below the extent: the
/// distance tests reject every perimeter or line point then, but points inside
/// a polygon remain mass points (as before the quadtree order was ported).
fn query_grown(tree: &crate::cp_quadtree::QuadTree, b: [f64; 4], tol: f32) -> Vec<u32> {
    // `f64::max` returns 0 for a NaN growth.
    let g = (2.0 * tol as f64).max(0.0);
    tree.query(b[0] - g, b[2] + g, b[1] - g, b[3] + g)
}

/// Douglas-Peucker filter of a profile (first and last kept). Stations and
/// values are binary32; the cross product is evaluated in binary64 (each
/// product exact, the sums rounded). Binary32 cross terms err by up to 0.25
/// at elevations near 1,600 ft and keep points RAS Mapper drops (Bald Eagle
/// synthetic polygons, 2026-11-27).
fn profile_filter(p: &Profile, tol: f32) -> Profile {
    let n = p.len();
    let mut keep = Vec::new();
    if n > 0 {
        keep.push(0);
    }
    if n > 1 {
        keep.push(n - 1);
    }
    fn dp(p: &Profile, first: usize, last: usize, tol: f32, keep: &mut Vec<usize>) {
        if last - first <= 1 {
            return;
        }
        let (a, b) = (p[first], p[last]);
        let d3 = (((b.0 - a.0) as f64).powi(2) + ((b.1 - a.1) as f64).powi(2)).sqrt() as f32;
        let (mut best, mut at) = (0.0_f32, 0);
        let (a0, a1, b0, b1) = (a.0 as f64, a.1 as f64, b.0 as f64, b.1 as f64);
        for (i, q) in p.iter().enumerate().take(last).skip(first + 1) {
            let (q0, q1) = (q.0 as f64, q.1 as f64);
            let v = ((a0 * b1 + b0 * q1 + q0 * a1 - b0 * a1 - q0 * b1 - a0 * q1).abs() / d3 as f64)
                as f32;
            if v > best {
                best = v;
                at = i;
            }
        }
        if best > tol {
            keep.push(at);
            dp(p, first, at, tol, keep);
            dp(p, at, last, tol, keep);
        }
    }
    if n > 1 {
        dp(p, 0, n - 1, tol, &mut keep);
    }
    keep.sort_unstable();
    keep.iter().map(|&i| p[i]).collect()
}

/// The perimeter's points with z from the perimeter profile; vertices before
/// the first or after the last station interpolate across the ring's start.
fn perimeter_points(ring: &[Pm], prof: &Profile) -> Option<Vec<Pm>> {
    let len0 = length(ring);
    if prof.len() >= 2 {
        let plen = (prof[prof.len() - 1].0 - prof[0].0) as f64;
        if (len0 - plen).abs() > 0.01 && plen > len0 {
            return None;
        }
    }
    let line = z_from_profile(ring, prof, len0, true);
    let total = length(&line);
    let cum = cumulative(&line);
    let key = |p: &Pm| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits(), p.m.to_bits()];
    let mut map = std::collections::HashMap::new();
    for i in 0..line.len() {
        map.insert(key(&line[i]), vertex_pop(&line, i));
    }
    let (p0, pn) = (prof[0], prof[prof.len() - 1]);
    let wrap: Profile = vec![pn, (total as f32 + p0.0, p0.1)];
    let mut out = line.clone();
    for (j, p) in line.iter().enumerate() {
        let at = map[&key(p)];
        let s = distance_along_fast(&line, &cum, &at) as f32;
        if s <= p0.0 {
            out[j].z = query(&wrap, (total + s as f64) as f32) as f64;
        } else if s > pn.0 {
            out[j].z = query(&wrap, s) as f64;
        } else {
            out[j].z = query(prof, s) as f64;
        }
    }
    Some(out)
}

fn multi_part_polygon(name: &str) -> MapError {
    MapError::Unsupported(format!(
        "polygon layer {name:?}: multi-part polygons with boundary elevations, shape Z or control points are not qualified"
    ))
}

fn v66_samples_boundaries(name: &str) -> MapError {
    MapError::Unsupported(format!(
        "polygon layer {name:?}: HEC-RAS 6.6 samples boundary elevations from the terrain (not qualified)"
    ))
}

fn sampled_boundaries_v7_only(name: &str) -> MapError {
    MapError::Unsupported(format!(
        "polygon layer {name:?}: boundary elevations sampled from the terrain (no stored profile, no perimeter control point) are qualified for the 7.0.1 rule only"
    ))
}

fn sampled_boundaries_need_sources(name: &str) -> MapError {
    MapError::Unsupported(format!(
        "polygon layer {name:?}: boundary elevations sampled from the terrain need the terrain sources"
    ))
}

/// Whether a control point lies within Elev Pt Tolerance of the perimeter,
/// outside the polygon (the perimeter-profile test of [`polygon_tin`]).
fn has_perimeter_control(
    f: &Polygon,
    cps: &[ControlPoint],
    cp_tree: &crate::cp_quadtree::QuadTree,
) -> bool {
    if !f.generate_boundary || f.use_shape_z {
        return false;
    }
    let mut ring: Vec<Pm> = f.rings[0].iter().map(|p| Pm::xy(p[0], p[1])).collect();
    let (a, b) = (ring[0], ring[ring.len() - 1]);
    if !(a.x == b.x && a.y == b.y) {
        ring.push(a);
    }
    let tol = f.elev_pt_tolerance as f32;
    let extent = bbox_of(f.rings.iter().flatten().map(|p| (p[0], p[1])));
    query_grown(cp_tree, extent, tol)
        .into_iter()
        .map(|i| &cps[i as usize])
        .any(|c| {
            !c.elevation.is_nan()
                && !point_in_rings(&f.rings, c.x, c.y, false)
                && nearest_on(&ring, Pm::xy(c.x, c.y)).1 <= tol as f64
        })
}

/// Whether a polygon's stored perimeter profile spans more than its perimeter
/// (the refusal of [`perimeter_points`]).
fn stored_profile_longer_than_perimeter(f: &Polygon) -> bool {
    if f.profile.len() < 2 {
        return false;
    }
    let mut ring: Vec<Pm> = f.rings[0].iter().map(|p| Pm::xy(p[0], p[1])).collect();
    let (a, b) = (ring[0], ring[ring.len() - 1]);
    if !(a.x == b.x && a.y == b.y) {
        ring.push(a);
    }
    let len0 = length(&ring);
    let mut min_s = f32::INFINITY;
    let mut max_s = f32::NEG_INFINITY;
    for p in &f.profile {
        let s = p[0] as f32;
        if s.is_finite() {
            min_s = min_s.min(s);
            max_s = max_s.max(s);
        }
    }
    if !min_s.is_finite() || !max_s.is_finite() || min_s >= max_s {
        return false;
    }
    let plen = (max_s - min_s) as f64;
    (len0 - plen).abs() > 0.01 && plen > len0
}

/// The release refusals of [`polygon_tin`], checked for every polygon that
/// needs a TIN whether or not it reaches the output grid, so that a request
/// is refused (or not) independently of its crop.
#[allow(clippy::too_many_arguments)]
fn polygon_release_check(
    f: &Polygon,
    cps: &[ControlPoint],
    cp_tree: &std::cell::OnceCell<crate::cp_quadtree::QuadTree>,
    name: &str,
    samples_boundaries: bool,
    has_boundary_sampler: bool,
    has_terrain_sampler: bool,
    v7: bool,
) -> Result<(), MapError> {
    if f.rings.len() != 1 {
        return Err(multi_part_polygon(name));
    }
    if !f.generate_boundary {
        return Ok(());
    }
    let refusal = if samples_boundaries {
        (!has_boundary_sampler).then(|| v66_samples_boundaries(name))
    } else if f.profile.is_empty() && !has_boundary_sampler {
        if !v7 {
            Some(sampled_boundaries_v7_only(name))
        } else if !has_terrain_sampler {
            Some(sampled_boundaries_need_sources(name))
        } else {
            None
        }
    } else if !f.profile.is_empty() && stored_profile_longer_than_perimeter(f) {
        Some(MapError::Unsupported(format!(
            "polygon layer {name:?}: a perimeter profile longer than the perimeter is not qualified"
        )))
    } else {
        None
    };
    match refusal {
        Some(error)
            if !has_perimeter_control(f, cps, cp_tree.get_or_init(|| control_point_tree(cps))) =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

/// Bytes a cached polygon TIN holds.
fn tin_bytes(tin: &CleanTin) -> u64 {
    (tin.points.capacity() as u64)
        .saturating_mul(size_of::<[f64; 3]>() as u64)
        .saturating_add((tin.triangles.capacity() as u64).saturating_mul(12))
}

/// Whether a polygon needs RAS Mapper's perimeter TIN rather than the
/// constant fill: boundary elevations, shape Z, or a control point inside.
fn polygon_needs_tin(f: &Polygon, cps: &[ControlPoint]) -> bool {
    f.generate_boundary
        || f.use_shape_z
        || cps
            .iter()
            .any(|c| !c.elevation.is_nan() && point_in_rings(&f.rings, c.x, c.y, false))
}

/// The perimeter TIN of a polygon (single ring; [`validate`] refuses more).
#[allow(clippy::too_many_arguments)]
fn polygon_tin(
    f: &Polygon,
    cps: &[ControlPoint],
    cp_tree: &crate::cp_quadtree::QuadTree,
    units: LengthUnits,
    name: &str,
    samples_boundaries: bool,
    boundary_sampler: &mut Option<&mut BoundarySampler<'_>>,
    terrain_sampler: Option<&TerrainSampler>,
    v7: bool,
    retained: u64,
    tin_budget: Option<u64>,
) -> Result<Option<CleanTin>, MapError> {
    if f.rings.len() != 1 {
        return Err(multi_part_polygon(name));
    }
    let mut ring: Vec<Pm> = f.rings[0].iter().map(|p| Pm::xy(p[0], p[1])).collect();
    if f.use_shape_z {
        for (p, z) in ring.iter_mut().zip(&f.vertex_z) {
            p.z = *z;
        }
    }
    let (a, b) = (ring[0], ring[ring.len() - 1]);
    if !(a.x == b.x && a.y == b.y) {
        ring.push(a);
    }
    let si = units == LengthUnits::Meters;
    let tol = f.elev_pt_tolerance as f32;
    let total = length(&ring);
    let cum = cumulative(&ring);
    let mut pf: Profile = Vec::new();
    let mut point_limit = None;
    let mut explicit_boundary = false;
    let mut stations: Vec<f64> = Vec::new();
    let mut mass: Vec<[f64; 3]> = Vec::new();
    let mut on_perimeter = 0;
    let mut sampled_profile: Option<Profile> = None;
    // RAS Mapper's `ComputePolygonCtrlPts` (study L.3): the layer's quadtree
    // query of the polygon extent grown by 2 x Elev Pt Tolerance, in query
    // order. Interior points become mass points (and Delaunay insertions) in
    // that order; on the perimeter, the first point per station wins.
    let extent = bbox_of(f.rings.iter().flatten().map(|p| (p[0], p[1])));
    for c in query_grown(cp_tree, extent, tol)
        .into_iter()
        .map(|i| &cps[i as usize])
    {
        if c.elevation.is_nan() {
            continue;
        }
        let e = c.elevation as f32;
        if point_in_rings(&f.rings, c.x, c.y, false) {
            mass.push([c.x, c.y, e as f64]);
            continue;
        }
        let (at, d) = nearest_on(&ring, Pm::xy(c.x, c.y));
        if f.generate_boundary && !f.use_shape_z && d <= tol as f64 {
            let s = distance_along_fast(&ring, &cum, &at);
            if !stations.contains(&s) {
                pf.push((s as f32, e));
                stations.push(s);
                on_perimeter += 1;
            }
        }
    }
    if f.use_shape_z && !f.generate_boundary {
        for i in 0..ring.len() {
            let s = distance_along_fast(&ring, &cum, &vertex_pop(&ring, i));
            if !stations.contains(&s) {
                pf.push((s as f32, ring[i].z as f32));
                stations.push(s);
            }
        }
    } else if f.generate_boundary && on_perimeter == 0 {
        if samples_boundaries {
            let Some(sample) = boundary_sampler.as_deref_mut() else {
                return Err(v66_samples_boundaries(name));
            };
            if !total.is_finite() || total > f32::MAX as f64 {
                return Err(MapError::Unsupported(format!(
                    "polygon layer {name:?}: perimeter exceeds Float32 station range"
                )));
            }
            let (profile, budget) = sample(&f.rings[0], units, retained)?;
            pf = profile;
            if pf.is_empty() {
                return Err(MapError::Unsupported(format!(
                    "polygon layer {name:?}: terrain sampling returned no perimeter elevations"
                )));
            }
            const BYTES_PER_TIN_POINT: u64 = 1024;
            let profile_bytes = (pf.capacity() as u64).saturating_mul(8);
            // `budget` is already net of `retained` (deducted before sampling).
            let limit = (budget.saturating_sub(profile_bytes) / BYTES_PER_TIN_POINT)
                .min(i32::MAX as u64 / 4) as usize;
            let planned = ring
                .len()
                .saturating_add(pf.len())
                .saturating_add(mass.len())
                .saturating_add(8);
            if planned > limit {
                return Err(MapError::Budget(export_tin::PERIMETER_POINT_BUDGET.into()));
            }
            point_limit = Some(limit);
            explicit_boundary = true;
        } else if f.profile.is_empty() {
            if !total.is_finite() || total > f32::MAX as f64 {
                return Err(MapError::Unsupported(format!(
                    "polygon layer {name:?}: perimeter exceeds Float32 station range"
                )));
            }
            if let Some(sample) = boundary_sampler.as_deref_mut() {
                let (profile, budget) = sample(&f.rings[0], units, retained)?;
                pf = profile;
                if pf.is_empty() {
                    return Err(MapError::Unsupported(format!(
                        "polygon layer {name:?}: terrain sampling returned no perimeter elevations"
                    )));
                }
                const BYTES_PER_TIN_POINT: u64 = 1024;
                let profile_bytes = (pf.capacity() as u64).saturating_mul(8);
                // `budget` is already net of `retained` (deducted before sampling).
                let limit = (budget.saturating_sub(profile_bytes) / BYTES_PER_TIN_POINT)
                    .min(i32::MAX as u64 / 4) as usize;
                let planned = ring
                    .len()
                    .saturating_add(pf.len())
                    .saturating_add(mass.len())
                    .saturating_add(8);
                if planned > limit {
                    return Err(MapError::Budget(export_tin::PERIMETER_POINT_BUDGET.into()));
                }
                point_limit = Some(limit);
                explicit_boundary = true;
            } else {
                // RAS Mapper samples the unmodified terrain along the perimeter
                // (its terrain profiler, filter tolerance 0.01 in any units),
                // then sorts and filters the profile as any other.
                if !v7 {
                    return Err(sampled_boundaries_v7_only(name));
                }
                let Some(sampler) = terrain_sampler else {
                    return Err(sampled_boundaries_need_sources(name));
                };
                let line: Vec<[f64; 2]> = ring.iter().map(|p| [p.x, p.y]).collect();
                let line_bytes =
                    (line.capacity() as u64).saturating_mul(size_of::<[f64; 2]>() as u64);
                let sampled = sampler.profile(&line, 0.01, retained.saturating_add(line_bytes))?;
                drop(line);
                if sampled.len() < 2 {
                    return Err(MapError::Unsupported(format!(
                        "polygon layer {name:?}: boundary elevations sampled from the terrain: the perimeter has no terrain data"
                    )));
                }
                const BYTES_PER_TIN_POINT: u64 = 1024;
                let profile_bytes = (sampled.capacity() as u64).saturating_mul(8);
                let limit = (sampler
                    .budget
                    .saturating_sub(retained)
                    .saturating_sub(profile_bytes)
                    / BYTES_PER_TIN_POINT)
                    .min(i32::MAX as u64 / 4) as usize;
                let planned = ring
                    .len()
                    .saturating_add(sampled.len())
                    .saturating_add(mass.len())
                    .saturating_add(8);
                if planned > limit {
                    return Err(MapError::Budget(export_tin::PERIMETER_POINT_BUDGET.into()));
                }
                point_limit = Some(limit);
                sampled_profile = Some(sampled);
            }
        } else {
            for p in &f.profile {
                let x = p[0] as f32;
                if !stations.contains(&(x as f64)) {
                    pf.push((x, p[1] as f32));
                    stations.push(x as f64);
                }
            }
        }
    }
    if let Some(mut sp) = sampled_profile {
        // `List.Sort` (introsort) of the sampled profile.
        let cap = sp.len().next_power_of_two().max(4);
        terrain_profile::sort_by_station(&mut sp, cap);
        pf = sp;
    } else if pf.is_empty() {
        let v = f.elevation as f32;
        pf.push((0.0, v));
        pf.push((total as f32, v));
    }
    sort_stations(&mut pf);
    let ftol = if si { 0.01_f32 * 0.3048 } else { 0.01_f32 };
    let pf = if explicit_boundary {
        pf
    } else {
        profile_filter(&pf, ftol)
    };
    let Some(pts) = perimeter_points(&ring, &pf) else {
        return Err(MapError::Unsupported(format!(
            "polygon layer {name:?}: a perimeter profile longer than the perimeter is not qualified"
        )));
    };
    if point_limit.is_none()
        && let Some(budget) = tin_budget
    {
        const BYTES_PER_TIN_POINT: u64 = 1024;
        let profile_bytes = (pf.capacity() as u64).saturating_mul(8);
        let limit = (budget
            .saturating_sub(retained)
            .saturating_sub(profile_bytes)
            / BYTES_PER_TIN_POINT)
            .min(i32::MAX as u64 / 4) as usize;
        let planned = pts.len().saturating_add(mass.len()).saturating_add(8);
        if planned > limit {
            return Err(MapError::Budget(export_tin::PERIMETER_POINT_BUDGET.into()));
        }
        point_limit = Some(limit);
    }
    let perim: Vec<[f64; 3]> = pts.iter().map(|p| [p.x, p.y, p.z]).collect();
    let ttol = if si { 0.1_f32 * 0.3048 } else { 0.1_f32 } as f64;
    match export_tin::perimeter_tin(&perim, &mass, ttol, point_limit) {
        Ok(tin) => Ok(Some(tin)),
        Err(error) if error.0 == export_tin::PERIMETER_POINT_BUDGET => {
            Err(MapError::Budget(error.0.into()))
        }
        Err(error) if explicit_boundary => Err(MapError::Unsupported(format!(
            "polygon layer {name:?}: sampled perimeter TIN: {}",
            error.0
        ))),
        Err(_) => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

fn point_in_rings(rings: &[Vec<[f64; 2]>], x: f64, y: f64, include_boundary: bool) -> bool {
    let mut inside = false;
    for ring in rings {
        let n = ring.len();
        let mut j = n - 1;
        for i in 0..n {
            let (xi, yi) = (ring[i][0], ring[i][1]);
            let (xj, yj) = (ring[j][0], ring[j][1]);
            if x >= xi.min(xj)
                && x <= xi.max(xj)
                && y >= yi.min(yj)
                && y <= yi.max(yj)
                && (x - xi) * (yj - yi) == (y - yi) * (xj - xi)
            {
                return include_boundary;
            }
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
    }
    inside
}

fn ellipse_contains(f: &Ellipse, x: f64, y: f64) -> bool {
    let (dx, dy) = (x - f.center[0], y - f.center[1]);
    if f.radius_x == f.radius_y {
        return (dx * dx + dy * dy).sqrt() <= f.radius_x;
    }
    let a = (0.0 - f.rotation) * std::f64::consts::PI / 180.0;
    let (c, s) = (a.cos(), a.sin());
    let u = (c * dx + s * dy).powi(2);
    let v = (s * dx - c * dy).powi(2);
    u / (f.radius_x * f.radius_x) + v / (f.radius_y * f.radius_y) <= 1.0
}

impl EncroachmentTin {
    fn validate(&self, layer_type: &str, name: &str) -> Result<(), MapError> {
        let fail = || invalid(format!("{layer_type} layer {name:?}: invalid prepared TIN"));
        if self.points.len() < 3
            || self.triangles.is_empty()
            || !self
                .points
                .iter()
                .all(|&[x, y, z]| x.is_finite() && y.is_finite() && (z as f32).is_finite())
        {
            return Err(fail());
        }
        for &indices in &self.triangles {
            let [Some(a), Some(b), Some(c)] =
                indices.map(|i| usize::try_from(i).ok().and_then(|i| self.points.get(i)))
            else {
                return Err(fail());
            };
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if !area.is_finite() || area <= 0.0 {
                return Err(fail());
            }
        }
        Ok(())
    }
}

impl Tree {
    fn validate(&self, name: &str) -> Result<(), MapError> {
        if !self.center.iter().all(|coordinate| coordinate.is_finite())
            || ![
                self.diameter,
                self.length,
                self.root_width,
                self.root_length,
            ]
            .into_iter()
            .all(|dimension| dimension.is_finite() && dimension > 0.0)
            || !(-360.0..=360.0).contains(&self.rotation)
            || !(self.elevation as f32).is_finite()
            || !((self.elevation + self.diameter) as f32).is_finite()
            || !((self.elevation + (self.diameter + self.root_width) * 0.5) as f32).is_finite()
            || self.elevation_type == ElevationType::Add
        {
            return Err(invalid(format!(
                "tree layer {name:?}: invalid geometry or elevation mode"
            )));
        }
        Ok(())
    }

    fn draw(
        &self,
        grid: &Grid,
        tiles: &Tiles,
        name: &str,
        native_affine_edges: bool,
        mut set: impl FnMut(usize, usize, f32),
    ) -> Result<(), MapError> {
        let [cx, cy] = self.center;
        let h = self.length * 0.5;
        let root_end = -h - self.root_length;
        let parts = [
            (
                self.diameter * 0.5,
                -h,
                h,
                (self.elevation + self.diameter) as f32,
            ),
            (
                self.root_width * 0.5,
                root_end,
                -h,
                (self.elevation + (self.diameter + self.root_width) * 0.5) as f32,
            ),
        ];
        if native_affine_edges
            && self.rotation != 0.0
            && pier::uses_small_sine_rotation(self.rotation)
        {
            // The trunk and root wad rotate around the same stored pivot.
            // Each keeps the native rectangle's world-space edge ownership.
            for (half, near, far, elevation) in parts {
                let ring = pier::ring(
                    self.center,
                    [cx - half, cy + near, cx + half, cy + far],
                    self.rotation,
                );
                if !ring
                    .iter()
                    .flatten()
                    .all(|coordinate| coordinate.is_finite())
                {
                    return Err(invalid(format!("tree layer {name:?}: invalid bounds")));
                }
                let bounds = bbox_of(ring.into_iter().map(|[x, y]| (x, y)));
                let [row_start, row_end, col_start, col_end] = pier::pixel_window(grid, bounds);
                for (ti, tj, tile, rows, cols) in tiles.over(bounds) {
                    for row in row_start.max(ti * TILE)..row_end.min(ti * TILE + rows) {
                        let y = tile.ccy((row - ti * TILE) as i64);
                        for col in col_start.max(tj * TILE)..col_end.min(tj * TILE + cols) {
                            let x = tile.ccx((col - tj * TILE) as i64);
                            if pier::contains_ring(&ring, [x, y]) {
                                set(row, col, elevation);
                            }
                        }
                    }
                }
            }
            return Ok(());
        }

        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let w = self.diameter.max(self.root_width) * 0.5;
        let bounds = bbox_of(
            [[-w, root_end], [w, root_end], [w, h], [-w, h]]
                .into_iter()
                .map(|[u, t]| (cx + cos * u + sin * t, cy - sin * u + cos * t)),
        );
        if !bounds.iter().all(|coordinate| coordinate.is_finite()) {
            return Err(invalid(format!("tree layer {name:?}: invalid bounds")));
        }
        let tolerance = if self.rotation == 0.0 {
            0.0
        } else {
            32.0 * f64::EPSILON * (cx.abs().max(cy.abs()) + h + w + self.root_length)
        };
        for (l, m, tile, rows, columns) in tiles.over(bounds) {
            for row in 0..rows {
                let dy = tile.ccy(row as i64) - cy;
                for col in 0..columns {
                    let dx = tile.ccx(col as i64) - cx;
                    let u = cos * dx - sin * dy;
                    let t = sin * dx + cos * dy;
                    for (half, near, far, elevation) in parts {
                        if u.abs() > half + tolerance || t < near - tolerance || t > far + tolerance
                        {
                            continue;
                        }
                        if tolerance != 0.0
                            && ((u.abs() - half).abs() <= tolerance
                                || (t - near).abs() <= tolerance
                                || (t - far).abs() <= tolerance)
                        {
                            return Err(MapError::Unsupported(format!(
                                "tree layer {name:?}: pixel center is numerically close to a rotated edge"
                            )));
                        }
                        if u >= -half && u < half && t > near && t <= far {
                            set(l * TILE + row, m * TILE + col, elevation);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

struct ConvexFootprint<const N: usize> {
    vertices: [[f64; 2]; N],
    inward_normals: [[f64; 2]; N],
    bounds: [f64; 4],
    edge_tolerance: f64,
}

impl Rectangle {
    fn footprint(&self, name: &str) -> Result<ConvexFootprint<4>, MapError> {
        if self.width <= 0.0 || self.height <= 0.0 {
            return Err(invalid(format!(
                "rectangle layer {name:?}: invalid dimensions"
            )));
        }
        let (w, h) = (self.width * 0.5, self.height * 0.5);
        convex_footprint(
            self.center,
            [[-w, -h], [w, -h], [w, h], [-w, h]],
            self.rotation,
            self.elevation,
            self.elevation_type,
            name,
        )
    }
}

impl Triangle {
    fn footprint(&self, name: &str) -> Result<ConvexFootprint<3>, MapError> {
        convex_footprint(
            self.center,
            self.vertices
                .map(|[x, y]| [x - self.center[0], y - self.center[1]]),
            self.rotation,
            self.elevation,
            self.elevation_type,
            name,
        )
    }

    fn draw_native(
        &self,
        grid: &Grid,
        tiles: &Tiles,
        name: &str,
        mut set: impl FnMut(usize, usize),
    ) -> Result<(), MapError> {
        let [a, b, c] = pier::rotate_world_vertices(self.center, self.vertices, self.rotation);
        let [ux, uy] = [a[0] - c[0], a[1] - c[1]];
        let [vx, vy] = [b[0] - c[0], b[1] - c[1]];
        let area = ux * vy - uy * vx;
        if !area.is_finite() || area == 0.0 {
            return Err(invalid(format!(
                "triangle layer {name:?}: degenerate rotated footprint"
            )));
        }
        const TOLERANCE: f64 = 1e-6;
        let [xmin, ymin, xmax, ymax] = bbox_of([a, b, c].into_iter().map(|[x, y]| (x, y)));
        let dx = (xmax - xmin) * TOLERANCE;
        let dy = (ymax - ymin) * TOLERANCE;
        let bounds = [xmin - dx, ymin - dy, xmax + dx, ymax + dy];
        let [row_start, row_end, col_start, col_end] = pier::pixel_window(grid, bounds);
        for (ti, tj, tile, rows, cols) in tiles.over(bounds) {
            for row in row_start.max(ti * TILE)..row_end.min(ti * TILE + rows) {
                let y = tile.ccy((row - ti * TILE) as i64);
                for col in col_start.max(tj * TILE)..col_end.min(tj * TILE + cols) {
                    let x = tile.ccx((col - tj * TILE) as i64);
                    let [dx, dy] = [x - c[0], y - c[1]];
                    let wa = (dx * vy - dy * vx) / area;
                    let wb = (ux * dy - uy * dx) / area;
                    let wc = (1.0 - wa) - wb;
                    if [wa, wb, wc]
                        .into_iter()
                        .all(|weight| (-TOLERANCE..=1.0 + TOLERANCE).contains(&weight))
                    {
                        set(row, col);
                    }
                }
            }
        }
        Ok(())
    }
}

fn convex_footprint<const N: usize>(
    center: [f64; 2],
    offsets: [[f64; 2]; N],
    rotation: f64,
    elevation: f64,
    elevation_type: ElevationType,
    name: &str,
) -> Result<ConvexFootprint<N>, MapError> {
    if matches!(elevation_type, ElevationType::Add) {
        return Err(MapError::Unsupported(format!(
            "shape layer {name:?}: Add is not qualified"
        )));
    }
    if !(-360.0..=360.0).contains(&rotation) {
        return Err(MapError::Unsupported(format!(
            "shape layer {name:?}: rotation must be within -360 to 360 degrees"
        )));
    }
    let (s, c) = rotation.to_radians().sin_cos();
    let vertices = offsets.map(|[x, y]| [center[0] + (c * x + s * y), center[1] + (c * y - s * x)]);
    let bounds = bbox_of(vertices.iter().map(|&[x, y]| (x, y)));
    let coordinate_scale = vertices
        .iter()
        .flatten()
        .fold(1.0_f64, |s, x| s.max(x.abs()));
    let offset_scale = offsets
        .iter()
        .flatten()
        .fold(0.0_f64, |s, x| s.max(x.abs()));
    // Native edge ownership varies at ties. Exclude both coordinate and
    // local rotation roundoff from the admitted interior/exterior test.
    let edge_tolerance =
        32.0 * f64::EPSILON * coordinate_scale + 8.0 * f64::from(f32::EPSILON) * offset_scale;
    if !(elevation as f32).is_finite() || !vertices.iter().flatten().all(|v| v.is_finite()) {
        return Err(invalid(format!(
            "shape layer {name:?}: non-finite geometry or elevation"
        )));
    }
    let d1 = [
        vertices[1][0] - vertices[0][0],
        vertices[1][1] - vertices[0][1],
    ];
    let d2 = [
        vertices[2][0] - vertices[0][0],
        vertices[2][1] - vertices[0][1],
    ];
    let turn = d1[0] * d2[1] - d1[1] * d2[0];
    if !turn.is_finite() || turn == 0.0 {
        return Err(invalid(format!(
            "shape layer {name:?}: degenerate footprint"
        )));
    }
    let handedness = turn.signum();
    let mut inward_normals = [[0.0; 2]; N];
    for (i, normal) in inward_normals.iter_mut().enumerate() {
        let [x, y] = vertices[i];
        let [x_next, y_next] = vertices[(i + 1) % N];
        let (dx, dy) = (x_next - x, y_next - y);
        let length = dx.hypot(dy);
        if !length.is_finite() || length <= edge_tolerance {
            return Err(invalid(format!("shape layer {name:?}: degenerate edge")));
        }
        *normal = [-dy / length * handedness, dx / length * handedness];
    }
    Ok(ConvexFootprint {
        vertices,
        inward_normals,
        bounds,
        edge_tolerance,
    })
}

impl<const N: usize> ConvexFootprint<N> {
    fn draw(
        &self,
        tiles: &Tiles,
        name: &str,
        mut set: impl FnMut(usize, usize),
    ) -> Result<(), MapError> {
        let [xmin, ymin, xmax, ymax] = self.bounds;
        let tol = self.edge_tolerance;
        let bounds = [xmin - tol, ymin - tol, xmax + tol, ymax + tol];
        for (l, m, tile, rows, cols) in tiles.over(bounds) {
            for row in 0..rows {
                let y = tile.ccy(row as i64);
                if y < bounds[1] || y > bounds[3] {
                    continue;
                }
                for col in 0..cols {
                    let x = tile.ccx(col as i64);
                    if x < bounds[0] || x > bounds[2] {
                        continue;
                    }
                    let distance = self
                        .vertices
                        .iter()
                        .zip(&self.inward_normals)
                        .fold(f64::INFINITY, |d, (&[vx, vy], &[nx, ny])| {
                            d.min((x - vx) * nx + (y - vy) * ny)
                        });
                    if distance.abs() <= tol {
                        return Err(MapError::Unsupported(format!(
                            "shape layer {name:?}: an output pixel center lies on or numerically close to an edge"
                        )));
                    }
                    if distance > tol {
                        set(l * TILE + row, m * TILE + col);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Output tiles of the grid, with their RAS Mapper geometry.
struct Tiles {
    lattice: OutputLattice,
    tx: usize,
    ty: usize,
    width: usize,
    height: usize,
}

impl Tiles {
    fn new(grid: &Grid) -> Self {
        Tiles {
            lattice: OutputLattice::new(grid),
            tx: grid.width.div_ceil(TILE),
            ty: grid.height.div_ceil(TILE),
            width: grid.width,
            height: grid.height,
        }
    }

    /// Tiles overlapping `[xmin, ymin, xmax, ymax]`, with their grid row and
    /// column counts.
    fn over(&self, b: [f64; 4]) -> Vec<(usize, usize, TileGrid, usize, usize)> {
        let e = [b[0], b[2], b[1], b[3]];
        let mut out = Vec::new();
        for l in 0..self.ty {
            for m in 0..self.tx {
                let tg = self.lattice.tile_grid(l, m);
                if tg.overlaps(&e) {
                    let rows = TILE.min(self.height - l * TILE);
                    let cols = TILE.min(self.width - m * TILE);
                    out.push((l, m, tg, rows, cols));
                }
            }
        }
        out
    }

    /// The tile rows `l0..=l1` and columns `m0..=m1` whose grids overlap
    /// `[xmin, ymin, xmax, ymax]` (the test of [`Tiles::over`]), if any.
    /// Tile edges are monotone in the tile index, so each bound is a binary
    /// search; a NaN box overlaps every tile, as in `TileGrid::overlaps`.
    fn span(&self, b: [f64; 4]) -> Option<(usize, usize, usize, usize)> {
        if self.tx == 0 || self.ty == 0 {
            return None;
        }
        if b.iter().any(|v| v.is_nan()) {
            return Some((0, self.ty - 1, 0, self.tx - 1));
        }
        // The first index in `0..n` where `pred` turns false.
        fn split(n: usize, pred: impl Fn(usize) -> bool) -> usize {
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if pred(mid) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            lo
        }
        let [left, bottom, right, top] = b;
        let g = |l: usize, m: usize| self.lattice.tile_grid(l, m);
        let m0 = split(self.tx, |m| g(0, m).max_x < left);
        let m1 = split(self.tx, |m| g(0, m).min_x <= right);
        let l0 = split(self.ty, |l| g(l, 0).min_y > top);
        let l1 = split(self.ty, |l| g(l, 0).max_y >= bottom);
        (m0 < m1 && l0 < l1).then(|| (l0, l1 - 1, m0, m1 - 1))
    }
}

/// A polygon layer's spatial index as RAS Mapper builds it for feature
/// order: `max(1, min(4096, round_half_even(n / 32)))` bins over the union of
/// the feature boxes (rows = floor(sqrt(bins / aspect)), columns =
/// floor(that root x aspect); square cells 1.01 x the larger span, centred
/// on the union; row 0 at the top). Each feature is listed, by its box, in
/// every bin it touches, so a bin lists IDs ascending. A query visits the
/// extent's bins row by row and keeps each feature's first appearance. Under
/// 48 features there is one bin: ascending ID order.
///
/// The bin lists are not materialized: a feature's first appearance in a
/// query is the first bin (row, then column) of the overlap of its bin
/// rectangle with the query's, so sorting by that bin and then by ID gives
/// the same order from one rectangle per feature.
struct PolygonBins {
    min_x: f64,
    max_y: f64,
    cell: f64,
    rows: i64,
    cols: i64,
    /// Per feature: its bin rows and columns `(r0, r1, c0, c1)`.
    spans: Vec<(i64, i64, i64, i64)>,
}

impl PolygonBins {
    fn new(boxes: &[[f64; 4]]) -> Self {
        let n = boxes.len();
        let want = ((n as f64 / 32.0).round_ties_even() as i64).clamp(1, 4096);
        let u = boxes.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            },
        );
        let (dx, dy) = (u[2] - u[0], u[3] - u[1]);
        let (mut rows, mut cols) = (1_i64, 1_i64);
        if want > 1 {
            let aspect = dx / dy;
            let s = (want as f64 / aspect).sqrt();
            let floor = |v: f64| if v.is_finite() { v.floor() as i64 } else { 0 };
            rows = floor(s);
            cols = floor(s * aspect);
            // Fallbacks for a degenerate aspect (not observed natively).
            if rows < 1 {
                rows = 1;
                cols = want;
            }
            if cols < 1 {
                cols = 1;
                rows = want;
            }
        }
        let cell = (dy / rows as f64).max(dx / cols as f64) * 1.01;
        let (cx, cy) = ((u[0] + u[2]) * 0.5, (u[1] + u[3]) * 0.5);
        let mut idx = PolygonBins {
            min_x: cx - cols as f64 * cell * 0.5,
            max_y: cy + rows as f64 * cell * 0.5,
            cell,
            rows,
            cols,
            spans: Vec::new(),
        };
        idx.spans = boxes.iter().map(|b| idx.range(b)).collect();
        idx
    }

    /// Bin rows and columns covering `[xmin, ymin, xmax, ymax]`, clamped.
    fn range(&self, b: &[f64; 4]) -> (i64, i64, i64, i64) {
        if self.rows * self.cols == 1 || self.cell.is_nan() || self.cell <= 0.0 {
            return (0, 0, 0, 0);
        }
        let col = |x: f64| (((x - self.min_x) / self.cell).floor() as i64).clamp(0, self.cols - 1);
        let row = |y: f64| (((self.max_y - y) / self.cell).floor() as i64).clamp(0, self.rows - 1);
        (row(b[3]), row(b[1]), col(b[0]), col(b[2]))
    }

    /// Orders a tile's candidate features as RAS Mapper's query of the tile
    /// extent returns them; candidates outside the queried bins are dropped.
    fn order(&self, tg: &TileGrid, candidates: &mut Vec<u32>) {
        let (r0, r1, c0, c1) = self.range(&[tg.min_x, tg.min_y, tg.max_x, tg.max_y]);
        candidates.retain(|&i| {
            let (fr0, fr1, fc0, fc1) = self.spans[i as usize];
            fr0 <= r1 && fr1 >= r0 && fc0 <= c1 && fc1 >= c0
        });
        candidates.sort_unstable_by_key(|&i| {
            let (fr0, _, fc0, _) = self.spans[i as usize];
            (fr0.max(r0), fc0.max(c0), i)
        });
    }
}

fn bbox_of(points: impl Iterator<Item = (f64, f64)>) -> [f64; 4] {
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for (x, y) in points {
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    b
}

/// The HEC-RAS modification rule set applied (one per family of releases
/// whose exports render modifications identically).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasVersion {
    /// HEC-RAS 7.0, 7.0.1 and 7.0.2 (the default).
    V7_0_1,
    /// HEC-RAS 6.6.
    V6_6,
    /// HEC-RAS 6.7 (Beta 4 and Beta 5): the 6.6 rule, except that boundary
    /// elevations without a perimeter control point come from the stored
    /// profile, as under the 7.0.1 rule.
    V6_7,
}

/// HEC-RAS release labels accepted as `hecras_version`, and the rule each
/// selects. Matching ignores case and repeated blanks. Any other label is
/// refused: a release is added only after its exports are qualified.
pub const HECRAS_VERSIONS: [(&str, RasVersion); 8] = [
    ("6.6", RasVersion::V6_6),
    ("6.7", RasVersion::V6_7),
    ("6.7 Beta 4", RasVersion::V6_7),
    ("6.7 Beta 5", RasVersion::V6_7),
    ("7.0", RasVersion::V7_0_1),
    ("7.0.0", RasVersion::V7_0_1),
    ("7.0.1", RasVersion::V7_0_1),
    ("7.0.2", RasVersion::V7_0_1),
];

/// A generic 6.7 plan label does not identify either measured beta build.
pub(crate) fn measured_named_beta(label: Option<&str>) -> bool {
    let Some(label) = label else { return false };
    let mut parts = label.split_whitespace();
    parts.next() == Some("6.7")
        && parts
            .next()
            .is_some_and(|part| part.eq_ignore_ascii_case("Beta"))
        && matches!(parts.next(), Some("4" | "5"))
        && parts.next().is_none()
}

impl RasVersion {
    /// The rule's name, as advertised in `hecras_versions`.
    pub fn rule(self) -> &'static str {
        match self {
            RasVersion::V7_0_1 => "7.0.1",
            RasVersion::V6_6 => "6.6",
            RasVersion::V6_7 => "6.7",
        }
    }

    /// The rule for a request's `hecras_version` (omitted: 7.0.1).
    pub fn parse(v: Option<&str>) -> Result<Self, MapError> {
        let Some(label) = v else {
            return Ok(RasVersion::V7_0_1);
        };
        let key = label.split_whitespace().collect::<Vec<_>>().join(" ");
        HECRAS_VERSIONS
            .iter()
            .find(|(l, _)| l.eq_ignore_ascii_case(&key))
            .map(|(_, r)| *r)
            .ok_or_else(|| {
                let accepted: Vec<&str> = HECRAS_VERSIONS.iter().map(|(l, _)| *l).collect();
                MapError::Unsupported(format!(
                    "hecras_version {label:?} is not a qualified HEC-RAS release (accepted: {});                      use the RAS Mapper export",
                    accepted.join(", ")
                ))
            })
    }

    /// 6.6 and 6.7 draw no ground line whose Max Reach is not wider than one
    /// output-tile cell, and build named systems differently (refused).
    fn v6_ground_lines(self) -> bool {
        matches!(self, RasVersion::V6_6 | RasVersion::V6_7)
    }

    /// 6.6 samples the terrain for boundary elevations without a perimeter
    /// control point, even when a profile is stored (refused).
    fn samples_boundaries(self) -> bool {
        self == RasVersion::V6_6
    }
}

/// `{label: rule}` for every accepted `hecras_version` label.
pub fn hecras_versions_record() -> Value {
    Value::Object(
        HECRAS_VERSIONS
            .iter()
            .map(|(l, r)| (l.to_string(), Value::from(r.rule())))
            .collect(),
    )
}

/// Per-layer counts of changed pixels (HEC-RAS 7.0.1 rules).
pub fn apply(layers: &[Layer], grid: &Grid, values: &mut [f32]) -> Result<Value, MapError> {
    apply_version(layers, grid, values, RasVersion::V7_0_1)
}

/// Whether a ground-line template draws any cells (non-zero positive reach and
/// top width). Shared by profiler admission and default-profile preparation.
fn ground_line_draws(f: &GroundLine) -> bool {
    f.max_reach > 0.0 && f.top_width > 0.0
}

/// Whether a layer may take elevations from the unmodified terrain: a
/// polygon with boundary elevations and no stored profile, or a drawing ground
/// line without a profile in a layer without control points.
pub(crate) fn samples_terrain(layers: &[Layer]) -> bool {
    layers.iter().any(|l| match l {
        Layer::Polygon { features, .. } => features
            .iter()
            .any(|f| f.generate_boundary && !f.use_shape_z && f.profile.is_empty()),
        Layer::GroundLine {
            features,
            control_points,
            ..
        } => {
            control_points.is_empty()
                && features
                    .iter()
                    .any(|f| f.profile.is_empty() && ground_line_draws(f))
        }
        Layer::Ellipse { .. }
        | Layer::Rectangle { .. }
        | Layer::Triangle { .. }
        | Layer::Pier { .. }
        | Layer::Tree { .. }
        | Layer::EncroachmentPolygon { .. }
        | Layer::PreparedLevee { .. } => false,
    })
}

/// Whether a ground-line layer may take its profile from the unmodified
/// terrain (a drawing ground line without a profile in a layer without control
/// points): the part of [`samples_terrain`] the terrain profiler serves when
/// polygon boundaries are sampled explicitly.
pub(crate) fn samples_terrain_ground_lines(layers: &[Layer]) -> bool {
    layers.iter().any(|l| {
        matches!(l, Layer::GroundLine { features, control_points, .. }
            if control_points.is_empty()
                && features.iter().any(|f| f.profile.is_empty() && ground_line_draws(f)))
    })
}

/// Per-layer counts of changed pixels under `version`'s rules, without the
/// terrain sources: forms that sample the terrain are refused.
pub fn apply_version(
    layers: &[Layer],
    grid: &Grid,
    values: &mut [f32],
    version: RasVersion,
) -> Result<Value, MapError> {
    apply_version_with_samplers(
        layers,
        grid,
        values,
        version,
        ModificationScope::default(),
        None,
        None,
        None,
        None,
    )
}

/// [`apply_version`] with a working-memory budget for cached polygon TINs.
pub(crate) fn apply_version_with_budget(
    layers: &[Layer],
    grid: &Grid,
    values: &mut [f32],
    version: RasVersion,
    tin_budget: Option<u64>,
) -> Result<Value, MapError> {
    apply_version_with_samplers(
        layers,
        grid,
        values,
        version,
        ModificationScope::default(),
        None,
        None,
        None,
        tin_budget,
    )
}

/// [`apply_version`] with the unmodified terrain for the forms RAS Mapper
/// samples from it (boundary elevations without a stored profile or a
/// perimeter control point; ground lines without a profile in a layer
/// without control points).
pub(crate) fn apply_sampled(
    layers: &[Layer],
    grid: &Grid,
    values: &mut [f32],
    version: RasVersion,
    sampler: Option<&TerrainSampler>,
) -> Result<Value, MapError> {
    apply_version_with_samplers(
        layers,
        grid,
        values,
        version,
        ModificationScope::default(),
        None,
        None,
        sampler,
        sampler.map(|s| s.budget),
    )
}

pub(crate) type BoundarySampler<'a> =
    dyn FnMut(&[[f64; 2]], LengthUnits, u64) -> Result<(Profile, u64), MapError> + 'a;

pub(crate) type GroundLineSampler<'a> = dyn FnMut([[f64; 2]; 2]) -> Result<[f64; 2], MapError> + 'a;

#[derive(Clone, Copy, Default)]
pub(crate) struct ModificationScope {
    pub legacy_beta_named_ground: bool,
    pub native_affine_edges: bool,
}

#[cfg(test)]
pub(crate) fn apply_version_with_boundary(
    layers: &[Layer],
    grid: &Grid,
    values: &mut [f32],
    version: RasVersion,
    scope: ModificationScope,
    boundary_sampler: Option<&mut BoundarySampler<'_>>,
    ground_line_sampler: Option<&mut GroundLineSampler<'_>>,
) -> Result<Value, MapError> {
    apply_version_with_samplers(
        layers,
        grid,
        values,
        version,
        scope,
        boundary_sampler,
        ground_line_sampler,
        None,
        None,
    )
}

/// [`apply_version`] with optional boundary, short-profile, and native terrain
/// samplers for the forms RAS Mapper samples from the unmodified terrain.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_version_with_samplers(
    layers: &[Layer],
    grid: &Grid,
    values: &mut [f32],
    version: RasVersion,
    scope: ModificationScope,
    mut boundary_sampler: Option<&mut BoundarySampler<'_>>,
    mut ground_line_sampler: Option<&mut GroundLineSampler<'_>>,
    terrain_sampler: Option<&TerrainSampler>,
    tin_budget: Option<u64>,
) -> Result<Value, MapError> {
    validate_with_short_ground_profiles(layers, ground_line_sampler.is_some())?;
    for layer in layers {
        if let Layer::PreparedLevee { release, .. } = layer
            && (!matches!(release.as_str(), "6.6" | "7.0.1") || release != version.rule())
        {
            return Err(invalid(
                "prepared levee TIN release must match the requested HEC-RAS release",
            ));
        }
    }
    // Default ground-line profiles: the terrain at the end vertices, sampled
    // from the unmodified terrain before any modification is drawn.
    let mut owned: Vec<Option<Vec<GroundLine>>> = vec![None; layers.len()];
    // Per layer and feature: RAS Mapper's default profile ends, when sampled.
    let mut default_ends: Vec<Vec<Option<[f32; 2]>>> = vec![Vec::new(); layers.len()];
    for (li, l) in layers.iter().enumerate() {
        let Layer::GroundLine {
            features,
            control_points,
            name,
            length_units,
            ..
        } = l
        else {
            continue;
        };
        if !control_points.is_empty() || features.iter().all(|f| !f.profile.is_empty()) {
            continue;
        }
        // A template that draws nothing needs no profile.
        if !features
            .iter()
            .any(|f| f.profile.is_empty() && ground_line_draws(f))
        {
            continue;
        }
        // Under HEC-RAS 7.0.1 with the native terrain sampler, sample the
        // unmodified terrain (sources + stitch TIN) at the end vertices without
        // densifying the profile. Under 6.6 (or when only the single-source
        // short-profile sampler is supplied), defer to `ground_line_sampler`.
        if version == RasVersion::V7_0_1
            && let Some(sampler) = terrain_sampler
        {
            let mut ends = vec![None; features.len()];
            for (fi, f) in features.iter().enumerate() {
                if !(f.profile.is_empty() && ground_line_draws(f)) {
                    continue;
                }
                let (a, b) = (f.points[0], f.points[f.points.len() - 1]);
                let (Some(z0), Some(z1)) = (sampler.point(a[0], a[1]), sampler.point(b[0], b[1]))
                else {
                    return Err(MapError::Unsupported(format!(
                        "ground line layer {name:?}: a ground line without a profile ends on no-data terrain"
                    )));
                };
                ends[fi] = Some([z0, z1]);
            }
            default_ends[li] = ends;
            continue;
        }
        if ground_line_sampler.is_some()
            && *length_units == LengthUnits::Feet
            && matches!(version, RasVersion::V6_6 | RasVersion::V7_0_1)
        {
            continue;
        }
        if version != RasVersion::V7_0_1 {
            return Err(MapError::Unsupported(format!(
                "ground line layer {name:?}: ground lines without a profile are qualified for the 7.0.1 rule only (not HEC-RAS {})",
                version.rule()
            )));
        }
        return Err(MapError::Unsupported(format!(
            "ground line layer {name:?}: ground lines without a profile take the terrain at their ends; that needs the terrain sources"
        )));
    }
    // Consecutive repeated vertices: RAS Mapper draws the line as if each run
    // were one vertex (corpus L, 7.0.1 exports).
    for (li, l) in layers.iter().enumerate() {
        let Layer::GroundLine { features, .. } = l else {
            continue;
        };
        let repeated = |f: &GroundLine| f.points.windows(2).any(|w| w[0] == w[1]);
        if !features.iter().any(repeated) {
            continue;
        }
        let fs = owned[li].get_or_insert_with(|| features.clone());
        for f in fs.iter_mut() {
            f.points.dedup();
        }
    }
    let v6_lines = version.v6_ground_lines();
    // Only the named ribbon inherits the 6.6 transition. Beta polygons
    // and unnamed ground lines retain the 6.7 rules.
    let named_version = if version == RasVersion::V6_7 && scope.legacy_beta_named_ground {
        RasVersion::V6_6
    } else {
        version
    };
    if v6_lines {
        for layer in layers {
            let Layer::GroundLine {
                features,
                control_points,
                name,
                subtype,
                length_units,
                ..
            } = layer
            else {
                continue;
            };
            if features.iter().any(|f| !f.system_name.trim().is_empty())
                && !(named_version == RasVersion::V6_6
                    && grid.cell_size == 4.0
                    && legacy_named_levee(features, *subtype, *length_units, control_points))
            {
                return Err(MapError::Unsupported(format!(
                    "ground line layer {name:?}: named ground lines under HEC-RAS {} are not qualified (its system path differs)",
                    version.rule()
                )));
            }
            if version == RasVersion::V6_7
                && control_points.is_empty()
                && features.iter().any(|feature| feature.profile.len() == 1)
            {
                return Err(MapError::Unsupported(format!(
                    "ground line layer {name:?}: one stored profile station under HEC-RAS 6.7 is not qualified"
                )));
            }
        }
    }
    let tiles = Tiles::new(grid);
    // Ascending Priority (stable), applied in reverse: Priority 0 is applied
    // last and wins.
    let mut order: Vec<usize> = (0..layers.len()).collect();
    order.sort_by_key(|&i| layers[i].priority());
    order.reverse();
    let mut report = Vec::new();
    let width = grid.width;
    let mut buf = vec![f32::NAN; TILE * TILE];
    for &li in &order {
        let layer = &layers[li];
        let mut changed = 0_u64;
        let mut skipped = 0_u64;
        let forbid_void = matches!(
            layer,
            Layer::EncroachmentPolygon { .. } | Layer::PreparedLevee { .. }
        );
        let mut covered_void = false;
        let mut set = |r: usize, c: usize, s: f32, et: ElevationType| {
            let i = r * width + c;
            if forbid_void && values[i] == NODATA {
                covered_void = true;
                return;
            }
            let v = combine(values[i], s, et);
            if v.to_bits() != values[i].to_bits() {
                changed += 1;
                values[i] = v;
            }
        };
        match layer {
            Layer::GroundLine {
                subtype,
                features,
                length_units,
                control_points,
                ..
            } => {
                let features: &[GroundLine] = owned[li].as_deref().unwrap_or(features);
                let (system_of, systems) = ground_line_systems(features);
                for (fi, f) in features.iter().enumerate() {
                    let tin = match system_of[fi] {
                        None if !draws_unnamed_ground_line(f) => continue,
                        None => {
                            let sampled_ends = if let Some(Some(ends)) = default_ends[li].get(fi) {
                                SampledEnds::Default(*ends)
                            } else if control_points.is_empty() && f.profile.is_empty() {
                                let sample = ground_line_sampler
                                    .as_mut()
                                    .expect("sampled profile was validated");
                                SampledEnds::Short(sample([
                                    f.points[0],
                                    f.points[f.points.len() - 1],
                                ])?)
                            } else {
                                SampledEnds::Stored
                            };
                            ground_line_tin(
                                f,
                                *subtype,
                                *length_units,
                                control_points,
                                sampled_ends,
                            )
                        }
                        // A system is drawn once, in the place of its
                        // highest feature ID, with that feature's type.
                        Some(s) if systems[s].iter().max() == Some(&fi) => system_tin(
                            features,
                            &systems[s],
                            *subtype,
                            *length_units,
                            control_points,
                            named_version,
                        )?,
                        Some(_) => continue,
                    };
                    let Some(tin) = tin else {
                        skipped += 1;
                        continue;
                    };
                    let b = bbox_of(tin.points.iter().map(|p| (p[0], p[1])));
                    let reach = match system_of[fi] {
                        None => f.max_reach as f32,
                        Some(s) => systems[s]
                            .iter()
                            .map(|&k| features[k].max_reach as f32)
                            .fold(f32::NAN, f32::max),
                    };
                    for (l, m, tg, rows, cols) in tiles.over(b) {
                        // HEC-RAS 6.6 and 6.7 do not draw ground lines whose
                        // Max Reach is not wider than one cell of the tile.
                        if v6_lines && reach as f64 / tg.cs <= 1.0 {
                            continue;
                        }
                        buf.fill(f32::NAN);
                        export_tin::rasterize(&tin, &tg, &mut buf);
                        for i in 0..rows {
                            for j in 0..cols {
                                let z = buf[i * TILE + j];
                                if !z.is_nan() {
                                    set(l * TILE + i, m * TILE + j, z, f.elevation_type);
                                }
                            }
                        }
                    }
                }
            }
            Layer::Polygon {
                features,
                control_points,
                length_units,
                name,
                ..
            } => {
                // Each feature's TIN, built when a tile first draws it (as RAS
                // Mapper computes a polygon's cache only for the tiles that
                // query it); constant polygons need none.
                let needs: Vec<bool> = features
                    .iter()
                    .map(|f| polygon_needs_tin(f, control_points))
                    .collect();
                let mut tins: Vec<Option<Option<CleanTin>>> =
                    (0..features.len()).map(|_| None).collect();
                // One control-point quadtree per layer, built on first use.
                let cp_tree = std::cell::OnceCell::new();
                let boxes: Vec<[f64; 4]> = features
                    .iter()
                    .map(|f| bbox_of(f.rings.iter().flatten().map(|p| (p[0], p[1]))))
                    .collect();
                // RAS Mapper draws each output tile's polygons in the order
                // its spatial index returns them for the tile's extent.
                let bins = PolygonBins::new(&boxes);
                // Release refusals hold for every feature, drawn or not.
                for (fi, f) in features.iter().enumerate() {
                    if needs[fi] {
                        polygon_release_check(
                            f,
                            control_points,
                            &cp_tree,
                            name,
                            version.samples_boundaries(),
                            boundary_sampler.is_some(),
                            terrain_sampler.is_some(),
                            version == RasVersion::V7_0_1,
                        )?;
                    }
                }
                // The output tiles each feature overlaps. Features off the
                // output grid are never indexed, and the sweep below keeps
                // only the features of the current tile row.
                let spans: Vec<Option<(usize, usize, usize, usize)>> =
                    boxes.iter().map(|b| tiles.span(*b)).collect();
                let span = |i: u32| spans[i as usize].expect("indexed features overlap");
                let mut by_row: Vec<u32> = (0..features.len() as u32)
                    .filter(|&i| spans[i as usize].is_some())
                    .collect();
                by_row.sort_by_key(|&i| span(i).0);
                let mut next = 0;
                let mut active: Vec<u32> = Vec::new();
                let mut col_active: Vec<u32> = Vec::new();
                let mut candidates: Vec<u32> = Vec::new();
                // Bytes of the cached TINs, charged against each new build.
                let mut retained = 0_u64;
                for l in 0..tiles.ty {
                    while next < by_row.len() && span(by_row[next]).0 <= l {
                        active.push(by_row[next]);
                        next += 1;
                    }
                    active.retain(|&i| span(i).1 >= l);
                    active.sort_unstable_by_key(|&i| span(i).2);
                    let mut col_next = 0;
                    col_active.clear();
                    for m in 0..tiles.tx {
                        let tg = tiles.lattice.tile_grid(l, m);
                        let rows = TILE.min(tiles.height - l * TILE);
                        let cols = TILE.min(tiles.width - m * TILE);
                        while col_next < active.len() && span(active[col_next]).2 <= m {
                            col_active.push(active[col_next]);
                            col_next += 1;
                        }
                        col_active.retain(|&i| span(i).3 >= m);
                        candidates.clear();
                        candidates.extend_from_slice(&col_active);
                        bins.order(&tg, &mut candidates);
                        for &fi in &candidates {
                            let fi = fi as usize;
                            let (f, b) = (&features[fi], boxes[fi]);
                            if needs[fi] && tins[fi].is_none() {
                                let tin = polygon_tin(
                                    f,
                                    control_points,
                                    cp_tree.get_or_init(|| control_point_tree(control_points)),
                                    *length_units,
                                    name,
                                    version.samples_boundaries(),
                                    &mut boundary_sampler,
                                    terrain_sampler,
                                    version == RasVersion::V7_0_1,
                                    retained,
                                    tin_budget,
                                )?;
                                match &tin {
                                    None => skipped += 1,
                                    Some(t) => {
                                        let next_retained = retained.saturating_add(tin_bytes(t));
                                        if let Some(budget) = tin_budget
                                            && next_retained > budget
                                        {
                                            return Err(MapError::Budget(
                                                export_tin::PERIMETER_POINT_BUDGET.into(),
                                            ));
                                        }
                                        retained = next_retained;
                                    }
                                }
                                tins[fi] = Some(tin);
                            }
                            match &tins[fi] {
                                Some(None) => {}
                                Some(Some(tin)) => {
                                    buf.fill(f32::NAN);
                                    export_tin::rasterize(tin, &tg, &mut buf);
                                    // RAS Mapper combines over the cells
                                    // holding the polygon's extent.
                                    let cell = |v: f64, lo: f64| ((v - lo) / tg.cs).floor() as i64;
                                    let (c0, c1) = (cell(b[0], tg.min_x), cell(b[2], tg.min_x));
                                    let (r0, r1) = (
                                        ((tg.max_y - b[3]) / tg.cs).floor() as i64,
                                        ((tg.max_y - b[1]) / tg.cs).floor() as i64,
                                    );
                                    for i in 0..rows {
                                        for j in 0..cols {
                                            let (ii, jj) = (i as i64, j as i64);
                                            if ii < r0 || ii > r1 || jj < c0 || jj > c1 {
                                                continue;
                                            }
                                            let z = buf[i * TILE + j];
                                            if !z.is_nan() {
                                                set(
                                                    l * TILE + i,
                                                    m * TILE + j,
                                                    z,
                                                    f.elevation_type,
                                                );
                                            }
                                        }
                                    }
                                }
                                None => {
                                    let Some(w) = window(grid, b) else { continue };
                                    let (gr0, gc0) = (l * TILE, m * TILE);
                                    for r in w.r0.max(gr0)..w.r1.min(gr0 + rows) {
                                        for c in w.c0.max(gc0)..w.c1.min(gc0 + cols) {
                                            let (x, y) = centre(grid, r, c);
                                            if point_in_rings(&f.rings, x, y, true) {
                                                set(r, c, f.elevation as f32, f.elevation_type);
                                            }
                                        }
                                    }
                                }
                            }
                            // Release a TIN after the last tile it overlaps.
                            let (_, l1, _, m1) = span(fi as u32);
                            if (l, m) == (l1, m1)
                                && let Some(Some(tin)) = tins[fi].replace(None)
                            {
                                retained = retained.saturating_sub(tin_bytes(&tin));
                            }
                        }
                    }
                }
            }
            Layer::Ellipse { features, .. } => {
                for f in features {
                    let a = f.rotation.to_radians();
                    let (ca, sa) = (a.cos().abs(), a.sin().abs());
                    let ex = (f.radius_x * ca).hypot(f.radius_y * sa) + grid.cell_size;
                    let ey = (f.radius_x * sa).hypot(f.radius_y * ca) + grid.cell_size;
                    let b = [
                        f.center[0] - ex,
                        f.center[1] - ey,
                        f.center[0] + ex,
                        f.center[1] + ey,
                    ];
                    for (l, m, tg, rows, cols) in tiles.over(b) {
                        for i in 0..rows {
                            let y = tg.ccy(i as i64);
                            if y < b[1] || y > b[3] {
                                continue;
                            }
                            for j in 0..cols {
                                let x = tg.ccx(j as i64);
                                if x >= b[0] && x <= b[2] && ellipse_contains(f, x, y) {
                                    set(
                                        l * TILE + i,
                                        m * TILE + j,
                                        f.elevation as f32,
                                        f.elevation_type,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Layer::Pier { features, name, .. } => {
                for f in features {
                    f.draw(grid, &tiles, name, scope.native_affine_edges, |r, c| {
                        set(r, c, f.elevation as f32, f.elevation_type);
                    })?;
                }
            }
            Layer::Rectangle { features, name, .. } => {
                for f in features {
                    let paint = |r, c| set(r, c, f.elevation as f32, f.elevation_type);
                    if scope.native_affine_edges {
                        Pier::draw_rectangle(f, grid, &tiles, name, paint)?;
                    } else {
                        f.footprint(name)?.draw(&tiles, name, paint)?;
                    }
                }
            }
            Layer::Triangle { features, name, .. } => {
                for f in features {
                    let paint = |r, c| set(r, c, f.elevation as f32, f.elevation_type);
                    if scope.native_affine_edges {
                        f.draw_native(grid, &tiles, name, paint)?;
                    } else {
                        f.footprint(name)?.draw(&tiles, name, paint)?;
                    }
                }
            }
            Layer::Tree { features, name, .. } => {
                for feature in features {
                    feature.draw(
                        grid,
                        &tiles,
                        name,
                        scope.native_affine_edges,
                        |r, c, elevation| set(r, c, elevation, feature.elevation_type),
                    )?;
                }
            }
            Layer::EncroachmentPolygon { features, .. } | Layer::PreparedLevee { features, .. } => {
                let tin = &features[0];
                let bounds = bbox_of(tin.points.iter().map(|p| (p[0], p[1])));
                for (l, m, tile, rows, cols) in tiles.over(bounds) {
                    buf.fill(f32::NAN);
                    export_tin::rasterize_triangles(
                        tin.triangles
                            .iter()
                            .map(|indices| indices.map(|i| tin.points[i as usize])),
                        &tile,
                        |i, z| buf[i] = z,
                    );
                    for r in 0..rows {
                        for c in 0..cols {
                            let z = buf[r * TILE + c];
                            if z.is_finite() {
                                set(l * TILE + r, m * TILE + c, z, ElevationType::SetIfHigher);
                            }
                        }
                    }
                }
            }
        }
        if covered_void {
            let kind = if matches!(layer, Layer::PreparedLevee { .. }) {
                "prepared levee"
            } else {
                "encroachment"
            };
            return Err(MapError::Unsupported(format!(
                "{kind} layer {:?}: a cached triangle covers a terrain void",
                layer.name()
            )));
        }
        let mut rec =
            json!({"name": layer.name(), "priority": layer.priority(), "changed_pixels": changed});
        if skipped > 0 {
            rec["skipped_features"] = json!(skipped);
        }
        report.push(rec);
    }
    Ok(Value::Array(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_polygon_contains_pixel_centers_on_its_edges() {
        let rings = [vec![[0.0, 0.0], [6.0, 0.0], [6.0, 6.0]]];
        for [x, y] in [[6.0, 3.0], [3.0, 0.0], [3.0, 3.0]] {
            assert!(point_in_rings(&rings, x, y, true));
        }
        assert!(!point_in_rings(&rings, 0.0, 3.0, true));
    }

    #[test]
    fn strict_polygon_controls_exclude_both_edges_and_closed_vertices() {
        let rings = [vec![
            [0.0, 0.0],
            [8.0, 0.0],
            [8.0, 8.0],
            [0.0, 8.0],
            [0.0, 0.0],
        ]];
        for [x, y] in [[0.0, 4.0], [8.0, 4.0], [4.0, 0.0], [4.0, 8.0], [0.0, 0.0]] {
            assert!(!point_in_rings(&rings, x, y, false));
            assert!(point_in_rings(&rings, x, y, true));
        }
        assert!(point_in_rings(&rings, 4.0, 4.0, false));
    }

    #[test]
    fn prepared_levee_public_apply_requires_the_right_release_before_writing() {
        let layer = Layer::PreparedLevee {
            name: "levee".into(),
            priority: 0,
            release: "6.6".into(),
            features: vec![EncroachmentTin {
                points: vec![[10.0, 10.0, 5.0], [90.0, 10.0, 5.0], [10.0, 90.0, 5.0]],
                triangles: vec![[0, 1, 2]],
            }],
        };
        let g = grid();
        let mut values = vec![0.0; g.width * g.height];
        let err = apply(std::slice::from_ref(&layer), &g, &mut values).unwrap_err();
        assert!(err.to_string().contains("TIN release must match"));
        assert!(values.iter().all(|&v| v == 0.0));
        apply_version(&[layer], &g, &mut values, RasVersion::V6_6).unwrap();
        assert!(values.contains(&5.0));
    }

    #[test]
    fn nondrawing_unnamed_ground_line_skips_the_endpoint_sampler() {
        let mut feature = levee(vec![[10.0, 50.0], [90.0, 50.0]], Vec::new());
        feature.max_reach = f64::NAN;
        let mut sampler = |_| Err(invalid("the sampler should not be called"));
        let g = grid();
        let mut values = vec![0.0; g.width * g.height];
        apply_version_with_boundary(
            &[gl_layer(GroundLineSubtype::Levee, vec![feature])],
            &g,
            &mut values,
            RasVersion::V7_0_1,
            ModificationScope::default(),
            None,
            Some(&mut sampler),
        )
        .unwrap();
        assert!(values.iter().all(|&v| v == 0.0));
    }

    fn grid() -> Grid {
        Grid {
            origin_x: 0.0,
            origin_y: 100.0,
            cell_size: 1.0,
            width: 100,
            height: 100,
        }
    }

    fn levee(points: Vec<[f64; 2]>, profile: Vec<[f64; 2]>) -> GroundLine {
        GroundLine {
            elevation_type: ElevationType::SetIfHigher,
            top_width: 10.0,
            left_slope: 2.0,
            right_slope: 4.0,
            max_reach: 40.0,
            points,
            profile,
            system_name: String::new(),
            transition_percent: 0.0,
            elev_pt_tolerance: 0.0,
        }
    }

    fn gl_layer(subtype: GroundLineSubtype, features: Vec<GroundLine>) -> Layer {
        gl_layer_cp(subtype, features, Vec::new())
    }

    fn gl_layer_cp(
        subtype: GroundLineSubtype,
        features: Vec<GroundLine>,
        control_points: Vec<ControlPoint>,
    ) -> Layer {
        Layer::GroundLine {
            name: "l".into(),
            priority: 0,
            subtype,
            length_units: LengthUnits::Feet,
            features,
            control_points,
        }
    }

    fn poly(ring: Vec<[f64; 2]>, et: ElevationType, elevation: f64) -> Polygon {
        Polygon {
            elevation_type: et,
            elevation,
            rings: vec![ring],
            generate_boundary: false,
            use_shape_z: false,
            profile: Vec::new(),
            vertex_z: Vec::new(),
            elev_pt_tolerance: 20.0,
        }
    }

    fn poly_layer(features: Vec<Polygon>, control_points: Vec<ControlPoint>) -> Layer {
        Layer::Polygon {
            name: "p".into(),
            priority: 0,
            features,
            control_points,
            length_units: LengthUnits::Feet,
        }
    }

    fn cp(x: f64, y: f64, elevation: f64) -> ControlPoint {
        ControlPoint { x, y, elevation }
    }

    #[test]
    fn invalid_polygon_inputs_are_rejected_before_writes() {
        let polygon = poly(
            vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]],
            ElevationType::SetValue,
            10.0,
        );
        let valid = poly_layer(vec![polygon.clone()], Vec::new());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut cases = vec![
                poly_layer(vec![polygon.clone()], vec![cp(bad, 50.0, 1.0)]),
                poly_layer(vec![polygon.clone()], vec![cp(50.0, bad, 1.0)]),
            ];
            if !bad.is_nan() {
                cases.push(poly_layer(vec![polygon.clone()], vec![cp(50.0, 50.0, bad)]));
            }
            for component in 0..2 {
                let mut p = polygon.clone();
                p.generate_boundary = true;
                p.profile = vec![[0.0, 1.0], [240.0, 1.0]];
                p.profile[0][component] = bad;
                cases.push(poly_layer(vec![p], Vec::new()));
            }
            for layer in cases {
                let mut values = vec![3.0; 100 * 100];
                assert!(apply(&[valid.clone(), layer], &grid(), &mut values).is_err());
                assert!(values.iter().all(|v| *v == 3.0));
            }
        }
        let mut expected = vec![3.0; 100 * 100];
        apply(&[valid], &grid(), &mut expected).unwrap();
        let mut actual = vec![3.0; 100 * 100];
        apply(
            &[poly_layer(vec![polygon], vec![cp(50.0, 50.0, f64::NAN)])],
            &grid(),
            &mut actual,
        )
        .unwrap();
        assert_eq!(actual, expected, "NaN control elevation remains ignored");
    }

    #[test]
    fn shape_z_polygon_uses_vertex_elevations_with_boundary_generation_off() {
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut f = poly(ring, ElevationType::SetValue, 1.0);
        f.use_shape_z = true;
        // Plane z = 0.5 x + 0.25 y. The stored profile is immaterial here.
        f.vertex_z = vec![15.0, 45.0, 60.0, 30.0, 15.0];
        f.profile = vec![[0.0, 13.0], [240.0, 13.0]];
        for version in [RasVersion::V6_6, RasVersion::V7_0_1] {
            let mut v = vec![3.0_f32; 100 * 100];
            let layer = poly_layer(vec![f.clone()], Vec::new());
            apply_version(&[layer], &grid(), &mut v, version).unwrap();
            // Pixel center at x=40.5, y=49.5.
            assert_eq!(v[50 * 100 + 40], 32.625);
            assert_eq!(v[0], 3.0);
        }
    }

    #[test]
    fn shape_z_endpoint_rounding_retains_the_native_perimeter_length_refusal() {
        // Both HEC-RAS 6.6 and 7.0.1 reject this generated profile: the
        // 400000.02 ft perimeter rounds to 400000.03125 in the Float32 profile.
        let mut polygon = poly(
            vec![
                [0.0, 0.0],
                [100000.01, 0.0],
                [100000.01, 100000.0],
                [0.0, 100000.0],
                [0.0, 0.0],
            ],
            ElevationType::SetValue,
            10.0,
        );
        polygon.use_shape_z = true;
        polygon.vertex_z = vec![10.0, 11.0, 12.0, 11.0, 10.0];
        let layer = poly_layer(vec![polygon], Vec::new());
        for version in [RasVersion::V6_6, RasVersion::V7_0_1] {
            let mut output = vec![3.0_f32; 100 * 100];
            let error = apply_version(std::slice::from_ref(&layer), &grid(), &mut output, version)
                .unwrap_err();
            assert!(
                matches!(error, MapError::Unsupported(message) if message.contains("profile longer"))
            );
            assert!(output.iter().all(|&z| z == 3.0));
        }
    }

    #[test]
    fn malformed_shape_z_polygon_is_rejected_before_writes() {
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        // A valid constant polygon comes first in the same layer: nothing may
        // be written before malformed vertex elevations are refused.
        let ok = poly(
            vec![[5.0, 5.0], [15.0, 5.0], [15.0, 15.0], [5.0, 15.0]],
            ElevationType::SetValue,
            7.0,
        );
        let mut f = poly(ring, ElevationType::SetValue, 10.0);
        f.use_shape_z = true;
        for z in [
            vec![1.0, 2.0, 3.0, 4.0],
            vec![1.0, f64::NAN, 3.0, 4.0, 1.0],
            vec![1.0, f32::MAX as f64 * 2.0, 3.0, 4.0, 1.0],
            vec![1.0, 2.0, 3.0, 4.0, 8.0],
        ] {
            f.vertex_z = z;
            let mut v = vec![0.0_f32; 100 * 100];
            let layer = poly_layer(vec![ok.clone(), f.clone()], Vec::new());
            let err = apply(&[layer], &grid(), &mut v).unwrap_err();
            assert!(matches!(err, MapError::Invalid(_)), "{err:?}");
            assert!(v.iter().all(|z| *z == 0.0), "validation before writes");
        }
    }

    #[test]
    fn multi_part_polygons_are_refused_before_any_write() {
        // HEC-RAS 6.6 and 7.0.1 exports fill holes (any winding) and draw
        // triangulation artefacts for other multi-part layouts: refused.
        let sq = |c: f64, h: f64| {
            vec![
                [c - h, c - h],
                [c + h, c - h],
                [c + h, c + h],
                [c - h, c + h],
            ]
        };
        let rev = |mut r: Vec<[f64; 2]>| {
            r.reverse();
            r
        };
        let ok = poly(sq(10.0, 5.0), ElevationType::SetValue, 7.0);
        let layouts = [
            vec![sq(50.0, 30.0), rev(sq(50.0, 10.0))],
            vec![sq(50.0, 30.0), sq(50.0, 10.0)],
            vec![rev(sq(50.0, 30.0)), sq(50.0, 10.0)],
            vec![rev(sq(50.0, 30.0)), rev(sq(50.0, 10.0))],
            vec![rev(sq(50.0, 10.0)), sq(50.0, 30.0)],
            vec![sq(30.0, 5.0), sq(70.0, 5.0)],
        ];
        for rings in layouts {
            let mut f = poly(Vec::new(), ElevationType::SetValue, 10.0);
            f.rings = rings;
            let layers = [poly_layer(vec![ok.clone(), f], Vec::new())];
            assert!(matches!(validate(&layers), Err(MapError::Unsupported(_))));
            for version in [RasVersion::V7_0_1, RasVersion::V6_6] {
                let mut v = vec![0.0_f32; 100 * 100];
                let err = apply_version(&layers, &grid(), &mut v, version).unwrap_err();
                assert!(matches!(err, MapError::Unsupported(_)), "{err:?}");
                assert!(
                    v.iter().all(|z| *z == 0.0),
                    "nothing written before refusing"
                );
            }
        }
        // One ring is accepted.
        let layers = [poly_layer(vec![ok], Vec::new())];
        assert!(validate(&layers).is_ok());
    }

    #[test]
    fn straight_levee_matches_closed_form() {
        let f = levee(
            vec![[10.0, 50.0], [90.0, 50.0]],
            vec![[0.0, 20.0], [80.0, 28.0]],
        );
        let g = grid();
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[gl_layer(GroundLineSubtype::Levee, vec![f])], &g, &mut v).unwrap();
        for r in 0..100 {
            for c in 0..100 {
                let (x, y) = centre(&g, r, c);
                let o = y - 50.0;
                let inside = (10.0..=90.0).contains(&x) && o.abs() <= 20.0;
                let slope = if o > 0.0 { 2.0 } else { 4.0 };
                let s = 20.0 + (x - 10.0) * 0.1 - (o.abs() - 5.0).max(0.0) / slope;
                let want = if inside { quantize(s.max(0.0)) } else { 0.0 };
                let got = v[r * 100 + c];
                assert!(
                    (got - want).abs() <= 1.0 / 32.0,
                    "r{r} c{c}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn channel_toes_are_above_the_centre() {
        let mut f = levee(
            vec![[10.0, 50.0], [90.0, 50.0]],
            vec![[0.0, 0.0], [80.0, 0.0]],
        );
        f.elevation_type = ElevationType::SetIfLower;
        let tin = ground_line_tin(
            &f,
            GroundLineSubtype::Channel,
            LengthUnits::Feet,
            &[],
            SampledEnds::Stored,
        )
        .unwrap();
        // Left toe: 15 / 2 above; right toe: 15 / 4 above; centre and ridges 0.
        let zs: Vec<f64> = tin.points.iter().map(|p| p[2]).collect();
        assert!(zs.contains(&7.5) && zs.contains(&3.75));
        assert!(zs.iter().all(|z| [0.0, 7.5, 3.75].contains(z)));
    }

    #[test]
    fn profile_densification_keeps_the_running_start_bug() {
        let line: Vec<Pm> = [[0.0, 0.0], [50.0, 0.0], [300.0, 0.0]]
            .iter()
            .map(|p| Pm::xy(p[0], p[1]))
            .collect();
        let p = levee_profile(&[[5.0, 1.0], [305.0, 4.0]], &line, 300.0, 100.0, None);
        // Shifted by -5, clamped to 300 (first value per station wins); the
        // 250 ft segment adds 100 and 200 from a start of 0, not 50.
        let st: Vec<f32> = p.iter().map(|q| q.0).collect();
        assert_eq!(st, vec![0.0, 100.0, 200.0, 300.0]);
        assert_eq!(p[1].1, 2.0);
    }

    #[test]
    fn sharp_outer_bend_gets_an_arc_and_inner_loops_are_trimmed() {
        // 90 degree left turn: the right (outer) side gets arc points, the
        // left (inner) side one miter point.
        let s: Vec<Pm> = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0]]
            .iter()
            .map(|p| Pm::xy(p[0], p[1]))
            .collect();
        let (l, r) = simple_offset(&s, 20.0);
        assert_eq!(l.len(), 3);
        assert_eq!((l[1].x, l[1].y), (90.0, 10.0));
        assert_eq!(l[1].m, 100.0);
        assert!(r.len() > 4, "{r:?}");
        for p in &r[1..r.len() - 1] {
            assert!(((p.x - 100.0).hypot(p.y) - 10.0).abs() < 1e-9);
            assert_eq!(p.m, 100.0);
        }
        // A short inner segment makes the inner offsets miss each other: the
        // arc loop is trimmed away again.
        let s: Vec<Pm> = [[0.0, 0.0], [100.0, 0.0], [100.0, 2.0], [0.0, 2.0]]
            .iter()
            .map(|p| Pm::xy(p[0], p[1]))
            .collect();
        let (l, _) = simple_offset(&s, 20.0);
        for a in 0..l.len() - 1 {
            for b in a + 2..l.len() - 1 {
                let hit = intersect(l[a], l[a + 1], l[b], l[b + 1]);
                assert!(
                    hit.is_none_or(|h| h.3 == 0.0 || h.3 == 1.0),
                    "segments {a} and {b} cross: {l:?}"
                );
            }
        }
    }

    #[test]
    fn last_triangle_wins_within_a_feature() {
        // A U-turn levee overlapping itself: the later leg's (lower) surface
        // replaces the earlier one where they overlap, no max.
        let f = GroundLine {
            elevation_type: ElevationType::SetIfHigher,
            top_width: 4.0,
            left_slope: 1.0,
            right_slope: 1.0,
            max_reach: 20.0,
            points: vec![[10.0, 50.0], [80.0, 50.0], [80.0, 56.0], [10.0, 56.0]],
            profile: vec![[0.0, 30.0], [76.0, 30.0], [146.0, 10.0]],
            system_name: String::new(),
            transition_percent: 0.0,
            elev_pt_tolerance: 0.0,
        };
        let g = grid();
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[gl_layer(GroundLineSubtype::Levee, vec![f])], &g, &mut v).unwrap();
        // Pixel (20.5, 53.5): between the legs; the second leg (z ~ 12.9 at
        // station 135.5 - its ridge) is drawn after the first (z = 30 ridge).
        let at = v[(100 - 54) * 100 + 20];
        assert!(at < 20.0, "{at}");
    }

    fn boxed(x0: f64, y0: f64, x1: f64, y1: f64, z: f64) -> Polygon {
        let ring = vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
        poly(ring, ElevationType::SetValue, z)
    }

    #[test]
    fn polygons_follow_the_spatial_index_from_the_top_row() {
        // 64 polygons: two bins, one above the other (union 40 x 80). A (ID
        // 10) lies in the bottom bin only, B (ID 50) in both; C (ID 20) in
        // the top bin only, D (ID 40) in both. The top bin is visited first,
        // so A is drawn after B and D after C (HEC-RAS 7.0.1 exports).
        let named = [
            (10, (2.0, 20.0, 15.0, 45.0, 1.0)),
            (50, (8.0, 30.0, 20.0, 70.0, 2.0)),
            (20, (22.0, 55.0, 33.0, 80.0, 3.0)),
            (40, (28.0, 40.0, 38.0, 65.0, 4.0)),
        ];
        let mut fs = Vec::new();
        let mut k = 0.0;
        for i in 0..64 {
            let f = if let Some((_, b)) = named.iter().find(|n| n.0 == i) {
                boxed(b.0, b.1, b.2, b.3, b.4)
            } else if i == 0 {
                boxed(0.0, 10.0, 0.4, 10.4, 9.0)
            } else if i == 63 {
                boxed(39.6, 89.6, 40.0, 90.0, 9.0)
            } else {
                k += 1.2;
                boxed(38.6, 11.0 + k, 39.2, 11.6 + k, 9.0)
            };
            fs.push(f);
        }
        let g = grid();
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[poly_layer(fs, Vec::new())], &g, &mut v).unwrap();
        let at = |x: usize, y: usize| v[(100 - 1 - y) * 100 + x];
        assert_eq!(at(11, 40), 1.0, "A over B");
        assert_eq!(at(30, 60), 4.0, "D over C");
        assert_eq!(at(16, 60), 2.0);
    }

    #[test]
    fn repeated_vertices_are_dropped() {
        // Corpus L's culvert channels repeat vertices at profile stations;
        // RAS Mapper draws them as the line without the repeats.
        let line = |points: Vec<[f64; 2]>| GroundLine {
            elevation_type: ElevationType::SetValue,
            top_width: 4.0,
            left_slope: 1.0,
            right_slope: 1.0,
            max_reach: 12.0,
            points,
            profile: vec![[0.0, 5.0], [30.0, 8.0], [60.0, 6.0]],
            system_name: String::new(),
            transition_percent: 0.0,
            elev_pt_tolerance: 0.0,
        };
        let g = grid();
        let draw = |f: GroundLine| {
            let mut v = vec![0.0_f32; 100 * 100];
            apply(&[gl_layer(GroundLineSubtype::Levee, vec![f])], &g, &mut v).unwrap();
            v
        };
        let plain = draw(line(vec![[20.0, 50.0], [50.0, 50.0], [50.0, 80.0]]));
        let repeated = draw(line(vec![
            [20.0, 50.0],
            [50.0, 50.0],
            [50.0, 50.0],
            [50.0, 80.0],
            [50.0, 80.0],
        ]));
        assert!(plain.iter().any(|&z| z != 0.0));
        assert_eq!(plain, repeated);
        let single = line(vec![[20.0, 50.0], [20.0, 50.0]]);
        let mut v = vec![0.0_f32; 100 * 100];
        assert!(
            apply(
                &[gl_layer(GroundLineSubtype::Levee, vec![single])],
                &g,
                &mut v
            )
            .is_err()
        );
    }

    #[test]
    fn nodata_inside_takes_the_modification() {
        let g = grid();
        let mut v = vec![NODATA; 100 * 100];
        apply(
            &[poly_layer(
                vec![poly(
                    vec![[10.0, 10.0], [20.0, 10.0], [20.0, 20.0], [10.0, 20.0]],
                    ElevationType::SetIfLower,
                    7.3,
                )],
                Vec::new(),
            )],
            &g,
            &mut v,
        )
        .unwrap();
        assert_eq!(v[(100 - 15) * 100 + 15], 7.3_f32);
        assert_eq!(v[0], NODATA);
    }

    fn ellipse(rx: f64, ry: f64, rotation: f64) -> Layer {
        Layer::Ellipse {
            name: "e".into(),
            priority: 0,
            features: vec![Ellipse {
                elevation_type: ElevationType::SetValue,
                elevation: 5.0,
                center: [50.5, 50.5],
                radius_x: rx,
                radius_y: ry,
                rotation,
            }],
        }
    }

    #[test]
    fn ellipse_boundary_is_inclusive() {
        let g = grid();
        let at = |v: &[f32], x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        for layer in [ellipse(2.0, 2.0, 0.0), ellipse(2.0, 1.0, 0.0)] {
            let mut v = vec![1.0_f32; 100 * 100];
            apply(&[layer], &g, &mut v).unwrap();
            // centre (52.5, 50.5) is exactly on the boundary: inside.
            assert_eq!(at(&v, 52.5, 50.5), 5.0);
            assert_eq!(at(&v, 53.5, 50.5), 1.0);
        }
        // Rotated 90 degrees: the long axis is vertical.
        let mut v = vec![1.0_f32; 100 * 100];
        apply(&[ellipse(3.0, 1.0, 90.0)], &g, &mut v).unwrap();
        assert_eq!(at(&v, 50.5, 53.5), 5.0);
        assert_eq!(at(&v, 52.5, 50.5), 1.0);
    }

    #[test]
    fn native_rectangular_footprints_fill_only_interior_cells() {
        let grid = grid();
        let feature = Rectangle {
            elevation_type: ElevationType::SetIfHigher,
            elevation: 7.0,
            center: [50.0, 50.0],
            width: 6.0,
            height: 4.0,
            rotation: 0.0,
        };
        for layer in [
            Layer::Rectangle {
                name: "rectangle".into(),
                priority: 0,
                features: vec![feature.clone()],
            },
            Layer::Pier {
                name: "pier".into(),
                priority: 0,
                features: vec![
                    serde_json::from_value(json!({
                        "elevation_type":"SetIfHigher", "elevation": 7.0,
                        "center": [50.0, 50.0], "width": 6.0, "height": 4.0,
                    }))
                    .unwrap(),
                ],
            },
        ] {
            let mut values = vec![1.0; grid.width * grid.height];
            values[50 * grid.width + 50] = NODATA;
            values[50 * grid.width + 49] = 10.0;
            apply(&[layer], &grid, &mut values).unwrap();
            assert_eq!(values[50 * grid.width + 50], 7.0);
            assert_eq!(values[50 * grid.width + 49], 10.0);
            assert_eq!(values.iter().filter(|&&v| v == 7.0).count(), 23);
        }
    }

    #[test]
    fn native_triangle_rotates_clockwise_around_the_stored_pivot() {
        let grid = grid();
        let layer = Layer::Triangle {
            name: "triangle".into(),
            priority: 0,
            features: vec![Triangle {
                elevation_type: ElevationType::SetValue,
                elevation: 7.0,
                center: [50.0, 50.0],
                vertices: [[48.0, 48.0], [52.0, 48.0], [50.0, 53.0]],
                rotation: 90.0,
            }],
        };
        let mut values = vec![1.0; grid.width * grid.height];
        apply(&[layer], &grid, &mut values).unwrap();
        assert_eq!(values[50 * grid.width + 51], 7.0);
        assert_eq!(values[50 * grid.width + 52], 1.0);
        assert_eq!(values[49 * grid.width + 48], 7.0);
    }

    #[test]
    fn native_rectangle_and_nose_free_pier_use_eight_vertex_edge_ownership() {
        let grid = Grid {
            origin_x: 740000.0,
            origin_y: 3800000.0,
            cell_size: 4.0,
            width: 320,
            height: 112,
        };
        let render = |kind| {
            let layer = serde_json::from_value(json!({
                "kind": kind, "name": kind, "priority": 0, "features": [{
                    "elevation_type": "SetValue", "elevation": 7.0,
                    "center": [740102.0, 3799898.0], "width": 72.0, "height": 40.0,
                }],
            }))
            .unwrap();
            let mut values = vec![1.0; grid.width * grid.height];
            apply_version_with_boundary(
                &[layer],
                &grid,
                &mut values,
                RasVersion::V6_6,
                ModificationScope {
                    native_affine_edges: true,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
            values
        };
        let rectangle = render("rectangle");
        assert_eq!(rectangle, render("pier"));
        assert_eq!(rectangle.iter().filter(|&&value| value == 7.0).count(), 180);
    }

    fn rotated_tree(rotation: f64, elevation_type: ElevationType) -> Layer {
        Layer::Tree {
            name: "tree".into(),
            priority: 0,
            features: vec![Tree {
                center: [740142.0, 3799782.0],
                diameter: 24.0,
                length: 72.0,
                root_width: 48.0,
                root_length: 16.0,
                rotation,
                elevation: 840.125,
                elevation_type,
            }],
        }
    }

    #[test]
    fn native_tree_small_sine_rotation_owns_edges_in_world_coordinates() {
        let grid = Grid {
            origin_x: 740000.0,
            origin_y: 3800000.0,
            cell_size: 4.0,
            width: 320,
            height: 112,
        };
        let mode = ModificationScope {
            native_affine_edges: true,
            ..Default::default()
        };
        let base: Vec<f32> = [860.0, 870.0, 880.0, NODATA]
            .into_iter()
            .cycle()
            .take(grid.width * grid.height)
            .collect();
        for version in [RasVersion::V6_6, RasVersion::V7_0_1] {
            // Native exports use the same trunk rows at both angles. The root
            // wad is north at 180° and south at 0.02°, with one owner at the seam.
            for (rotation, root_rows) in [(180.0, 41..45), (0.02, 63..67)] {
                for elevation_type in [
                    ElevationType::SetValue,
                    ElevationType::SetIfHigher,
                    ElevationType::SetIfLower,
                ] {
                    let mut values = base.clone();
                    apply_version_with_boundary(
                        &[rotated_tree(rotation, elevation_type)],
                        &grid,
                        &mut values,
                        version,
                        mode,
                        None,
                        None,
                    )
                    .unwrap();
                    for (index, (&actual, &terrain)) in values.iter().zip(&base).enumerate() {
                        let (row, col) = (index / grid.width, index % grid.width);
                        let feature = if (45..63).contains(&row) && (32..38).contains(&col) {
                            Some(864.125_f32)
                        } else if root_rows.contains(&row) && (29..41).contains(&col) {
                            Some(876.125_f32)
                        } else {
                            None
                        };
                        let expected = match (feature, elevation_type) {
                            (Some(z), _) if terrain == NODATA => z,
                            (Some(z), ElevationType::SetValue) => z,
                            (Some(z), ElevationType::SetIfHigher) => terrain.max(z),
                            (Some(z), ElevationType::SetIfLower) => terrain.min(z),
                            _ => terrain,
                        };
                        assert_eq!(
                            actual.to_bits(),
                            expected.to_bits(),
                            "{rotation}° ({row}, {col})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn tree_retains_rotated_edge_refusal_outside_native_small_sine_scope() {
        let grid = Grid {
            origin_x: 740000.0,
            origin_y: 3800000.0,
            cell_size: 4.0,
            width: 320,
            height: 112,
        };
        for (rotation, native_affine_edges) in [(180.0, false), (90.0, true)] {
            let mut values = vec![0.0; grid.width * grid.height];
            let error = apply_version_with_boundary(
                &[rotated_tree(rotation, ElevationType::SetValue)],
                &grid,
                &mut values,
                RasVersion::V7_0_1,
                ModificationScope {
                    native_affine_edges,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap_err();
            assert!(matches!(error, MapError::Unsupported(_)));
            assert!(error.to_string().contains("close to a rotated edge"));
        }
    }

    #[test]
    fn native_rectangle_refuses_ambiguous_cell_center_edges() {
        let grid = grid();
        let layer = Layer::Rectangle {
            name: "rectangle".into(),
            priority: 0,
            features: vec![Rectangle {
                elevation_type: ElevationType::SetValue,
                elevation: 7.0,
                center: [50.5, 50.5],
                width: 6.0,
                height: 4.0,
                rotation: 0.0,
            }],
        };
        let mut values = vec![1.0; grid.width * grid.height];
        let err = apply(&[layer], &grid, &mut values).unwrap_err();
        assert!(matches!(err, MapError::Unsupported(_)));
        assert!(err.to_string().contains("pixel center"));
    }

    #[test]
    fn positive_rotation_turns_the_ellipse_clockwise() {
        // HEC-RAS 6.6 and 7.0.1 exports turn the RadiusX axis clockwise in
        // map view (y up) for a positive rotation.
        let g = grid();
        let at = |v: &[f32], x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        for (rotation, inside, outside) in [
            (45.0, (53.5, 47.5), (53.5, 53.5)),
            (-45.0, (53.5, 53.5), (53.5, 47.5)),
            (30.0, (55.5, 47.5), (55.5, 53.5)),
            (-30.0, (55.5, 53.5), (55.5, 47.5)),
        ] {
            let mut v = vec![1.0_f32; 100 * 100];
            apply(&[ellipse(6.0, 1.0, rotation)], &g, &mut v).unwrap();
            assert_eq!(at(&v, inside.0, inside.1), 5.0, "rotation {rotation}");
            assert_eq!(at(&v, outside.0, outside.1), 1.0, "rotation {rotation}");
        }
    }

    #[test]
    fn narrow_template_keeps_only_the_crest() {
        // Max Reach < Top Width: the toe ribbons fold inside the ridges, their
        // strips turn clockwise and draw nothing; the crest stays.
        let mut f = levee(
            vec![[10.0, 50.0], [90.0, 50.0]],
            vec![[0.0, 20.0], [80.0, 20.0]],
        );
        f.top_width = 20.0;
        f.max_reach = 10.0;
        let g = grid();
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[gl_layer(GroundLineSubtype::Levee, vec![f])], &g, &mut v).unwrap();
        for r in 0..100 {
            for c in 0..100 {
                let (x, y) = centre(&g, r, c);
                let crest = (10.0..=90.0).contains(&x) && (y - 50.0).abs() <= 10.0;
                assert_eq!(v[r * 100 + c], if crest { 20.0 } else { 0.0 }, "r{r} c{c}");
            }
        }
    }

    fn named(points: Vec<[f64; 2]>, z: [f64; 2], name: &str, top: f64, tp: f64) -> GroundLine {
        let l: f64 = points
            .windows(2)
            .map(|w| ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt())
            .sum();
        let mut f = levee(points, vec![[0.0, z[0]], [l, z[1]]]);
        f.system_name = name.into();
        f.top_width = top;
        f.transition_percent = tp;
        f
    }

    #[test]
    fn named_features_join_end_to_start_within_60_ft() {
        let a = named(vec![[100.0, 0.0], [200.0, 0.0]], [5.0, 5.0], "S", 10.0, 0.0);
        let b = named(vec![[0.0, 0.0], [100.0, 0.0]], [5.0, 5.0], "S", 10.0, 0.0);
        // 30 ft gap: joined after a.
        let c = named(vec![[230.0, 0.0], [300.0, 0.0]], [5.0, 5.0], "S", 10.0, 0.0);
        // 60 ft gap: not joined (strictly within 60).
        let d = named(vec![[360.0, 0.0], [400.0, 0.0]], [5.0, 5.0], "S", 10.0, 0.0);
        let mut e = named(vec![[300.0, 0.0], [330.0, 0.0]], [5.0, 5.0], "S", 10.0, 0.0);
        e.elevation_type = ElevationType::SetIfLower;
        let u = levee(
            vec![[0.0, 50.0], [10.0, 50.0]],
            vec![[0.0, 1.0], [10.0, 1.0]],
        );
        let (of, systems) = ground_line_systems(&[a, b, c, d, e, u]);
        assert_eq!(systems, vec![vec![1, 0, 2], vec![3], vec![4]]);
        assert_eq!(of, vec![Some(0), Some(0), Some(0), Some(1), Some(2), None]);
    }

    #[test]
    fn junction_takes_the_next_feature_start_elevation() {
        let a = named(vec![[0.0, 0.0], [100.0, 0.0]], [5.0, 6.0], "S", 10.0, 0.0);
        let b = named(vec![[100.0, 0.0], [250.0, 0.0]], [9.0, 9.0], "S", 10.0, 0.0);
        let sys = build_system(&[&a, &b]);
        assert_eq!(sys.xs.len(), 2);
        assert_eq!((sys.xs[1].station, sys.xs[1].elevation), (100.0, 9.0));
        let seed: Profile = sys.xs.iter().map(|x| (x.station, x.elevation)).collect();
        let p = seeded_profile(
            &seed,
            &sys.profile,
            &sys.line,
            length(&sys.line),
            100.0,
            None,
        );
        // The previous feature's end elevation (6) is dropped: its profile
        // now runs to the next feature's start elevation.
        assert_eq!(query(&p, 100.0), 9.0);
        assert_eq!(query(&p, 50.0), 7.0);
    }

    #[test]
    fn transition_ends_a_section_early() {
        // Top Width 10 then 30, Transition Percent 0.5: the first section's
        // template ends 5 ft before the second cross section.
        let a = named(
            vec![[0.0, 50.0], [60.0, 50.0]],
            [20.0, 20.0],
            "S",
            10.0,
            0.5,
        );
        let mut b = named(
            vec![[60.0, 50.0], [95.0, 50.0]],
            [20.0, 20.0],
            "S",
            30.0,
            0.5,
        );
        b.max_reach = 60.0;
        let sys = build_system(&[&a, &b]);
        let r = system_ribbons(
            &sys,
            GroundLineSubtype::Levee,
            LengthUnits::Feet,
            None,
            RasVersion::V7_0_1,
        )
        .unwrap();
        let stations: Vec<f64> = r[2].iter().map(|p| p.m * 95.0).collect();
        assert!(
            stations.iter().any(|s| (s - 55.0).abs() < 1e-3),
            "{stations:?}"
        );
    }

    #[test]
    fn legacy_named_levee_retains_nominal_station_on_shortened_crest() {
        let mut first = named(
            vec![[0.0, 0.0], [542.0, 0.0]],
            [843.0, 843.0],
            "S",
            32.0,
            0.25,
        );
        let mut second = named(
            vec![[545.0, 3.0], [965.0, 45.0]],
            [851.0, 851.0],
            "S",
            24.0,
            0.25,
        );
        for member in [&mut first, &mut second] {
            member.max_reach = 132.0;
            member.left_slope = 2.5;
            member.right_slope = 2.5;
        }
        let sys = build_system(&[&first, &second]);
        let total = length(&sys.line);
        let crest = |version| {
            system_ribbons(
                &sys,
                GroundLineSubtype::Levee,
                LengthUnits::Feet,
                None,
                version,
            )
            .unwrap()[1]
                .clone()
        };
        let modern = crest(RasVersion::V7_0_1);
        let legacy = crest(RasVersion::V6_6);
        assert!(modern.iter().any(|p| {
            (p.m * total - 534.0).abs() < 1e-5
                && legacy
                    .iter()
                    .any(|q| dist(*p, *q) < 1e-5 && (q.m * total - 542.0).abs() < 1e-5)
        }));
    }

    #[test]
    fn cross_section_profile_narrows_an_equal_width() {
        let p = xs_profile(GroundLineSubtype::Levee, 10.0, 20.0, 2.0, 2.0, 20.0);
        assert!((p[0].1 - 9.9975).abs() < 1e-5 && p[0].0 == 0.0, "{p:?}");
        assert_eq!(p[3].0, 20.0);
        assert!((p[2].0 - p[1].0 - 19.99).abs() < 1e-4, "{p:?}");
    }

    #[test]
    fn missing_values_take_neighbours() {
        let mut v = [f32::NAN, 0.0, 2.0, f32::NAN];
        fill_values(&mut v, 3.0, 0.001);
        assert_eq!(v, [0.001, 0.001, 2.0, 2.0]);
        let mut v = [f32::NAN, f32::NAN];
        fill_values(&mut v, 3.0, 0.001);
        assert_eq!(v, [3.0, 3.0]);
    }

    #[test]
    fn straight_named_levee_matches_closed_form() {
        let f = named(
            vec![[10.0, 50.0], [90.0, 50.0]],
            [20.0, 20.0],
            "S",
            10.0,
            0.0,
        );
        let g = grid();
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[gl_layer(GroundLineSubtype::Levee, vec![f])], &g, &mut v).unwrap();
        for r in 0..100 {
            for c in 15..85 {
                let (x, y) = centre(&g, r, c);
                let o = (y - 50.0).abs();
                let slope = if y > 50.0 { 2.0 } else { 4.0 };
                let want = if o <= 20.0 {
                    20.0 - (o - 5.0).max(0.0) / slope
                } else {
                    0.0
                };
                let got = v[r * 100 + c] as f64;
                assert!(
                    (got - want).abs() <= 1.0 / 32.0 + 1e-9,
                    "x {x} y {y}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn control_points_set_ground_line_stations() {
        // Flat stored profile at 20; a control point 3 ft off the centerline
        // at station 40 sets 30 there; one 80 ft away is beyond tolerance.
        let mut f = levee(
            vec![[10.0, 50.0], [90.0, 50.0]],
            vec![[0.0, 20.0], [80.0, 20.0]],
        );
        f.elev_pt_tolerance = 50.0;
        let line: Vec<Pm> = f.points.iter().map(|p| Pm::xy(p[0], p[1])).collect();
        let cps = [cp(50.0, 53.0, 30.0), cp(30.0, 130.0, 99.0)];
        let p = levee_profile(&f.profile, &line, 80.0, 100.0, Some((&cps, 50.0)));
        assert_eq!(query(&p, 40.0), 30.0);
        assert_eq!(query(&p, 20.0), 25.0);
        // No stored profile: the ends take the first and last point's value.
        let p = levee_profile(&[], &line, 80.0, 100.0, Some((&cps[..1], 50.0)));
        assert_eq!(p, vec![(0.0, 30.0), (40.0, 30.0), (80.0, 30.0)]);
    }

    #[test]
    fn interior_control_point_lifts_a_constant_polygon() {
        let g = grid();
        let mut v = vec![0.0_f32; 100 * 100];
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        apply(
            &[poly_layer(
                vec![poly(ring, ElevationType::SetValue, 10.0)],
                vec![cp(50.5, 50.5, 40.0)],
            )],
            &g,
            &mut v,
        )
        .unwrap();
        let at = |x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        assert_eq!(at(50.5, 50.5), 40.0);
        assert!(at(35.5, 50.5) > 10.0 && at(35.5, 50.5) < 40.0);
        assert_eq!(at(10.5, 50.5), 0.0);
    }

    #[test]
    fn profile_filter_cross_product_is_binary64() {
        // Binary32 cross terms put the middle point 0.0112 off the chord
        // (kept at 0.01); in binary64 it is 0.0008 off, and RAS Mapper drops
        // it (Bald Eagle synthetic polygons near 1,650 ft).
        let p: Profile = vec![
            (1331.081, 1654.9594),
            (1345.6074, 1654.344),
            (1353.357, 1654.0145),
        ];
        let out = profile_filter(&p, 0.01);
        assert_eq!(out, vec![p[0], p[2]]);
        let t = terrain_profile::filter(&p, 0.01);
        assert_eq!(t, vec![p[0], p[2]]);
    }

    #[test]
    fn stored_boundary_profile_sets_the_perimeter() {
        // Perimeter 240 ft from (20,20) anticlockwise; elevations 0 at the
        // start rising to 60 at station 120 and back to 0.
        let g = grid();
        let mut v = vec![-5.0_f32; 100 * 100];
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut p = poly(ring, ElevationType::SetValue, 0.0);
        p.generate_boundary = true;
        p.profile = vec![[0.0, 0.0], [120.0, 60.0], [240.0, 0.0]];
        apply(&[poly_layer(vec![p], Vec::new())], &g, &mut v).unwrap();
        let at = |x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        // Near the far corner (80, 80) (station 120) and on the first edge.
        assert!((at(79.5, 79.5) - 59.0).abs() < 1.0, "{}", at(79.5, 79.5));
        assert!((at(50.5, 20.5) - 15.0).abs() < 1.0, "{}", at(50.5, 20.5));
    }

    #[test]
    fn boundary_from_the_terrain_is_refused() {
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut p = poly(ring, ElevationType::SetValue, 0.0);
        p.generate_boundary = true;
        let mut v = vec![0.0_f32; 100 * 100];
        let r = apply(&[poly_layer(vec![p], Vec::new())], &grid(), &mut v);
        assert!(matches!(r, Err(MapError::Unsupported(_))));
    }

    fn plane_sampler(src: &terrain_profile::Plane) -> TerrainSampler<'_> {
        TerrainSampler::new(vec![src as &dyn terrain_profile::Blocks], None, u64::MAX)
    }

    #[test]
    fn boundary_from_the_terrain_samples_the_unmodified_terrain() {
        // A plane terrain: the sampled perimeter lies on it, so the
        // perimeter TIN reproduces the plane inside the polygon.
        let src = terrain_profile::Plane {
            f: |x, y| (0.5 * x + 0.25 * y) as f32,
            n: 100,
        };
        let s = plane_sampler(&src);
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut p = poly(ring, ElevationType::SetValue, 0.0);
        p.generate_boundary = true;
        let layers = [poly_layer(vec![p], Vec::new())];
        let mut v = vec![-5.0_f32; 100 * 100];
        let rec = apply_sampled(&layers, &grid(), &mut v, RasVersion::V7_0_1, Some(&s)).unwrap();
        assert!(rec[0]["changed_pixels"].as_u64().unwrap() > 3000, "{rec}");
        let at = |x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        for (x, y) in [(50.5, 50.5), (21.5, 78.5), (79.5, 21.5)] {
            let z = 0.5 * x + 0.25 * y;
            assert!(
                (at(x, y) as f64 - z).abs() < 1e-3,
                "({x}, {y}): {} vs {z}",
                at(x, y)
            );
        }
        // Outside the polygon the terrain is untouched.
        assert_eq!(at(10.5, 10.5), -5.0);
        // The 6.7 rule does not sample the terrain: refused, nothing written.
        let mut w = vec![-5.0_f32; 100 * 100];
        let err = apply_sampled(&layers, &grid(), &mut w, RasVersion::V6_7, Some(&s)).unwrap_err();
        assert!(format!("{err:?}").contains("7.0.1 rule only"), "{err:?}");
    }

    #[test]
    fn profile_query_is_binary32_slope_first() {
        // RAS Mapper's Point2DCollection.Query: slope, then y1 + slope * d,
        // every operation in binary32.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut binary64_differs = 0;
        for _ in 0..2000 {
            let (s0, s1) = ((next() * 600.0) as f32, (700.0 + next() * 600.0) as f32);
            let (z0, z1) = ((-17.5 + next()) as f32, (-16.5 + next()) as f32);
            let x = (s0 as f64 + next() * (s1 - s0) as f64) as f32;
            let slope: f32 = (z1 - z0) / (s1 - s0);
            let d: f32 = x - s0;
            let want: f32 = z0 + slope * d;
            assert_eq!(query(&[(s0, z0), (s1, z1)], x).to_bits(), want.to_bits());
            let wide = (z0 as f64
                + (z1 as f64 - z0 as f64) / (s1 as f64 - s0 as f64) * (x as f64 - s0 as f64))
                as f32;
            binary64_differs += (wide != want) as u32;
        }
        assert!(binary64_differs > 0);
    }

    #[test]
    fn stored_stations_just_beyond_the_length_are_not_clamped() {
        // Corpus L window 4: a stored end 0.00045 ft beyond the line stays
        // where it is; the densified stations follow its slope.
        let line = vec![
            Pm::xy(3014626.4611952044, 464460.93232702545),
            Pm::xy(3013455.3557541477, 463580.9080052938),
        ];
        let len = length(&line);
        let stored = [
            [0.0, -17.309999465942383],
            [1464.9000244140625, -14.780978202819824],
        ];
        let p = levee_profile(&stored, &line, len, 100.0, None);
        assert_eq!(p.last().unwrap().0, 1_464.9_f32);
        let at = |s: f32| p.iter().find(|k| k.0 == s).unwrap().1;
        assert_eq!(at(600.0), -16.274_153_f32);
        assert_eq!(at(900.0), -15.756_228_f32);
        // Farther beyond (terrain E: 32 ft) the station is clamped.
        let p = levee_profile(
            &[[0.0, 1.0], [132.0, 4.0]],
            &[Pm::xy(0.0, 0.0), Pm::xy(100.0, 0.0)],
            100.0,
            100.0,
            None,
        );
        assert_eq!(p, vec![(0.0, 1.0), (100.0, 4.0)]);
    }

    #[test]
    fn shared_station_control_points_follow_the_quadtree_order() {
        // A and B (stored in that order) both snap to station 0. They lie in
        // different root bins of the layer's quadtree (far points set its
        // extent); bins are visited from the bottom row, so B comes back first
        // and A, the last returned, sets station 0.
        let line = vec![Pm::xy(0.0, 0.0), Pm::xy(100.0, 0.0)];
        let cps = [
            cp(-10.0, 10.0, 5.0),
            cp(-10.0, -10.0, 7.0),
            cp(-1000.0, -1000.0, f64::NAN),
            cp(1000.0, 1000.0, f64::NAN),
        ];
        assert_eq!(control_point_query_order(&cps, 50.0, &line), vec![1, 0]);
        let p = levee_profile(
            &[[0.0, 1.0], [100.0, 1.0]],
            &line,
            100.0,
            100.0,
            Some((&cps, 50.0)),
        );
        assert_eq!(p[0], (0.0, 5.0));
        // The tolerance is inclusive on the distance to the clamped nearest
        // point: 50 ft beyond the start vertex still snaps.
        let cps = [cp(-50.0, 0.0, 9.0)];
        let p = levee_profile(
            &[[0.0, 1.0], [100.0, 1.0]],
            &line,
            100.0,
            100.0,
            Some((&cps, 50.0)),
        );
        assert_eq!(p[0], (0.0, 9.0));
    }

    #[test]
    fn forms_record_is_versioned_with_stable_ids() {
        let r = forms_record();
        assert_eq!(r["schema"], FORMS_SCHEMA);
        let forms = r["forms"].as_object().unwrap();
        let ids = [
            form::GROUND_LINE_STORED_PROFILE,
            form::GROUND_LINE_CONTROL_POINTS,
            form::NAMED_GROUND_LINE_SYSTEM,
            form::DEFAULT_GROUND_LINE_PROFILE,
            form::REPEATED_GROUND_LINE_VERTICES,
            form::POLYGON_CONSTANT,
            form::POLYGON_INTERIOR_CONTROL_POINTS,
            form::PERIMETER_CONTROL_POINT_BOUNDARY,
            form::STORED_PROFILE_BOUNDARY,
            form::TERRAIN_SAMPLED_BOUNDARY,
            form::ELLIPSE,
            form::PINNED_NAD83_REALIZATION_SOURCE,
        ];
        assert_eq!(forms.len(), ids.len());
        let rules: std::collections::BTreeSet<&str> =
            HECRAS_VERSIONS.iter().map(|(_, r)| r.rule()).collect();
        for id in ids {
            let f = &forms[id];
            assert!(f["summary"].is_string(), "{id}");
            match f["kind"].as_str().unwrap() {
                "modification" => {
                    let rs = f["hecras_rules"].as_array().unwrap();
                    assert!(!rs.is_empty(), "{id}");
                    assert!(
                        rs.iter().all(|x| rules.contains(x.as_str().unwrap())),
                        "{id}"
                    );
                }
                "source" => assert!(f.get("hecras_rules").is_none(), "{id}"),
                k => panic!("{id}: kind {k}"),
            }
        }
        // The forms 0.22.0 refused are 7.0.1 only.
        for id in [
            form::TERRAIN_SAMPLED_BOUNDARY,
            form::DEFAULT_GROUND_LINE_PROFILE,
            form::REPEATED_GROUND_LINE_VERTICES,
        ] {
            assert_eq!(forms[id]["hecras_rules"], json!(["7.0.1"]), "{id}");
        }
        assert_eq!(
            forms[form::PINNED_NAD83_REALIZATION_SOURCE]["kind"],
            "source"
        );
    }

    /// The rules advertised for the rule-dependent forms are the rules the
    /// engine draws them under.
    #[test]
    fn advertised_rules_match_the_engine() {
        let forms = forms_record()["forms"].clone();
        let advertised = |id: &str, v: RasVersion| {
            forms[id]["hecras_rules"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r == v.rule())
        };
        let src = terrain_profile::Plane {
            f: |x, y| (0.5 * x + 0.25 * y) as f32,
            n: 100,
        };
        let s = plane_sampler(&src);
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut sampled = poly(ring, ElevationType::SetValue, 0.0);
        sampled.generate_boundary = true;
        let mut stored = sampled.clone();
        stored.profile = vec![[0.0, 1.0], [240.0, 2.0]];
        let mut line = levee(vec![[10.0, 50.0], [90.0, 50.0]], Vec::new());
        line.elevation_type = ElevationType::SetValue;
        let cases = [
            (
                form::TERRAIN_SAMPLED_BOUNDARY,
                poly_layer(vec![sampled], Vec::new()),
            ),
            (
                form::STORED_PROFILE_BOUNDARY,
                poly_layer(vec![stored], Vec::new()),
            ),
            (
                form::DEFAULT_GROUND_LINE_PROFILE,
                gl_layer(GroundLineSubtype::Levee, vec![line]),
            ),
        ];
        for (id, layer) in cases {
            for v in [RasVersion::V6_6, RasVersion::V6_7, RasVersion::V7_0_1] {
                let mut w = vec![-5.0_f32; 100 * 100];
                let ok = apply_sampled(std::slice::from_ref(&layer), &grid(), &mut w, v, Some(&s))
                    .is_ok();
                assert_eq!(ok, advertised(id, v), "{id} under {}", v.rule());
            }
        }
    }

    #[test]
    fn ground_line_without_a_profile_takes_the_terrain_at_its_ends() {
        // Channel along y = 50 from x = 10 to x = 90 on z = x: the default
        // profile is (0, 10.5-ish) .. (80, 90-ish) at the end vertices, not
        // densified, so SetValue writes the straight line between them.
        let src = terrain_profile::Plane {
            f: |x, _| x as f32,
            n: 100,
        };
        let s = plane_sampler(&src);
        let mut f = levee(vec![[10.0, 50.0], [90.0, 50.0]], Vec::new());
        f.elevation_type = ElevationType::SetValue;
        f.left_slope = 1.0;
        f.right_slope = 1.0;
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![f.clone()])];
        let mut v = vec![-100.0_f32; 100 * 100];
        apply_sampled(&layers, &grid(), &mut v, RasVersion::V7_0_1, Some(&s)).unwrap();
        let at = |x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        // Crest (Top Width 10) along the centreline: z = x.
        for x in [20.5, 50.5, 80.5] {
            assert!(
                (at(x, 50.5) as f64 - x).abs() < 1e-3,
                "{x}: {}",
                at(x, 50.5)
            );
        }
        // Without the terrain, or under the 6.6 / 6.7 rules: refused.
        let mut w = vec![0.0_f32; 100 * 100];
        assert!(matches!(
            apply(&layers, &grid(), &mut w),
            Err(MapError::Unsupported(_))
        ));
        for ver in [RasVersion::V6_6, RasVersion::V6_7] {
            assert!(matches!(
                apply_sampled(&layers, &grid(), &mut w, ver, Some(&s)),
                Err(MapError::Unsupported(_))
            ));
        }
        // A template that draws nothing needs no terrain.
        let mut flat = f.clone();
        flat.max_reach = 0.0;
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![flat])];
        assert!(apply(&layers, &grid(), &mut w).is_ok());
        // Named ground lines without a profile: refused before any write.
        f.system_name = "S".into();
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![f])];
        assert!(matches!(validate(&layers), Err(MapError::Unsupported(_))));
        // One stored station is allowed only for unnamed ground lines in feet
        // without control points; a named one-station feature is invalid.
        let mut one = levee(vec![[10.0, 50.0], [90.0, 50.0]], vec![[0.0, 1.0]]);
        one.elevation_type = ElevationType::SetValue;
        one.system_name = "S".into();
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![one])];
        assert!(matches!(validate(&layers), Err(MapError::Invalid(_))));
    }

    #[test]
    fn add_uses_the_unrounded_terrain() {
        assert_eq!(combine(10.01, 3.0, ElevationType::Add), 13.01_f32);
        assert_eq!(combine(NODATA, 3.0, ElevationType::Add), 3.0);
        assert_eq!(combine(10.0, 10.0, ElevationType::SetIfHigher), 10.0);
    }

    #[test]
    fn nan_templates() {
        let g = grid();
        // NaN Max Reach: nothing drawn.
        let mut f = levee(
            vec![[10.0, 50.0], [90.0, 50.0]],
            vec![[0.0, 20.0], [80.0, 20.0]],
        );
        f.max_reach = f64::NAN;
        let mut v = vec![0.0_f32; 100 * 100];
        apply(
            &[gl_layer(GroundLineSubtype::Levee, vec![f.clone()])],
            &g,
            &mut v,
        )
        .unwrap();
        assert!(v.iter().all(|z| *z == 0.0));
        // NaN Top Width with a finite Max Reach: refused.
        f.max_reach = 40.0;
        f.top_width = f64::NAN;
        assert!(matches!(
            validate(&[gl_layer(GroundLineSubtype::Levee, vec![f.clone()])]),
            Err(MapError::Unsupported(_))
        ));
        // NaN slopes are read as 3.
        f.top_width = 10.0;
        f.left_slope = f64::NAN;
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[gl_layer(GroundLineSubtype::Levee, vec![f])], &g, &mut v).unwrap();
        let at = |x: f64, y: f64| v[((100.0 - y) as usize) * 100 + x as usize];
        assert!((at(50.5, 65.5) as f64 - (20.0 - 10.5 / 3.0)).abs() < 1e-3);
    }

    #[test]
    fn negative_slope_flips_the_side() {
        // Channel at 0 with a negative left slope: the left toe is below.
        let mut f = levee(
            vec![[10.0, 50.0], [90.0, 50.0]],
            vec![[0.0, 0.0], [80.0, 0.0]],
        );
        f.elevation_type = ElevationType::SetIfLower;
        f.left_slope = -2.0;
        let tin = ground_line_tin(
            &f,
            GroundLineSubtype::Channel,
            LengthUnits::Feet,
            &[],
            SampledEnds::Stored,
        )
        .unwrap();
        assert!(tin.points.iter().any(|p| p[2] == -7.5));
    }

    #[test]
    fn one_saved_station_does_not_require_terrain_sampling() {
        let g = grid();
        let mut base = vec![0.0_f32; g.width * g.height];
        base[..g.width].fill(NODATA);
        let points = vec![[10.0, 50.0], [90.0, 50.0]];
        let single = gl_layer(
            GroundLineSubtype::Levee,
            vec![levee(points.clone(), vec![[40.0, 15.0]])],
        );
        let constant = gl_layer(
            GroundLineSubtype::Levee,
            vec![levee(points, vec![[0.0, 15.0], [80.0, 15.0]])],
        );
        for version in [RasVersion::V6_6, RasVersion::V7_0_1] {
            let mut expected = base.clone();
            apply_version(std::slice::from_ref(&constant), &g, &mut expected, version).unwrap();
            assert!(expected.contains(&15.0));
            let mut actual = base.clone();
            apply_version(std::slice::from_ref(&single), &g, &mut actual, version).unwrap();
            assert!(
                actual
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
        let mut actual = base.clone();
        assert!(apply_version(&[single], &g, &mut actual, RasVersion::V6_7).is_err());
        assert_eq!(actual, base);
    }

    #[test]
    fn hecras_6_6_skips_narrow_ground_lines() {
        assert_eq!(RasVersion::parse(None).unwrap(), RasVersion::V7_0_1);
        assert!(RasVersion::parse(Some("6.5")).is_err());
        let mut f = levee(
            vec![[10.0, 50.5], [90.0, 50.5]],
            vec![[0.0, 20.0], [80.0, 20.0]],
        );
        f.top_width = 0.5;
        f.max_reach = 1.0; // one cell
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![f])];
        let mut v = vec![0.0_f32; 100 * 100];
        apply_version(&layers, &grid(), &mut v, RasVersion::V6_6).unwrap();
        assert!(v.iter().all(|z| *z == 0.0));
        apply(&layers, &grid(), &mut v).unwrap();
        assert!(v.contains(&20.0));
    }

    #[test]
    fn hecras_release_labels_select_their_rule() {
        for (label, rule) in [
            ("6.6", RasVersion::V6_6),
            ("6.7", RasVersion::V6_7),
            ("6.7 Beta 4", RasVersion::V6_7),
            ("6.7 beta  5", RasVersion::V6_7),
            ("7.0", RasVersion::V7_0_1),
            ("7.0.0", RasVersion::V7_0_1),
            (" 7.0.1 ", RasVersion::V7_0_1),
            ("7.0.2", RasVersion::V7_0_1),
        ] {
            assert_eq!(RasVersion::parse(Some(label)).unwrap(), rule, "{label}");
        }
        assert_eq!(RasVersion::parse(None).unwrap(), RasVersion::V7_0_1);
        for label in [
            "",
            "6.5",
            "6.4.1",
            "6.6.1",
            "6.60",
            "6.70",
            "6.7 Beta 3",
            "7",
            "7.0.3",
            "7.1",
            "7.10",
        ] {
            let err = RasVersion::parse(Some(label)).unwrap_err();
            assert!(matches!(err, MapError::Unsupported(_)), "{label}: {err:?}");
            assert!(format!("{err:?}").contains("7.0.2"), "{err:?}");
        }
        let record = hecras_versions_record();
        assert_eq!(record["6.7 Beta 5"], "6.7");
        assert_eq!(record["7.0.2"], "7.0.1");
        assert_eq!(record.as_object().unwrap().len(), HECRAS_VERSIONS.len());
    }

    #[test]
    fn hecras_6_7_draws_ground_lines_as_6_6() {
        let mut f = levee(
            vec![[10.0, 50.5], [90.0, 50.5]],
            vec![[0.0, 20.0], [80.0, 20.0]],
        );
        f.top_width = 0.5;
        f.max_reach = 1.0; // one cell
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![f.clone()])];
        let mut v = vec![0.0_f32; 100 * 100];
        apply_version(&layers, &grid(), &mut v, RasVersion::V6_7).unwrap();
        assert!(v.iter().all(|z| *z == 0.0));
        f.system_name = "sys".into();
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![f])];
        for version in [RasVersion::V6_6, RasVersion::V6_7] {
            let err = apply_version(&layers, &grid(), &mut v, version).unwrap_err();
            assert!(matches!(err, MapError::Unsupported(_)), "{err:?}");
        }
    }

    #[test]
    fn only_identified_beta_builds_use_the_legacy_named_transition() {
        for label in ["6.7 Beta 4", "6.7 beta  5"] {
            assert!(measured_named_beta(Some(label)));
        }
        for label in [
            None,
            Some("6.7"),
            Some("6.7 Beta 6"),
            Some("6.7 Beta 5 preview"),
        ] {
            assert!(!measured_named_beta(label));
        }
        let mut a = named(vec![[10., 50.], [210., 50.]], [84., 84.], "S", 32., 0.25);
        let mut b = named(vec![[213., 53.], [413., 73.]], [85., 85.], "S", 24., 0.25);
        for member in [&mut a, &mut b] {
            member.max_reach = 132.;
            member.left_slope = 2.5;
            member.right_slope = 2.5;
        }
        let layers = [gl_layer(GroundLineSubtype::Levee, vec![a, b])];
        let lattice = Grid {
            origin_x: 0.,
            origin_y: 100.,
            width: 100,
            height: 25,
            cell_size: 4.,
        };
        let mut legacy = vec![0.; 2500];
        let mut beta = legacy.clone();
        assert!(apply_version(&layers, &lattice, &mut beta, RasVersion::V6_7).is_err());
        apply_version(&layers, &lattice, &mut legacy, RasVersion::V6_6).unwrap();
        let scope = ModificationScope {
            legacy_beta_named_ground: true,
            ..Default::default()
        };
        apply_version_with_boundary(
            &layers,
            &lattice,
            &mut beta,
            RasVersion::V6_7,
            scope,
            None,
            None,
        )
        .unwrap();
        assert!(legacy.iter().any(|&z| z > 0.));
        assert_eq!(legacy, beta);
    }

    #[test]
    fn hecras_6_7_uses_the_stored_boundary_profile() {
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut p = poly(ring, ElevationType::SetValue, 0.0);
        p.generate_boundary = true;
        p.profile = vec![[0.0, 0.0], [120.0, 60.0], [240.0, 0.0]];
        // An interior control point is a mass point, not a perimeter point.
        let layers = [poly_layer(vec![p.clone()], vec![cp(50.0, 50.0, 30.0)])];
        let mut v701 = vec![-5.0_f32; 100 * 100];
        apply_version(&layers, &grid(), &mut v701, RasVersion::V7_0_1).unwrap();
        let mut v67 = vec![-5.0_f32; 100 * 100];
        apply_version(&layers, &grid(), &mut v67, RasVersion::V6_7).unwrap();
        assert!(
            v701.iter()
                .zip(&v67)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert!(v67.iter().any(|z| *z != -5.0));
        let mut v66 = vec![-5.0_f32; 100 * 100];
        let err = apply_version(&layers, &grid(), &mut v66, RasVersion::V6_6).unwrap_err();
        assert!(
            format!("{err:?}").contains("samples boundary elevations"),
            "{err:?}"
        );
        // Neither a perimeter point nor a stored profile: refused under 6.7 too.
        p.profile.clear();
        let layers = [poly_layer(vec![p], vec![cp(50.0, 50.0, 30.0)])];
        let err = apply_version(&layers, &grid(), &mut v67, RasVersion::V6_7).unwrap_err();
        assert!(matches!(err, MapError::Unsupported(_)), "{err:?}");
    }

    #[test]
    fn polygon_perimeter_control_points_follow_the_quadtree_order() {
        // A and B (stored in that order) both snap to the ring's first vertex
        // (station 0). Far points set the quadtree's extent; B lies one root
        // row lower, so the query returns it first and it wins the station
        // (study L.3: first per station). Stored order would pick A.
        let ring = vec![
            [20.0, 20.0],
            [80.0, 20.0],
            [80.0, 80.0],
            [20.0, 80.0],
            [20.0, 20.0],
        ];
        let mut p = poly(ring, ElevationType::SetValue, 0.0);
        p.generate_boundary = true;
        p.elev_pt_tolerance = 100.0;
        let cps = [
            cp(19.0, 19.0, 5.0),
            cp(15.0, -50.0, 7.0),
            cp(50.0, 85.0, 1.0),
            cp(-1000.0, -1000.0, f64::NAN),
            cp(1000.0, 1000.0, f64::NAN),
        ];
        let tree = control_point_tree(&cps);
        let extent = bbox_of(p.rings[0].iter().map(|q| (q[0], q[1])));
        assert_eq!(query_grown(&tree, extent, 100.0), vec![1, 0, 2]);
        let tin = polygon_tin(
            &p,
            &cps,
            &tree,
            LengthUnits::Feet,
            "p",
            false,
            &mut None,
            None,
            true,
            0,
            None,
        )
        .unwrap()
        .unwrap();
        let corner = tin
            .points
            .iter()
            .find(|q| q[0] == 20.0 && q[1] == 20.0)
            .unwrap();
        assert_eq!(corner[2], 7.0);
    }

    #[test]
    fn unqualified_forms_are_refused() {
        let mut f = levee(vec![[0.0, 0.0], [1.0, 0.0]], vec![[0.0, 0.0], [1.0, 0.0]]);
        f.elevation_type = ElevationType::SetValue;
        let layers = [gl_layer(GroundLineSubtype::Channel, vec![f.clone()])];
        assert!(validate(&layers).is_ok());
        f.system_name = "chan".into();
        let layers = [gl_layer(GroundLineSubtype::Channel, vec![f.clone()])];
        assert!(validate(&layers).is_ok());
        let layers = [gl_layer_cp(
            GroundLineSubtype::Channel,
            vec![f],
            vec![cp(0.0, 0.0, 1.0)],
        )];
        assert!(validate(&layers).is_ok());
        let grid = grid();
        let mut values = vec![10.0; grid.width * grid.height];
        let err = apply(&layers, &grid, &mut values).unwrap_err();
        assert!(
            matches!(err, MapError::Unsupported(ref message) if message.contains("system endpoint"))
        );
    }

    #[test]
    fn named_ground_lines_need_a_stored_profile_even_with_layer_controls() {
        // A layer control point used to let a named feature with an empty
        // (or one-station) profile through validation; the system path then
        // indexed the empty profile and panicked.
        let line = vec![[10.0, 50.0], [90.0, 50.0]];
        for (profile, unsupported) in [(Vec::new(), true), (vec![[0.0, 5.0]], false)] {
            let mut f = levee(line.clone(), profile);
            f.system_name = "system".into();
            f.elev_pt_tolerance = 1.0;
            let layers = [gl_layer_cp(
                GroundLineSubtype::Levee,
                vec![f],
                vec![cp(50.0, 50.0, 7.0)],
            )];
            let mut v = vec![0.0_f32; 100 * 100];
            let r = apply(&layers, &grid(), &mut v);
            if unsupported {
                assert!(matches!(r, Err(MapError::Unsupported(_))), "{r:?}");
            } else {
                assert!(matches!(r, Err(MapError::Invalid(_))), "{r:?}");
            }
            assert!(v.iter().all(|z| *z == 0.0));
        }
        // An unnamed feature may still take its profile from the controls.
        let f = levee(line, Vec::new());
        let layers = [gl_layer_cp(
            GroundLineSubtype::Levee,
            vec![f],
            vec![cp(50.0, 50.0, 7.0)],
        )];
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&layers, &grid(), &mut v).unwrap();
    }

    #[test]
    fn interior_polygon_controls_survive_a_null_or_negative_tolerance() {
        // The perimeter-distance test rejects every point when Elev Pt
        // Tolerance is NaN or negative, but interior controls remain mass
        // points, as with a zero tolerance.
        let ring = vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]];
        let draw = |tol: f64| {
            let mut p = poly(ring.clone(), ElevationType::SetValue, 10.0);
            p.elev_pt_tolerance = tol;
            let mut v = vec![0.0_f32; 100 * 100];
            apply(
                &[poly_layer(vec![p], vec![cp(50.0, 50.0, 50.0)])],
                &grid(),
                &mut v,
            )
            .unwrap();
            v
        };
        let zero = draw(0.0);
        // The interior control raises the TIN well above the perimeter.
        assert!(zero[49 * 100 + 50] > 40.0, "{}", zero[49 * 100 + 50]);
        for tol in [f64::NAN, -5.0] {
            let v = draw(tol);
            assert!(
                v.iter().zip(&zero).all(|(a, b)| a.to_bits() == b.to_bits()),
                "tolerance {tol}"
            );
        }
    }

    /// The previous materialized bins: every feature listed in every bin its
    /// box touches; a query visits the tile's bins row by row and keeps each
    /// feature's first appearance; features off the tile are dropped.
    fn materialized_order(boxes: &[[f64; 4]], tg: &TileGrid) -> Vec<u32> {
        let idx = PolygonBins::new(boxes);
        let mut bins = vec![Vec::new(); (idx.rows * idx.cols) as usize];
        for (i, b) in boxes.iter().enumerate() {
            let (r0, r1, c0, c1) = idx.range(b);
            for r in r0..=r1 {
                for c in c0..=c1 {
                    bins[(r * idx.cols + c) as usize].push(i as u32);
                }
            }
        }
        let (r0, r1, c0, c1) = idx.range(&[tg.min_x, tg.min_y, tg.max_x, tg.max_y]);
        let mut seen = vec![false; boxes.len()];
        let mut out = Vec::new();
        for r in r0..=r1 {
            for c in c0..=c1 {
                for &i in &bins[(r * idx.cols + c) as usize] {
                    if !seen[i as usize] {
                        seen[i as usize] = true;
                        out.push(i);
                    }
                }
            }
        }
        out.retain(|&i| {
            let b = boxes[i as usize];
            tg.overlaps(&[b[0], b[2], b[1], b[3]])
        });
        out
    }

    #[test]
    fn polygon_index_order_matches_materialized_bins_without_off_grid_members() {
        // Pseudo-random boxes, most off a 3 x 2 tile output grid: the sweep
        // indexes only features that reach a tile, and orders each tile's
        // features exactly as the materialized bins did.
        let g = Grid {
            origin_x: 0.0,
            origin_y: 512.0,
            cell_size: 1.0,
            width: 700,
            height: 400,
        };
        let tiles = Tiles::new(&g);
        let mut seed = 12345_u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let boxes: Vec<[f64; 4]> = (0..3000)
            .map(|_| {
                let (x, y) = (next() * 4000.0 - 1500.0, next() * 4000.0 - 1500.0);
                let (w, h) = (next() * 300.0, next() * 300.0);
                [x, y, x + w, y + h]
            })
            .collect();
        let bins = PolygonBins::new(&boxes);
        assert!(bins.rows * bins.cols > 64);
        let mut indexed = 0;
        for l in 0..tiles.ty {
            for m in 0..tiles.tx {
                let tg = tiles.lattice.tile_grid(l, m);
                let mut candidates: Vec<u32> = (0..boxes.len() as u32)
                    .filter(|&i| {
                        tiles
                            .span(boxes[i as usize])
                            .is_some_and(|(l0, l1, m0, m1)| {
                                (l0..=l1).contains(&l) && (m0..=m1).contains(&m)
                            })
                    })
                    .collect();
                indexed += candidates.len();
                bins.order(&tg, &mut candidates);
                assert_eq!(candidates, materialized_order(&boxes, &tg), "tile {l}, {m}");
            }
        }
        assert!(indexed > 0 && indexed < boxes.len());
        // `span` agrees with the per-tile overlap test.
        for b in &boxes {
            let over: Vec<(usize, usize)> =
                tiles.over(*b).into_iter().map(|t| (t.0, t.1)).collect();
            let span: Vec<(usize, usize)> = tiles
                .span(*b)
                .map(|(l0, l1, m0, m1)| {
                    (l0..=l1)
                        .flat_map(|l| (m0..=m1).map(move |m| (l, m)))
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(over, span);
        }
    }

    #[test]
    fn many_off_grid_polygons_with_shared_bounds_need_no_bin_memberships() {
        // 131,072 constant polygons sharing square bounds off a cropped grid
        // used to fill 4,096 bins with every ID (2 GiB). They are no longer
        // indexed; the one polygon on the grid is still drawn.
        let mut features = vec![
            poly(
                vec![
                    [5000.0, 5000.0],
                    [6000.0, 5000.0],
                    [6000.0, 6000.0],
                    [5000.0, 6000.0]
                ],
                ElevationType::SetValue,
                1.0,
            );
            131_072
        ];
        features.push(poly(
            vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]],
            ElevationType::SetValue,
            9.0,
        ));
        let mut v = vec![0.0_f32; 100 * 100];
        apply(&[poly_layer(features, Vec::new())], &grid(), &mut v).unwrap();
        assert_eq!(v[50 * 100 + 50], 9.0);
        assert_eq!(v.iter().filter(|z| **z == 9.0).count(), 60 * 60);
    }

    #[test]
    fn release_refusals_do_not_depend_on_the_crop() {
        // A boundary-elevation polygon without a stored profile or perimeter
        // control point needs terrain sampling. Under the 6.6 rule without
        // explicit sampling, and under 7.0.1 without the terrain sources, it
        // is refused whether or not it reaches the output grid.
        for ring in [
            vec![[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]],
            vec![
                [1020.0, 20.0],
                [1080.0, 20.0],
                [1080.0, 80.0],
                [1020.0, 80.0],
            ],
        ] {
            let mut p = poly(ring, ElevationType::SetValue, 10.0);
            p.generate_boundary = true;
            for version in [RasVersion::V6_6, RasVersion::V6_7, RasVersion::V7_0_1] {
                let mut v = vec![0.0_f32; 100 * 100];
                let r = apply_version(
                    &[poly_layer(vec![p.clone()], Vec::new())],
                    &grid(),
                    &mut v,
                    version,
                );
                assert!(
                    matches!(r, Err(MapError::Unsupported(_))),
                    "{version:?}: {r:?}"
                );
            }
            // A perimeter control point supplies the boundary elevations.
            let mut v = vec![0.0_f32; 100 * 100];
            let c = cp(p.rings[0][0][0] - 1.0, p.rings[0][0][1], 12.0);
            apply_version(
                &[poly_layer(vec![p.clone()], vec![c])],
                &grid(),
                &mut v,
                RasVersion::V6_6,
            )
            .unwrap();
        }
        // A stored perimeter profile longer than the perimeter (160-unit ring,
        // 200-unit profile) is refused even when the polygon lies outside the
        // output crop, while a valid off-grid polygon still passes without
        // constructing a TIN.
        let off_grid = vec![
            [1020.0, 20.0],
            [1060.0, 20.0],
            [1060.0, 60.0],
            [1020.0, 60.0],
        ];
        let mut overlong = poly(off_grid.clone(), ElevationType::SetValue, 10.0);
        overlong.generate_boundary = true;
        overlong.profile = vec![[0.0, 10.0], [200.0, 12.0]];
        for version in [RasVersion::V6_7, RasVersion::V7_0_1] {
            let mut v = vec![0.0_f32; 100 * 100];
            let err = apply_version(
                &[poly_layer(vec![overlong.clone()], Vec::new())],
                &grid(),
                &mut v,
                version,
            )
            .unwrap_err();
            assert!(
                matches!(err, MapError::Unsupported(_))
                    && err.to_string().contains("longer than the perimeter"),
                "{version:?}: {err}"
            );
        }
        let mut valid_off_grid = poly(off_grid, ElevationType::SetValue, 10.0);
        valid_off_grid.generate_boundary = true;
        valid_off_grid.profile = vec![[0.0, 10.0], [160.0, 12.0]];
        let mut v = vec![0.0_f32; 100 * 100];
        apply_version(
            &[poly_layer(vec![valid_off_grid], Vec::new())],
            &grid(),
            &mut v,
            RasVersion::V6_7,
        )
        .unwrap();
    }

    #[test]
    fn cached_polygon_tins_count_against_the_boundary_budget() {
        // Two tiles across. Polygon A is built in tile (0, 0); when it also
        // reaches tile (0, 1) its TIN stays cached while B is built, and the
        // cached bytes are passed into B's boundary callback before sampling
        // allocates. A polygon within tile (0, 0) is released after that tile's
        // draw, so B still receives zero cached bytes and the full allowance.
        let g = Grid {
            origin_x: 0.0,
            origin_y: 100.0,
            cell_size: 1.0,
            width: 512,
            height: 100,
        };
        let sampled = |x0: f64, x1: f64| {
            let mut p = poly(
                vec![[x0, 20.0], [x1, 20.0], [x1, 80.0], [x0, 80.0]],
                ElevationType::SetValue,
                0.0,
            );
            p.generate_boundary = true;
            p
        };
        let (spanning, local, b) = (
            sampled(200.0, 300.0),
            sampled(20.0, 80.0),
            sampled(100.0, 180.0),
        );
        let run = |features: Vec<Polygon>, budget: u64| -> Result<Vec<u64>, MapError> {
            let mut seen_cached = Vec::new();
            let mut sampler = |_: &[[f64; 2]], _: LengthUnits, cached: u64| {
                seen_cached.push(cached);
                let rem = budget
                    .checked_sub(cached)
                    .ok_or_else(|| MapError::Budget("boundary budget".into()))?;
                Ok((vec![(0.0_f32, 5.0_f32), (10.0, 6.0)], rem))
            };
            let mut v = vec![0.0_f32; 512 * 100];
            apply_version_with_boundary(
                &[poly_layer(features, Vec::new())],
                &g,
                &mut v,
                RasVersion::V6_6,
                ModificationScope::default(),
                Some(&mut sampler),
                None,
            )?;
            Ok(seen_cached)
        };
        // The smallest allowance that builds B alone.
        let (mut lo, mut hi) = (0_u64, 1 << 30);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if run(vec![b.clone()], mid).is_ok() {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let need = lo;
        assert_eq!(run(vec![b.clone()], need).unwrap(), vec![0]);
        assert_eq!(run(vec![local, b.clone()], need).unwrap(), vec![0, 0]);
        assert!(matches!(
            run(vec![spanning.clone(), b.clone()], need),
            Err(MapError::Budget(_))
        ));
        let roomy = run(vec![spanning, b], need + (1 << 20)).unwrap();
        assert_eq!(roomy.len(), 2);
        assert_eq!(roomy[0], 0);
        assert!(roomy[1] > 0);
    }

    #[test]
    fn default_terrain_sampled_polygon_enforces_tin_point_budget() {
        // Default 7.0.1 terrain-sampled polygon on a flat plane: the thinned
        // profile has only a few points, yet many interior control points push
        // the TIN construction over a small allowance and must return Budget.
        let src = crate::terrain_profile::Plane {
            f: |_, _| 10.0,
            n: 100,
        };
        let mut p = poly(
            vec![[10.0, 10.0], [90.0, 10.0], [90.0, 90.0], [10.0, 90.0]],
            ElevationType::SetValue,
            0.0,
        );
        p.generate_boundary = true;
        let cps: Vec<ControlPoint> = (0..100)
            .map(|i| {
                cp(
                    15.0 + (i % 10) as f64 * 7.0,
                    15.0 + (i / 10) as f64 * 7.0,
                    12.0,
                )
            })
            .collect();
        let layer = poly_layer(vec![p], cps);
        let tight = crate::terrain_profile::TerrainSampler::new(vec![&src], None, 64 * 1024);
        let mut v = vec![0.0_f32; 100 * 100];
        let err = apply_sampled(
            std::slice::from_ref(&layer),
            &grid(),
            &mut v,
            RasVersion::V7_0_1,
            Some(&tight),
        )
        .unwrap_err();
        assert!(matches!(err, MapError::Budget(_)), "{err}");
        let roomy = crate::terrain_profile::TerrainSampler::new(vec![&src], None, 1 << 20);
        apply_sampled(&[layer], &grid(), &mut v, RasVersion::V7_0_1, Some(&roomy)).unwrap();
        assert!(v[50 * 100 + 50] >= 10.0);
    }

    #[test]
    fn stored_profile_polygon_tins_debit_retained_budget() {
        // Two tiles across (x = 0..256 and 256..512). Many stored-profile
        // polygons spanning the tile seam keep all of their TINs cached while
        // tile (0, 0) draws and must refuse with Budget when the allowance is
        // exceeded, while the same count confined to tile (0, 0) releases each
        // TIN after its draw and fits.
        let g = Grid {
            origin_x: 0.0,
            origin_y: 100.0,
            cell_size: 1.0,
            width: 512,
            height: 100,
        };
        let make_poly = |x0: f64, x1: f64, z: f64| {
            let mut p = poly(
                vec![[x0, 20.0], [x1, 20.0], [x1, 80.0], [x0, 80.0]],
                ElevationType::SetValue,
                0.0,
            );
            p.generate_boundary = true;
            p.profile = vec![[0.0, z], [100.0, z + 1.0]];
            p
        };
        let seam: Vec<Polygon> = (0..40)
            .map(|i| {
                make_poly(
                    220.0 + (i % 5) as f64,
                    290.0 + (i % 5) as f64,
                    10.0 + i as f64,
                )
            })
            .collect();
        let single_tile: Vec<Polygon> = (0..40)
            .map(|i| {
                make_poly(
                    20.0 + (i % 5) as f64,
                    90.0 + (i % 5) as f64,
                    10.0 + i as f64,
                )
            })
            .collect();
        // Tight allowance: enough for one polygon's build, not 40 live TINs.
        let one_budget = 24 * 1024_u64;
        let mut v = vec![0.0_f32; 512 * 100];
        apply_version_with_budget(
            &[poly_layer(single_tile, Vec::new())],
            &g,
            &mut v,
            RasVersion::V7_0_1,
            Some(one_budget),
        )
        .unwrap();
        let mut v_seam = vec![0.0_f32; 512 * 100];
        let err = apply_version_with_budget(
            &[poly_layer(seam.clone(), Vec::new())],
            &g,
            &mut v_seam,
            RasVersion::V7_0_1,
            Some(one_budget),
        )
        .unwrap_err();
        assert!(matches!(err, MapError::Budget(_)), "{err}");
        // With room for all 40 live TINs, output matches unbounded bit-for-bit.
        let mut v_budgeted = vec![0.0_f32; 512 * 100];
        let mut v_unbounded = vec![0.0_f32; 512 * 100];
        apply_version_with_budget(
            &[poly_layer(seam.clone(), Vec::new())],
            &g,
            &mut v_budgeted,
            RasVersion::V7_0_1,
            Some(4 << 20),
        )
        .unwrap();
        apply_version(
            &[poly_layer(seam, Vec::new())],
            &g,
            &mut v_unbounded,
            RasVersion::V7_0_1,
        )
        .unwrap();
        assert_eq!(v_budgeted, v_unbounded);
    }
}
