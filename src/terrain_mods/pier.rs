//! Pier footprints measured against x86 HEC-RAS 6.6 and 7.0.1.
//! Geometry is in projected feet. The world-coordinate Float32 transform
//! selects the half ellipse. The ellipse equation uses the original Float64
//! pixel centre.

use super::{ElevationType, Grid, Rectangle, TILE, Tiles, bbox_of, invalid};
use crate::MapError;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pier {
    pub elevation_type: ElevationType,
    pub elevation: f64,
    pub center: [f64; 2],
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub rotation: f64,
    #[serde(default)]
    top: Option<Nose>,
    #[serde(default)]
    bottom: Option<Nose>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Nose {
    length: f64,
    kind: NoseKind,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum NoseKind {
    Ellipse,
    Triangle,
}

type Point = [f64; 2];
type Bounds = [f64; 4];

impl Pier {
    pub(crate) fn has_nose(&self) -> bool {
        self.top.is_some() || self.bottom.is_some()
    }

    fn rectangle(&self) -> Rectangle {
        Rectangle {
            elevation_type: self.elevation_type,
            elevation: self.elevation,
            center: self.center,
            width: self.width,
            height: self.height,
            rotation: self.rotation,
        }
    }

    pub(super) fn validate(&self, name: &str) -> Result<(), MapError> {
        self.rectangle().footprint(name)?;
        if self.has_nose() && !self.center.iter().all(|&coord| (coord as f32).is_finite()) {
            return Err(invalid(format!(
                "pier layer {name:?}: centre exceeds Float32 coordinates"
            )));
        }
        if self.top.iter().chain(&self.bottom).any(|nose| {
            !nose.length.is_finite() || nose.length <= 0.0 || !(nose.length as f32).is_finite()
        }) {
            return Err(invalid(format!("pier layer {name:?}: invalid nose length")));
        }
        Ok(())
    }

    /// The qualified rectangle rasterizer uses the same eight-vertex
    /// footprint and output-window clipping as a pier body.
    pub(super) fn draw_rectangle(
        rectangle: &Rectangle,
        grid: &Grid,
        tiles: &Tiles,
        name: &str,
        set: impl FnMut(usize, usize),
    ) -> Result<(), MapError> {
        Self {
            elevation_type: rectangle.elevation_type,
            elevation: rectangle.elevation,
            center: rectangle.center,
            width: rectangle.width,
            height: rectangle.height,
            rotation: rectangle.rotation,
            top: None,
            bottom: None,
        }
        .draw(grid, tiles, name, true, set)
    }

    pub(super) fn draw(
        &self,
        grid: &Grid,
        tiles: &Tiles,
        name: &str,
        native_body: bool,
        mut set: impl FnMut(usize, usize),
    ) -> Result<(), MapError> {
        if !self.has_nose() && !native_body {
            return self.rectangle().footprint(name)?.draw(tiles, name, set);
        }
        let [cx, cy] = self.center;
        let rx = self.width * 0.5;
        let hy = self.height * 0.5;
        let (left, right, bottom, top) = (cx - rx, cx + rx, cy - hy, cy + hy);
        let body = ring(self.center, [left, bottom, right, top], self.rotation);
        let caps = [
            self.top
                .map(|nose| Cap::new(body[1], rx, self.rotation, nose, true)),
            self.bottom
                .map(|nose| Cap::new(body[5], rx, self.rotation, nose, false)),
        ];
        let (mut low, mut high) = (bottom, top);
        for cap in caps.iter().flatten() {
            match (cap.upper, cap.shape) {
                (true, CapShape::Ellipse { ry, .. }) => {
                    low = low.min(top - ry);
                    high = high.max(top + ry);
                }
                (false, CapShape::Ellipse { ry, .. }) => {
                    low = low.min(bottom - ry);
                    high = high.max(bottom + ry);
                }
                (true, CapShape::Triangle { length, .. }) => high = high.max(top + 2.0 * length),
                (false, CapShape::Triangle { length, .. }) => low = low.min(bottom - 2.0 * length),
            }
        }
        let bounds = bounds_of(ring(self.center, [left, low, right, high], self.rotation));
        if !bounds.iter().all(|v| v.is_finite()) {
            return Err(invalid(format!(
                "pier layer {name:?}: invalid rotated extent"
            )));
        }
        let [row_start, row_end, col_start, col_end] = pixel_window(grid, bounds);
        for (ti, tj, tile, rows, cols) in tiles.over(bounds) {
            let tile_bounds = [
                tile.min_x,
                tile.max_y - rows as f64 * tile.cs,
                tile.min_x + cols as f64 * tile.cs,
                tile.max_y,
            ];
            let visible = caps
                .each_ref()
                .map(|cap| cap.as_ref().filter(|cap| overlaps(cap.bounds, tile_bounds)));
            let ellipse_transform = visible
                .iter()
                .flatten()
                .find_map(|cap| cap.half_transform());
            for row in row_start.max(ti * TILE)..row_end.min(ti * TILE + rows) {
                let y = tile.ccy((row - ti * TILE) as i64);
                for col in col_start.max(tj * TILE)..col_end.min(tj * TILE + cols) {
                    let x = tile.ccx((col - tj * TILE) as i64);
                    let point = [x, y];
                    if contains_ring(&body, point)
                        || visible
                            .iter()
                            .flatten()
                            .any(|cap| cap.contains(point, ellipse_transform))
                    {
                        set(row, col);
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct PointTransform {
    cos: f32,
    sin: f32,
    tx: f32,
    ty: f32,
}

impl PointTransform {
    fn new(angle: f64, [px, py]: Point) -> Self {
        let rad = angle as f32 * (std::f64::consts::PI / 180.0) as f32;
        let (s, c) = f64::from(rad).sin_cos();
        let (cos, sin, px, py) = (c as f32, s as f32, px as f32, py as f32);
        Self {
            cos,
            sin,
            tx: (-px * cos + py * sin) + px,
            ty: (-px * sin - py * cos) + py,
        }
    }

    fn rotate(self, [x, y]: Point) -> Point {
        let (x, y) = (x as f32, y as f32);
        let Self { cos, sin, tx, ty } = self;
        let (u, v) = if self.has_small_sine() {
            let scale = if cos > 0.0 { 1.0 } else { cos };
            (x * scale + tx, y * scale + ty)
        } else {
            ((x * cos - y * sin) + tx, (x * sin + y * cos) + ty)
        };
        [f64::from(u), f64::from(v)]
    }

    fn has_small_sine(self) -> bool {
        self.sin.abs() < f32::from_bits(0x3A1C_3FFE)
    }
}

pub(super) fn uses_small_sine_rotation(angle: f64) -> bool {
    PointTransform::new(-angle, [0.0, 0.0]).has_small_sine()
}

pub(super) fn ring(center: Point, [left, bottom, right, top]: Bounds, angle: f64) -> [Point; 8] {
    let mx = (left + right) * 0.5;
    let my = (bottom + top) * 0.5;
    let ring = [
        [left, top],
        [mx, top],
        [right, top],
        [right, my],
        [right, bottom],
        [mx, bottom],
        [left, bottom],
        [left, my],
    ];
    rotate_world_vertices(center, ring, angle)
}

pub(super) fn rotate_world_vertices<const N: usize>(
    center: Point,
    vertices: [Point; N],
    angle: f64,
) -> [Point; N] {
    if angle == 0.0 {
        return vertices;
    }
    let transform = PointTransform::new(-angle, [0.0, 0.0]);
    vertices.map(|point| rotate_offset(transform, center, point))
}

fn rotate_offset(transform: PointTransform, [cx, cy]: Point, [x, y]: Point) -> Point {
    let [u, v] = transform.rotate([x - cx, y - cy]);
    [u + cx, v + cy]
}

pub(super) fn pixel_window(grid: &Grid, bounds: Bounds) -> [usize; 4] {
    let cell = grid.cell_size;
    let col_start = ((bounds[0] - grid.origin_x) / cell).floor().max(0.0) as usize;
    let col_end =
        (((bounds[2] - grid.origin_x) / cell).floor() + 1.0).clamp(0.0, grid.width as f64) as usize;
    let row_start = ((grid.origin_y - bounds[3]) / cell).floor().max(0.0) as usize;
    let row_end = (((grid.origin_y - bounds[1]) / cell).floor() + 1.0)
        .clamp(0.0, grid.height as f64) as usize;
    [row_start, row_end, col_start, col_end]
}

fn bounds_of(points: [Point; 8]) -> Bounds {
    bbox_of(points.into_iter().map(|[x, y]| (x, y)))
}

fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

pub(super) fn contains_ring(vertices: &[Point; 8], [x, y]: Point) -> bool {
    let mut inside = false;
    for (i, &[ax, ay]) in vertices.iter().enumerate() {
        let [bx, by] = vertices[(i + 1) % 8];
        if ax.min(bx) <= x && x < ax.max(bx) {
            let weight = (bx - x) / (bx - ax);
            inside ^= y > ay * weight + by * (1.0 - weight);
        }
    }
    inside
}

struct Cap {
    center: Point,
    upper: bool,
    bounds: Bounds,
    shape: CapShape,
}

#[derive(Clone, Copy)]
enum CapShape {
    Ellipse {
        rx: f64,
        ry: f64,
        sin: f64,
        cos: f64,
        half: PointTransform,
    },
    Triangle {
        length: f64,
        vertices: [Point; 3],
    },
}

impl Cap {
    fn new(center: Point, radius: f64, angle: f64, nose: Nose, upper: bool) -> Self {
        let [x, y] = center;
        let (left, right) = (x - radius, x + radius);
        let length = nose.length;
        let (shape, ring_y, ring_angle) = match nose.kind {
            NoseKind::Ellipse => {
                let r = -angle * std::f64::consts::PI / 180.0;
                let (sin, cos) = r.sin_cos();
                let shape = CapShape::Ellipse {
                    rx: radius,
                    ry: length,
                    sin,
                    cos,
                    half: PointTransform::new(angle, center),
                };
                let ends = if upper {
                    [y, y + length]
                } else {
                    [y - length, y]
                };
                (shape, ends, angle)
            }
            NoseKind::Triangle => {
                let triangle_angle = if upper {
                    angle
                } else {
                    (angle + 180.0) % 360.0
                };
                let high = y + 2.0 * length;
                let transform = PointTransform::new(-triangle_angle, [0.0, 0.0]);
                let vertices = [[left, y], [right, y], [(left + right) * 0.5, high]]
                    .map(|point| rotate_offset(transform, center, point));
                (
                    CapShape::Triangle { length, vertices },
                    [y, high],
                    triangle_angle,
                )
            }
        };
        let bounds = bounds_of(ring(
            center,
            [left, ring_y[0], right, ring_y[1]],
            ring_angle,
        ));
        Self {
            center,
            upper,
            bounds,
            shape,
        }
    }

    fn half_transform(&self) -> Option<PointTransform> {
        match self.shape {
            CapShape::Ellipse { half, .. } => Some(half),
            CapShape::Triangle { .. } => None,
        }
    }

    fn contains(&self, point: Point, ellipse_transform: Option<PointTransform>) -> bool {
        match self.shape {
            CapShape::Ellipse {
                rx, ry, sin, cos, ..
            } => {
                let [cx, cy] = self.center;
                let [_, y] = ellipse_transform
                    .expect("visible ellipse supplies a transform")
                    .rotate(point);
                if (self.upper && y < cy) || (!self.upper && y > cy) {
                    return false;
                }
                let (dx, dy) = (point[0] - cx, point[1] - cy);
                if rx == ry {
                    return (dx * dx + dy * dy).sqrt() <= rx;
                }
                let u = cos * dx + sin * dy;
                let v = sin * dx - cos * dy;
                u * u / (rx * rx) + v * v / (ry * ry) <= 1.0
            }
            CapShape::Triangle {
                vertices: [[ax, ay], [bx, by], [dx, dy]],
                ..
            } => {
                let (t0, t1, t2, t3) = (by - dy, ax - dx, dx - bx, ay - dy);
                let denominator = t0 * t1 + t2 * t3;
                let (x, y) = (point[0] - dx, point[1] - dy);
                let a = (t0 * x + t2 * y) / denominator;
                let b = (t1 * y - t3 * x) / denominator;
                [a, b, (1.0 - a) - b]
                    .into_iter()
                    .all(|w| (-1e-6..=1.0 + 1e-6).contains(&w))
            }
        }
    }
}
