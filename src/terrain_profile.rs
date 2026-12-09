//! RAS Mapper's unmodified terrain profiler and point sampler, used where a
//! terrain modification takes its elevations from the terrain itself:
//!
//! * a polygon with boundary elevations, no stored perimeter profile and no
//!   perimeter control point samples its perimeter
//!   (`TerrainLayer.ComputeProfiles([perimeter], 0.01, doObstructions =
//!   false)`, see [`TerrainSampler::profile`]);
//! * a ground line with an empty profile in a layer without control points
//!   takes the terrain at its two end vertices
//!   (`ComputePointElevations(useObstructions = false)`, see
//!   [`TerrainSampler::point`]).
//!
//! The rule follows the prose description of RasMapperLib 7.0.1's terrain
//! profiler in an interoperability study (no vendor code used or copied).
//! The kernels below are ported from ras-commander-fast-preprocess
//! (MIT; `crates/ras-preprocess-core/src/face_profile.rs` and
//! `crates/ras-preprocess-stage4/src/stage1.rs`), whose Stage 1 port of the
//! same profiler was derived from native 7.0.1 outputs and is bitwise on its
//! fixtures. Differences from that port: the source cells come from the
//! source TIFFs and level-0 masks this crate already reads (the terrain HDF's
//! level-0 tiles hold the same cells), and `Math.Pow` is Rust's `powf`.
//!
//! Profiler, per polyline:
//! 1. per source in priority order, the polyline's segments are binned to the
//!    source's render-block tiles in first-touch order; per tile and segment,
//!    the end points inside the tile are sampled (four-triangle rule,
//!    binary32) and the segment's crossings with the eight edges of every
//!    valid render block it passes (four spokes from the block centre, four
//!    sides; binary64 along the edge) are added; each piece is sorted by
//!    station (.NET introsort) and thinned (Douglas-Peucker at the filter
//!    tolerance); the pieces are appended in tile order;
//! 2. the stored stitch TIN's profile (tolerance 0) is appended and the
//!    profile sorted;
//! 3. sort; the polyline length and station 0 are appended when missing by
//!    more than 0.001; sort; thin at the filter tolerance.
//!
//! Point sampler: the first source (priority order) whose render block
//! holding the point is valid answers (four-triangle rule, binary32); else
//! the stored stitch TIN (barycentric, first triangle of its bin that
//! contains the point); else no data.

/// One profile point: `(station, elevation)`, binary32.
pub(crate) type Pt = (f32, f32);

/// A source's render-block tile grid: the level-0 tile grid shifted half a
/// cell east and south, `tiles_x` x `tiles_y` tiles of 256 x 256 blocks;
/// `max_x` = `min_x + tiles_x * 256 * cell`, `min_y` likewise.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TileLattice {
    pub min_x: f64,
    pub max_x: f64,
    pub min_y: f64,
    pub max_y: f64,
    pub tiles_x: usize,
    pub tiles_y: usize,
}

/// Render-block corners of one source, by global block row and column.
pub(crate) trait Blocks: Sync {
    /// The source's render-block tile grid.
    fn tiles(&self) -> TileLattice;
    /// Corners a (top-left), b (top-right), c (bottom-right), d (bottom-left)
    /// of block (`row`, `col`) when its level-0 mask bit 0 is set and all
    /// four cells are valid.
    fn corners(&self, row: i64, col: i64) -> Option<[f32; 4]>;
}

/// A raster geometry with RAS Mapper's recomputed cell size.
#[derive(Clone, Copy, Debug)]
struct RGrid {
    rows: i32,
    cols: i32,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    cs: f64,
}

fn floor_index(v: f64) -> i32 {
    let f = v.floor();
    if f >= 2147483647.0 {
        i32::MAX
    } else if f <= -2147483648.0 {
        i32::MIN
    } else {
        f as i32
    }
}

impl RGrid {
    fn new(rows: i32, cols: i32, max_x: f64, min_x: f64, max_y: f64, min_y: f64) -> Self {
        let cs = ((max_x - min_x) / cols as f64).max((max_y - min_y) / rows as f64);
        RGrid {
            rows,
            cols,
            min_x,
            max_x,
            min_y,
            max_y,
            cs,
        }
    }

    /// `RasterM.ComputeRasterM`: at most `n` square cells centred on the box,
    /// padded by 1%.
    fn fit(n: i32, max_x: f64, min_x: f64, max_y: f64, min_y: f64) -> Self {
        let (mut max_x, mut min_x, mut max_y, mut min_y) = (max_x, min_x, max_y, min_y);
        let mut n = n as i64;
        if max_x == min_x && max_y == min_y {
            n = 1;
        }
        let widen = |hi: &mut f64, lo: &mut f64| {
            if *hi == *lo {
                if *hi == 0.0 {
                    *hi += 0.01;
                    *lo -= 0.01;
                } else if *hi > 0.0 {
                    *hi *= 1.01;
                    *lo *= 0.99;
                } else {
                    *hi *= 0.99;
                    *lo *= 1.01;
                }
            }
        };
        widen(&mut max_x, &mut min_x);
        widen(&mut max_y, &mut min_y);
        let (w, h) = (max_x - min_x, max_y - min_y);
        let aspect = w / h;
        let (rows, cols) = if n <= 1 {
            (1, 1)
        } else {
            let s = (n as f64 / aspect).sqrt();
            let (c, r) = ((s * aspect).floor() as i64, s.floor() as i64);
            if r == 0 {
                (1, n)
            } else if c == 0 {
                (n, 1)
            } else {
                (r, c)
            }
        };
        let size = (h / rows as f64).max(w / cols as f64) * 1.01;
        let (cx, cy) = (min_x + 0.5 * w, min_y + 0.5 * h);
        let (hw, hh) = (0.5 * cols as f64 * size, 0.5 * rows as f64 * size);
        RGrid::new(rows as i32, cols as i32, cx + hw, cx - hw, cy + hh, cy - hh)
    }

    fn row(&self, y: f64) -> i32 {
        floor_index((self.max_y - y) / self.cs)
    }
    fn col(&self, x: f64) -> i32 {
        floor_index((x - self.min_x) / self.cs)
    }
    fn cell_min_x(&self, c: i32) -> f64 {
        self.min_x + self.cs * c as f64
    }
    fn cell_max_x(&self, c: i32) -> f64 {
        self.min_x + self.cs * (c + 1) as f64
    }
    fn cell_center_x(&self, c: i32) -> f64 {
        self.min_x + self.cs * (c as f64 + 0.5)
    }
    fn cell_max_y(&self, r: i32) -> f64 {
        self.max_y - self.cs * r as f64
    }
    fn cell_min_y(&self, r: i32) -> f64 {
        self.max_y - self.cs * (r + 1) as f64
    }
    fn cell_center_y(&self, r: i32) -> f64 {
        self.max_y - self.cs * (r as f64 + 0.5)
    }
    fn subgrid(&self, r: i32, c: i32, n: i32) -> RGrid {
        RGrid::new(
            n,
            n,
            self.cell_max_x(c),
            self.cell_min_x(c),
            self.cell_max_y(r),
            self.cell_min_y(r),
        )
    }
    fn col_frac(&self, x: f64) -> (i32, f32) {
        let c = self.col(x);
        let f = ((x - self.cell_min_x(c)) / self.cs) as f32;
        if c < 0 {
            (0, 0.0)
        } else if c >= self.cols {
            (self.cols - 1, 1.0)
        } else {
            (c, f)
        }
    }
    fn row_frac(&self, y: f64) -> (i32, f32) {
        let r = self.row(y);
        let f = ((self.cell_max_y(r) - y) / self.cs) as f32;
        if r < 0 {
            (0, 0.0)
        } else if r >= self.rows {
            (self.rows - 1, 1.0)
        } else {
            (r, f)
        }
    }
    fn roughly_contains(&self, x: f64, y: f64, tol: f64) -> bool {
        !(x < self.min_x - tol
            || x > self.max_x + tol
            || y < self.min_y - tol
            || y > self.max_y + tol)
    }
    fn cell_count(&self) -> usize {
        self.rows as usize * self.cols as usize
    }
}

/// `SegmentM` with binary64 ends.
#[derive(Clone, Copy, Debug)]
struct Seg {
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
}

impl Seg {
    /// `Pow(Pow(dx, 2) + Pow(dy, 2), 0.5)`.
    fn length(&self) -> f64 {
        let (dx, dy) = (self.ax - self.bx, self.ay - self.by);
        (dx.powf(2.0) + dy.powf(2.0)).powf(0.5)
    }
    fn mbr_overlaps(&self, min_x: f64, max_x: f64, min_y: f64, max_y: f64) -> bool {
        !(self.ax.max(self.bx) < min_x
            || self.ax.min(self.bx) > max_x
            || self.ay.min(self.by) > max_y
            || self.ay.max(self.by) < min_y)
    }
    /// Liang-Barsky clip in place; false when the segment misses the extent.
    fn clip(&mut self, min_x: f64, max_x: f64, min_y: f64, max_y: f64) -> bool {
        if !self.mbr_overlaps(min_x, max_x, min_y, max_y) {
            return false;
        }
        fn par(p: f64, q: f64, t0: &mut f64, t1: &mut f64) -> bool {
            if p < 0.0 {
                let r = q / p;
                if r > *t1 {
                    return false;
                }
                if r > *t0 {
                    *t0 = r;
                }
            } else if p > 0.0 {
                let r = q / p;
                if r < *t0 {
                    return false;
                }
                if r < *t1 {
                    *t1 = r;
                }
            } else if q < 0.0 {
                return false;
            }
            true
        }
        let (mut t0, mut t1) = (0.0, 1.0);
        let (dx, dy) = (self.bx - self.ax, self.by - self.ay);
        if par(-dx, self.ax - min_x, &mut t0, &mut t1)
            && par(dx, max_x - self.ax, &mut t0, &mut t1)
            && par(-dy, self.ay - min_y, &mut t0, &mut t1)
            && par(dy, max_y - self.ay, &mut t0, &mut t1)
        {
            if t1 < 1.0 {
                self.bx = self.ax + t1 * dx;
                self.by = self.ay + t1 * dy;
            }
            if t0 > 0.0 {
                self.ax += t0 * dx;
                self.ay += t0 * dy;
            }
            return true;
        }
        false
    }
}

/// `SegmentM.Intersects` (epsilon 1e-6): `(t1, t2, x, y)`, x and y from the
/// unclamped `t1`.
fn intersect(s: &Seg, e: &Seg, eps: f64) -> Option<(f64, f64, f64, f64)> {
    if s.ax.max(s.bx) + eps < e.ax.min(e.bx)
        || s.ax.min(s.bx) - eps > e.ax.max(e.bx)
        || s.ay.min(s.by) - eps > e.ay.max(e.by)
        || s.ay.max(s.by) + eps < e.ay.min(e.by)
    {
        return None;
    }
    let (n1, n2) = (s.bx - s.ax, s.by - s.ay);
    let (n3, n4) = (e.bx - e.ax, e.by - e.ay);
    let det = n4 * n1 - n3 * n2;
    if det == 0.0 {
        return None;
    }
    let (n6, n7) = (s.ay - e.ay, s.ax - e.ax);
    let t1 = (n3 * n6 - n4 * n7) / det;
    let t2 = (n1 * n6 - n2 * n7) / det;
    let (x, y) = (s.ax + t1 * n1, s.ay + t1 * n2);
    if (0.0..=1.0).contains(&t1) && (0.0..=1.0).contains(&t2) {
        return Some((t1, t2, x, y));
    }
    if t1 > -eps && t1 < 1.0 + eps && t2 > -eps && t2 < 1.0 + eps {
        return Some((t1.clamp(0.0, 1.0), t2.clamp(0.0, 1.0), x, y));
    }
    None
}

/// `RasterizeSegment.ComputeCells`: the cells a segment passes, A to B.
fn try_rasterize_segment(
    g: &RGrid,
    seg: &Seg,
    tol: f64,
    mut visit: impl FnMut(i32, i32) -> Result<(), crate::MapError>,
) -> Result<(), crate::MapError> {
    let mut s = *seg;
    if (!g.roughly_contains(s.ax, s.ay, tol) || !g.roughly_contains(s.bx, s.by, tol))
        && !s.clip(g.min_x, g.max_x, g.min_y, g.max_y)
    {
        return Ok(());
    }
    let clamp = |v: i32, n: i32| {
        if v < 0 {
            0
        } else if v == n {
            n - 1
        } else {
            v
        }
    };
    let (r0, c0) = (clamp(g.row(s.ay), g.rows), clamp(g.col(s.ax), g.cols));
    let (r1, c1) = (clamp(g.row(s.by), g.rows), clamp(g.col(s.bx), g.cols));
    let (dc, dr) = (c1 - c0, r1 - r0);
    let (dx, dy) = (s.bx - s.ax, s.by - s.ay);
    if dc == 0 && dr == 0 {
        return visit(r0, c0);
    }
    if dc == 0 {
        let mut i = r0;
        loop {
            visit(i, c0)?;
            if i == r1 {
                return Ok(());
            }
            i += dr.signum();
        }
    }
    if dr == 0 {
        let mut j = c0;
        loop {
            visit(r0, j)?;
            if j == c1 {
                return Ok(());
            }
            j += dc.signum();
        }
    }
    let (mut c, mut r) = (c0, r0);
    visit(r, c)?;
    while !(c == c1 && r == r1) {
        let ty = if dr > 0 {
            (g.cell_min_y(r) - s.ay) / dy
        } else {
            (g.cell_max_y(r) - s.ay) / dy
        };
        let tx = if dc > 0 {
            (g.cell_max_x(c) - s.ax) / dx
        } else {
            (g.cell_min_x(c) - s.ax) / dx
        };
        let row_left = if dr > 0 { r < r1 } else { r > r1 };
        if (ty < tx && row_left) || c == c1 {
            r += dr.signum();
        } else {
            c += dc.signum();
        }
        visit(r, c)?;
    }
    Ok(())
}

/// `RenderBlock.Interpolate` in binary32; `e2` = (a + b + c + d) * 0.5.
fn interpolate(k: [f32; 4], e2: f32, xf: f32, yf: f32) -> f32 {
    let [a, b, c, d] = k;
    let ny = 1.0_f32 - yf;
    if xf > yf {
        if xf < ny {
            return a + (b - a) * xf + (e2 - (a + b)) * yf;
        }
        return b + (e2 - (b + c)) * (1.0_f32 - xf) + (c - b) * yf;
    }
    if xf > ny {
        return d + (c - d) * xf + (e2 - (c + d)) * ny;
    }
    a + (e2 - (d + a)) * xf + (d - a) * yf
}

/// One source tile: the 256 x 256 render-block grid and its global offset.
struct TileRef<'a> {
    src: &'a dyn Blocks,
    grid: RGrid,
    row0: i64,
    col0: i64,
}

impl TileRef<'_> {
    fn corners(&self, r: i32, c: i32) -> Option<([f32; 4], f32)> {
        let k = self
            .src
            .corners(self.row0 + r as i64, self.col0 + c as i64)?;
        Some((k, (k[0] + k[1] + k[2] + k[3]) * 0.5_f32))
    }

    fn point(&self, x: f64, y: f64) -> Option<f32> {
        let (c, xf) = self.grid.col_frac(x);
        let (r, yf) = self.grid.row_frac(y);
        self.corners(r, c).map(|(k, e2)| interpolate(k, e2, xf, yf))
    }

    /// `ComputeProfilesOnTile` for one segment, unsorted, native order.
    #[allow(clippy::too_many_arguments)]
    fn sample(
        &self,
        seg: &Seg,
        len: f64,
        start: f64,
        out: &mut Vec<Pt>,
        used: u64,
        budget: u64,
        with_filter: bool,
    ) -> Result<(), crate::MapError> {
        const TOL: f64 = 1e-7;
        let g = &self.grid;
        if g.roughly_contains(seg.ax, seg.ay, TOL)
            && let Some(z) = self.point(seg.ax, seg.ay)
        {
            try_push_pt(out, (start as f32, z), used, budget, with_filter)?;
        }
        if g.roughly_contains(seg.bx, seg.by, TOL)
            && let Some(z) = self.point(seg.bx, seg.by)
        {
            try_push_pt(out, ((start + len) as f32, z), used, budget, with_filter)?;
        }
        try_rasterize_segment(g, seg, TOL, |r, c| {
            let Some((k, e2)) = self.corners(r, c) else {
                return Ok(());
            };
            let (x0, x1) = (g.cell_min_x(c), g.cell_max_x(c));
            let (y1, y0) = (g.cell_max_y(r), g.cell_min_y(r));
            let pa = (x0, y1, k[0] as f64);
            let pb = (x1, y1, k[1] as f64);
            let pc = (x1, y0, k[2] as f64);
            let pd = (x0, y0, k[3] as f64);
            let pe = (g.cell_center_x(c), g.cell_center_y(r), e2 as f64 * 0.5);
            for (p, q) in [
                (pe, pa),
                (pe, pb),
                (pe, pc),
                (pe, pd),
                (pa, pb),
                (pb, pc),
                (pc, pd),
                (pd, pa),
            ] {
                let e = Seg {
                    ax: p.0,
                    ay: p.1,
                    bx: q.0,
                    by: q.1,
                };
                if let Some((t1, t2, _, _)) = intersect(seg, &e, 1e-6) {
                    try_push_pt(
                        out,
                        ((start + len * t1) as f32, (p.2 + (q.2 - p.2) * t2) as f32),
                        used,
                        budget,
                        with_filter,
                    )?;
                }
            }
            Ok(())
        })
    }
}

// --- .NET List<Point2D>.Sort(CompareX) (introsort) ---------------------------

fn cmp_x(a: &Pt, b: &Pt) -> i32 {
    if a.0 < b.0 {
        -1
    } else if a.0 == b.0 {
        0
    } else {
        1
    }
}

fn swap_if_greater(k: &mut [Pt], a: usize, b: usize) {
    if a != b && cmp_x(&k[a], &k[b]) > 0 {
        k.swap(a, b);
    }
}

fn floor_log2(mut n: usize) -> i32 {
    let mut r = 0;
    while n >= 1 {
        r += 1;
        n /= 2;
    }
    r
}

/// `capacity` is the list's backing-array length (sets the depth limit).
pub(crate) fn sort_by_station(k: &mut [Pt], capacity: usize) {
    if k.len() < 2 {
        return;
    }
    let hi = k.len() as isize - 1;
    intro_sort(k, 0, hi, 2 * floor_log2(capacity.max(k.len())));
}

fn intro_sort(k: &mut [Pt], lo: isize, mut hi: isize, mut depth: i32) {
    while hi > lo {
        let size = hi - lo + 1;
        if size <= 16 {
            let (l, h) = (lo as usize, hi as usize);
            match size {
                1 => {}
                2 => swap_if_greater(k, l, h),
                3 => {
                    swap_if_greater(k, l, h - 1);
                    swap_if_greater(k, l, h);
                    swap_if_greater(k, h - 1, h);
                }
                _ => insertion_sort(k, l, h),
            }
            return;
        }
        if depth == 0 {
            heapsort(k, lo as usize, hi as usize);
            return;
        }
        depth -= 1;
        let p = partition(k, lo as usize, hi as usize) as isize;
        intro_sort(k, p + 1, hi, depth);
        hi = p - 1;
    }
}

fn partition(k: &mut [Pt], lo: usize, hi: usize) -> usize {
    let mid = lo + ((hi - lo) >> 1);
    swap_if_greater(k, lo, mid);
    swap_if_greater(k, lo, hi);
    swap_if_greater(k, mid, hi);
    let pivot = k[mid];
    k.swap(mid, hi - 1);
    let (mut left, mut right) = (lo, hi - 1);
    while left < right {
        left += 1;
        while cmp_x(&k[left], &pivot) < 0 {
            left += 1;
        }
        right -= 1;
        while cmp_x(&pivot, &k[right]) < 0 {
            right -= 1;
        }
        if left >= right {
            break;
        }
        k.swap(left, right);
    }
    k.swap(left, hi - 1);
    left
}

fn insertion_sort(k: &mut [Pt], lo: usize, hi: usize) {
    for i in lo..hi {
        let t = k[i + 1];
        let mut j = i as isize;
        while j >= lo as isize && cmp_x(&t, &k[j as usize]) < 0 {
            k[j as usize + 1] = k[j as usize];
            j -= 1;
        }
        k[(j + 1) as usize] = t;
    }
}

fn heapsort(k: &mut [Pt], lo: usize, hi: usize) {
    let n = hi - lo + 1;
    let mut i = n >> 1;
    while i >= 1 {
        down_heap(k, i, n, lo);
        i -= 1;
    }
    let mut i = n;
    while i > 1 {
        k.swap(lo, lo + i - 1);
        down_heap(k, 1, i - 1, lo);
        i -= 1;
    }
}

fn down_heap(k: &mut [Pt], mut i: usize, n: usize, lo: usize) {
    let d = k[lo + i - 1];
    while i <= n >> 1 {
        let mut child = 2 * i;
        if child < n && cmp_x(&k[lo + child - 1], &k[lo + child]) < 0 {
            child += 1;
        }
        if cmp_x(&d, &k[lo + child - 1]) >= 0 {
            break;
        }
        k[lo + i - 1] = k[lo + child - 1];
        i = child;
    }
    k[lo + i - 1] = d;
}

/// Capacity a .NET list reaches after `len` single appends.
fn grown_capacity(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let mut c = 4;
    while c < len {
        c *= 2;
    }
    c
}

/// `List<T>.AddRange` capacity growth.
fn add_range_capacity(cap: usize, size: usize, count: usize) -> usize {
    let min = size + count;
    if count == 0 || cap >= min {
        return cap;
    }
    let n = if cap == 0 { 4 } else { cap * 2 };
    n.max(min)
}

// --- Douglas-Peucker (Point2DCollection.FilterKeepList) ----------------------

fn dp(p: &[Pt], first: usize, last: usize, tol: f32, keep: &mut Vec<usize>) {
    let mut pending = vec![(first, last)];
    while let Some((first, last)) = pending.pop() {
        if last - first <= 1 {
            continue;
        }
        let (f, l) = (p[first], p[last]);
        let base = (((l.0 - f.0) as f64).powf(2.0) + ((l.1 - f.1) as f64).powf(2.0)).sqrt() as f32;
        let (mut dmax, mut imax) = (0.0_f32, 0);
        let (f0, f1, l0, l1) = (f.0 as f64, f.1 as f64, l.0 as f64, l.1 as f64);
        for (i, q) in p.iter().enumerate().take(last).skip(first + 1) {
            let (q0, q1) = (q.0 as f64, q.1 as f64);
            let a2 = f0 * l1 + l0 * q1 + q0 * f1 - l0 * f1 - q0 * l1 - f0 * q1;
            let d = (a2.abs() / base as f64) as f32;
            if d > dmax {
                dmax = d;
                imax = i;
            }
        }
        if dmax > tol {
            keep.push(imax);
            // Push the wider sub-interval first so the smaller one pops first,
            // bounding `pending` to O(log len) entries.
            if imax - first >= last - imax {
                pending.push((first, imax));
                pending.push((imax, last));
            } else {
                pending.push((imax, last));
                pending.push((first, imax));
            }
        }
    }
}

/// `Profile.Filter(tol)`: Douglas-Peucker, first and last kept; binary32
/// points, cross product in binary64 (as `terrain_mods::profile_filter`).
pub(crate) fn filter(p: &[Pt], tol: f32) -> Vec<Pt> {
    if p.is_empty() {
        return Vec::new();
    }
    let mut keep = vec![0];
    if p.len() > 1 {
        keep.push(p.len() - 1);
        dp(p, 0, p.len() - 1, tol, &mut keep);
    }
    keep.sort_unstable();
    keep.iter().map(|&i| p[i]).collect()
}

// --- Stored stitch TIN --------------------------------------------------------

/// `Terrain/Stitch TIN Points` / `Triangles` with RAS Mapper's spatial index.
pub(crate) struct StitchTin {
    points: Vec<[f64; 4]>,
    triangles: Vec<[i32; 3]>,
    extent: [f64; 4],
    index: RGrid,
    bins: Vec<Vec<u32>>,
}

/// `TriangleShape.Contains` (tolerance 0): barycentric weights.
fn barycentric(p0: [f64; 4], p1: [f64; 4], p2: [f64; 4], x: f64, y: f64) -> Option<[f64; 3]> {
    let n1 = p1[1] - p2[1];
    let n2 = p0[0] - p2[0];
    let n3 = p2[0] - p1[0];
    let n4 = p0[1] - p2[1];
    let n5 = n1 * n2 + n3 * n4;
    let (n6, n7) = (x - p2[0], y - p2[1]);
    let l0 = (n1 * n6 + n3 * n7) / n5;
    let l1 = (n2 * n7 - n4 * n6) / n5;
    let l2 = 1.0 - l0 - l1;
    (l0 >= 0.0 && l1 >= 0.0 && l2 >= 0.0 && l0 <= 1.0 && l1 <= 1.0 && l2 <= 1.0)
        .then_some([l0, l1, l2])
}

/// Why a stored stitch TIN was not indexed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StitchBuild {
    /// No points or no triangles: nothing to sample.
    Empty,
    /// A triangle index outside the points.
    BadIndex,
    /// The triangle index would exceed the allowance.
    Budget,
}

impl StitchTin {
    #[cfg(test)]
    pub(crate) fn new(points: Vec<[f64; 4]>, triangles: Vec<[i32; 3]>) -> Option<Self> {
        Self::build(points, triangles, u64::MAX).ok()
    }

    /// Indexes the TIN, refusing when the bin lists (counted before any is
    /// allocated) need more than `budget` bytes.
    pub(crate) fn build(
        points: Vec<[f64; 4]>,
        triangles: Vec<[i32; 3]>,
        budget: u64,
    ) -> Result<Self, StitchBuild> {
        if points.is_empty() || triangles.is_empty() {
            return Err(StitchBuild::Empty);
        }
        if triangles
            .iter()
            .flatten()
            .any(|&i| i < 0 || i as usize >= points.len())
        {
            return Err(StitchBuild::BadIndex);
        }
        let mut e = [f64::MAX, f64::MIN, f64::MAX, f64::MIN];
        for p in &points {
            e[0] = e[0].min(p[0]);
            e[1] = e[1].max(p[0]);
            e[2] = e[2].min(p[1]);
            e[3] = e[3].max(p[1]);
        }
        let n = ((triangles.len() as f64 / 32.0).round_ties_even() as i64).clamp(1, 4096) as i32;
        let index = RGrid::fit(n, e[1], e[0], e[3], e[2]);
        // The bin rows and columns of each triangle's box.
        let span = |tri: &[i32; 3]| {
            let xs = tri.map(|i| points[i as usize][0]);
            let ys = tri.map(|i| points[i as usize][1]);
            let (mnx, mxx) = (xs[0].min(xs[1]).min(xs[2]), xs[0].max(xs[1]).max(xs[2]));
            let (mny, mxy) = (ys[0].min(ys[1]).min(ys[2]), ys[0].max(ys[1]).max(ys[2]));
            let c0 = if mnx <= index.min_x {
                0
            } else {
                index.col(mnx)
            };
            let c1 = if mxx >= index.max_x {
                index.cols - 1
            } else {
                index.col(mxx)
            };
            let r1 = if mny <= index.min_y {
                index.rows - 1
            } else {
                index.row(mny)
            };
            let r0 = if mxy >= index.max_y {
                0
            } else {
                index.row(mxy)
            };
            (r0, r1, c0, c1)
        };
        let mut members = 0_u64;
        for tri in &triangles {
            let (r0, r1, c0, c1) = span(tri);
            let count = (r1 - r0 + 1).max(0) as u64 * (c1 - c0 + 1).max(0) as u64;
            members = members.saturating_add(count);
        }
        let bytes = (index.cell_count() as u64)
            .saturating_mul(size_of::<Vec<u32>>() as u64)
            .saturating_add(members.saturating_mul(4));
        if bytes > budget {
            return Err(StitchBuild::Budget);
        }
        let mut bins = vec![Vec::new(); index.cell_count()];
        for (t, tri) in triangles.iter().enumerate() {
            let (r0, r1, c0, c1) = span(tri);
            for r in r0..=r1 {
                for c in c0..=c1 {
                    bins[(c + r * index.cols) as usize].push(t as u32);
                }
            }
        }
        Ok(StitchTin {
            points,
            triangles,
            extent: e,
            index,
            bins,
        })
    }

    /// Bytes the TIN holds: its arrays and the triangle index.
    pub(crate) fn bytes(&self) -> u64 {
        let lists: u64 = self.bins.iter().map(|b| b.capacity() as u64 * 4).sum();
        (self.points.capacity() as u64 * size_of::<[f64; 4]>() as u64)
            .saturating_add(self.triangles.capacity() as u64 * size_of::<[i32; 3]>() as u64)
            .saturating_add(self.bins.capacity() as u64 * size_of::<Vec<u32>>() as u64)
            .saturating_add(lists)
    }

    fn z(&self, t: usize, x: f64, y: f64) -> Option<f64> {
        let [p0, p1, p2] = self.triangles[t].map(|i| self.points[i as usize]);
        let l = barycentric(p0, p1, p2, x, y)?;
        Some(p0[2] * l[0] + p1[2] * l[1] + p2[2] * l[2])
    }

    /// The first triangle (bin order) containing the point.
    fn point(&self, x: f64, y: f64) -> Option<f32> {
        let g = &self.index;
        if !g.roughly_contains(x, y, 0.0) {
            return None;
        }
        let (r, c) = (g.row(y).clamp(0, g.rows - 1), g.col(x).clamp(0, g.cols - 1));
        self.bins[(c + r * g.cols) as usize]
            .iter()
            .find_map(|&t| self.z(t as usize, x, y))
            .map(|z| z as f32)
    }

    /// `Tin.ComputeProfiles` with tolerance 0 along one polyline, bounded by
    /// `budget` (including space for the thinning buffers).
    fn profile(&self, segs: &[Seg], lens: &[f64], budget: u64) -> Result<Vec<Pt>, crate::MapError> {
        let [emnx, emxx, emny, emxy] = self.extent;
        let mut out = Vec::new();
        let mut start = 0.0;
        for (seg, &len) in segs.iter().zip(lens) {
            if seg.mbr_overlaps(emnx, emxx, emny, emxy) {
                try_rasterize_segment(&self.index, seg, 0.0, |r, c| {
                    for &t in &self.bins[(c + r * self.index.cols) as usize] {
                        let t = t as usize;
                        if let Some(z) = self.z(t, seg.ax, seg.ay) {
                            try_push_pt(&mut out, (start as f32, z as f32), 0, budget, true)?;
                        }
                        if let Some(z) = self.z(t, seg.bx, seg.by) {
                            try_push_pt(
                                &mut out,
                                ((start + len) as f32, z as f32),
                                0,
                                budget,
                                true,
                            )?;
                        }
                        let tri = self.triangles[t];
                        for (i0, i1) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
                            let (p, q) = (self.points[i0 as usize], self.points[i1 as usize]);
                            let e = Seg {
                                ax: p[0],
                                ay: p[1],
                                bx: q[0],
                                by: q[1],
                            };
                            if let Some((_, t2, x, y)) = intersect(seg, &e, 1e-6) {
                                let d = ((seg.ax - x).powf(2.0) + (seg.ay - y).powf(2.0)).sqrt();
                                try_push_pt(
                                    &mut out,
                                    ((start + d) as f32, (p[2] + t2 * (q[2] - p[2])) as f32),
                                    0,
                                    budget,
                                    true,
                                )?;
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            start += len;
        }
        if out.is_empty() {
            return Ok(out);
        }
        let cap = grown_capacity(out.len());
        sort_by_station(&mut out, cap);
        Ok(filter(&out, 0.0))
    }
}

// --- The sampler --------------------------------------------------------------

/// The unmodified terrain: sources in priority order and the stored stitch
/// TIN.
pub(crate) struct TerrainSampler<'a> {
    pub sources: Vec<&'a dyn Blocks>,
    pub stitch: Option<&'a StitchTin>,
    /// Bytes a profile may hold while it is collected (segment lists per
    /// source tile and samples). The whole line is profiled: samples outside
    /// an output crop can still decide elevations inside it.
    pub budget: u64,
    /// Whether the stitch TIN supplied any elevation.
    pub stitch_hit: std::sync::atomic::AtomicBool,
}

/// Bytes of one profile point, one segment, one (segment, start) entry of a
/// source tile's list, and one tile slot.
const PT_BYTES: u64 = size_of::<Pt>() as u64;
const SEG_BYTES: u64 = (size_of::<Seg>() + size_of::<f64>()) as u64;
const ENTRY_BYTES: u64 = size_of::<(usize, f64)>() as u64;
const SLOT_BYTES: u64 =
    (size_of::<(i32, Vec<(usize, f64)>)>() + 2 * size_of::<(i32, usize)>()) as u64;

fn profile_budget() -> crate::MapError {
    crate::MapError::Budget("terrain profiles exceed max_working_bytes".into())
}

fn next_vec_cap(len: usize) -> u64 {
    if len == 0 {
        0
    } else {
        (len as u64).next_power_of_two().max(4)
    }
}

fn vec_grow_cap(old_cap: usize, new_len: usize) -> u64 {
    if new_len <= old_cap {
        old_cap as u64
    } else {
        (old_cap as u64)
            .saturating_mul(2)
            .max(new_len as u64)
            .max(4)
    }
}

/// Worst-case extra bytes held simultaneously during `filter(p, tol)`
/// (`keep: Vec<usize>`, the explicit `dp` work list, and the collected output
/// `Vec<Pt>`), on top of `p`.
fn filter_peak_bytes(len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    let work_cap = next_vec_cap((usize::BITS - len.leading_zeros() + 2) as usize);
    next_vec_cap(len)
        .saturating_mul(size_of::<usize>() as u64)
        .saturating_add(work_cap.saturating_mul(size_of::<(usize, usize)>() as u64))
        .saturating_add((len as u64).saturating_mul(PT_BYTES))
}

/// Check buffer growth (and optional `filter` peak) against `budget - used`
/// before appending one point.
fn try_push_pt(
    out: &mut Vec<Pt>,
    pt: Pt,
    used: u64,
    budget: u64,
    with_filter: bool,
) -> Result<(), crate::MapError> {
    let new_len = out.len() + 1;
    let growing = new_len > out.capacity();
    let new_cap = vec_grow_cap(out.capacity(), new_len);
    let after = new_cap.saturating_mul(PT_BYTES);
    let peak_growth = if growing {
        after.saturating_add((out.capacity() as u64).saturating_mul(PT_BYTES))
    } else {
        after
    };
    let peak_filter = if with_filter {
        after.saturating_add(filter_peak_bytes(new_len))
    } else {
        after
    };
    if used.saturating_add(peak_growth.max(peak_filter)) > budget {
        return Err(profile_budget());
    }
    out.push(pt);
    Ok(())
}

/// Check peak bytes while `dst.extend(src)` runs (old + new `dst` allocation
/// on growth, plus `src` still live) against `budget - used`.
fn check_extend_pts(
    dst: &[Pt],
    dst_cap: usize,
    src_len: usize,
    src_cap: usize,
    used: u64,
    budget: u64,
) -> Result<(), crate::MapError> {
    let new_len = dst.len().saturating_add(src_len);
    let growing = new_len > dst_cap;
    let new_cap = vec_grow_cap(dst_cap, new_len);
    let dst_peak = new_cap.saturating_mul(PT_BYTES).saturating_add(if growing {
        (dst_cap as u64).saturating_mul(PT_BYTES)
    } else {
        0
    });
    let src_bytes = (src_cap as u64).saturating_mul(PT_BYTES);
    if used.saturating_add(dst_peak).saturating_add(src_bytes) > budget {
        return Err(profile_budget());
    }
    Ok(())
}

fn tile_grid(l: &TileLattice) -> RGrid {
    RGrid::new(
        l.tiles_y as i32,
        l.tiles_x as i32,
        l.max_x,
        l.min_x,
        l.max_y,
        l.min_y,
    )
}

impl<'a> TerrainSampler<'a> {
    pub(crate) fn new(
        sources: Vec<&'a dyn Blocks>,
        stitch: Option<&'a StitchTin>,
        budget: u64,
    ) -> Self {
        TerrainSampler {
            sources,
            stitch,
            budget,
            stitch_hit: Default::default(),
        }
    }

    /// Whether any elevation came from the stitch TIN.
    pub(crate) fn stitch_used(&self) -> bool {
        self.stitch_hit.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `TerrainLayer.ComputeProfiles([line], tol, doObstructions = false)`,
    /// within the sampler's allowance less `reserved` bytes held elsewhere.
    pub(crate) fn profile(
        &self,
        line: &[[f64; 2]],
        tol: f32,
        reserved: u64,
    ) -> Result<Vec<Pt>, crate::MapError> {
        let budget = self.budget.saturating_sub(reserved);
        let n_segs = line.len().saturating_sub(1);
        let segments = (n_segs as u64).saturating_mul(SEG_BYTES);
        if segments > budget {
            return Err(profile_budget());
        }
        let segs: Vec<Seg> = line
            .windows(2)
            .map(|w| Seg {
                ax: w[0][0],
                ay: w[0][1],
                bx: w[1][0],
                by: w[1][1],
            })
            .collect();
        let lens: Vec<f64> = segs.iter().map(Seg::length).collect();
        let total: f64 = lens.iter().sum();
        let mut prof: Vec<Pt> = Vec::new();
        let mut cap = 0;
        let thin = !tol.is_nan() && tol > 0.0;
        for src in &self.sources {
            let tiles = tile_grid(&src.tiles());
            let mut slot: std::collections::HashMap<i32, usize> = Default::default();
            let mut lists: Vec<(i32, Vec<(usize, f64)>)> = Vec::new();
            let mut entry_cap_bytes = 0_u64;
            let prof_bytes = (prof.capacity() as u64).saturating_mul(PT_BYTES);
            let max_index = tiles.cell_count() as i64 - 1;
            let mut start = 0.0;
            for (i, seg) in segs.iter().enumerate() {
                let mut s = *seg;
                if s.clip(tiles.min_x, tiles.max_x, tiles.min_y, tiles.max_y) {
                    try_rasterize_segment(&tiles, &s, 0.0, |r, c| {
                        let n = c + r * tiles.cols;
                        if n < 0 || n as i64 > max_index {
                            return Ok(());
                        }
                        let existing = slot.get(&n).copied();
                        let new_lists_cap = if existing.is_none() {
                            vec_grow_cap(lists.capacity(), lists.len() + 1)
                        } else {
                            lists.capacity() as u64
                        };
                        let (old_inner_cap, new_inner_cap) = match existing {
                            Some(k) => (
                                lists[k].1.capacity() as u64,
                                vec_grow_cap(lists[k].1.capacity(), lists[k].1.len() + 1),
                            ),
                            None => (0, 4),
                        };
                        let next_entry_cap_bytes = entry_cap_bytes
                            .saturating_sub(old_inner_cap.saturating_mul(ENTRY_BYTES))
                            .saturating_add(new_inner_cap.saturating_mul(ENTRY_BYTES));
                        let list_peak = new_lists_cap
                            .saturating_mul(SLOT_BYTES)
                            .saturating_add(next_entry_cap_bytes);
                        if segments
                            .saturating_add(prof_bytes)
                            .saturating_add(list_peak)
                            > budget
                        {
                            return Err(profile_budget());
                        }
                        let k = match existing {
                            Some(k) => k,
                            None => {
                                let k = lists.len();
                                slot.insert(n, k);
                                lists.push((n, Vec::new()));
                                k
                            }
                        };
                        let before_cap = lists[k].1.capacity() as u64;
                        lists[k].1.push((i, start));
                        let after_cap = lists[k].1.capacity() as u64;
                        entry_cap_bytes = entry_cap_bytes
                            .saturating_sub(before_cap.saturating_mul(ENTRY_BYTES))
                            .saturating_add(after_cap.saturating_mul(ENTRY_BYTES));
                        Ok(())
                    })?;
                }
                start += lens[i];
            }
            drop(slot);
            let list_bytes = (lists.capacity() as u64)
                .saturating_mul(size_of::<(i32, Vec<(usize, f64)>)>() as u64)
                .saturating_add(entry_cap_bytes);
            let base_used = segments
                .saturating_add(prof_bytes)
                .saturating_add(list_bytes);
            let mut add: Vec<Pt> = Vec::new();
            for (n, list) in &lists {
                let (r, c) = (n / tiles.cols, n % tiles.cols);
                let tile = TileRef {
                    src: *src,
                    grid: tiles.subgrid(r, c, 256),
                    row0: r as i64 * 256,
                    col0: c as i64 * 256,
                };
                for &(i, st) in list {
                    let mut piece = Vec::new();
                    let used_for_piece =
                        base_used.saturating_add((add.capacity() as u64).saturating_mul(PT_BYTES));
                    tile.sample(
                        &segs[i],
                        lens[i],
                        st,
                        &mut piece,
                        used_for_piece,
                        budget,
                        thin,
                    )?;
                    if piece.is_empty() {
                        continue;
                    }
                    let pc = grown_capacity(piece.len());
                    sort_by_station(&mut piece, pc);
                    if thin {
                        piece = filter(&piece, tol);
                    }
                    check_extend_pts(
                        &add,
                        add.capacity(),
                        piece.len(),
                        piece.capacity(),
                        base_used,
                        budget,
                    )?;
                    add.extend(piece);
                }
            }
            drop(lists);
            if !add.is_empty() {
                cap = add_range_capacity(cap, prof.len(), add.len());
                check_extend_pts(
                    &prof,
                    prof.capacity(),
                    add.len(),
                    add.capacity(),
                    segments,
                    budget,
                )?;
                prof.extend(add);
            }
        }
        if let Some(tin) = self.stitch {
            let prof_bytes = (prof.capacity() as u64).saturating_mul(PT_BYTES);
            let stitch_budget = budget.saturating_sub(segments.saturating_add(prof_bytes));
            let add = tin.profile(&segs, &lens, stitch_budget)?;
            if !add.is_empty() {
                self.stitch_hit
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                cap = add_range_capacity(cap, prof.len(), add.len());
                check_extend_pts(
                    &prof,
                    prof.capacity(),
                    add.len(),
                    add.capacity(),
                    segments,
                    budget,
                )?;
                prof.extend(add);
                sort_by_station(&mut prof, cap);
            }
        }
        drop(segs);
        drop(lens);
        // End stations, sort, thin.
        let mut cap = cap.max(prof.len());
        sort_by_station(&mut prof, cap);
        if !prof.is_empty() {
            let (first, last) = (prof[0], prof[prof.len() - 1]);
            if (last.0 as f64 - total).abs() > 0.001 {
                try_push_pt(&mut prof, (total as f32, last.1), 0, budget, thin)?;
            }
            if (first.0 as f64).abs() > 0.001 {
                try_push_pt(&mut prof, (0.0, first.1), 0, budget, thin)?;
            }
        }
        while cap < prof.len() {
            cap = if cap == 0 { 4 } else { cap * 2 };
        }
        sort_by_station(&mut prof, cap);
        if thin {
            let peak = (prof.capacity() as u64)
                .saturating_mul(PT_BYTES)
                .saturating_add(filter_peak_bytes(prof.len()));
            if peak > budget {
                return Err(profile_budget());
            }
            Ok(filter(&prof, tol))
        } else {
            Ok(prof)
        }
    }

    /// `ComputePointElevations(useObstructions = false)` at one point.
    pub(crate) fn point(&self, x: f64, y: f64) -> Option<f32> {
        for src in &self.sources {
            let tiles = tile_grid(&src.tiles());
            if !tiles.roughly_contains(x, y, 0.0) {
                continue;
            }
            let (r, c) = (tiles.row(y), tiles.col(x));
            if r < 0 || c < 0 || r >= tiles.rows || c >= tiles.cols {
                continue;
            }
            let tile = TileRef {
                src: *src,
                grid: tiles.subgrid(r, c, 256),
                row0: r as i64 * 256,
                col0: c as i64 * 256,
            };
            if let Some(z) = tile.point(x, y) {
                return Some(z);
            }
        }
        let z = self.stitch.and_then(|t| t.point(x, y));
        if z.is_some() {
            self.stitch_hit
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        z
    }
}

/// Test source: one tile of 1 ft cells from (0, `n`) down to (`n`, 0) with
/// `f(x, y)` at the cell centres, every block valid.
#[cfg(test)]
pub(crate) struct Plane {
    pub f: fn(f64, f64) -> f32,
    pub n: i64,
}

#[cfg(test)]
impl Blocks for Plane {
    fn tiles(&self) -> TileLattice {
        // The block grid starts half a cell inside the source extent.
        let (x, y) = (0.5, self.n as f64 - 0.5);
        TileLattice {
            min_x: x,
            max_x: x + 256.0,
            min_y: y - 256.0,
            max_y: y,
            tiles_x: 1,
            tiles_y: 1,
        }
    }
    fn corners(&self, row: i64, col: i64) -> Option<[f32; 4]> {
        if row < 0 || col < 0 || row + 1 >= self.n || col + 1 >= self.n {
            return None;
        }
        let v = |r: i64, c: i64| (self.f)(c as f64 + 0.5, self.n as f64 - r as f64 - 0.5);
        Some([
            v(row, col),
            v(row, col + 1),
            v(row + 1, col + 1),
            v(row + 1, col),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_profile_is_linear_and_thinned() {
        let src = Plane {
            f: |x, y| (x + 2.0 * y) as f32,
            n: 100,
        };
        let s = TerrainSampler::new(vec![&src], None, u64::MAX);
        let line = [[10.0, 10.0], [40.0, 10.0], [40.0, 50.0]];
        let p = s.profile(&line, 0.01, 0).unwrap();
        // A plane: the thinned profile keeps the ends and the bend only.
        assert_eq!(p.len(), 3, "{p:?}");
        assert_eq!(p[0], (0.0, 30.0));
        assert_eq!(p[1], (30.0, 60.0));
        assert_eq!(p[2], (70.0, 140.0));
        assert_eq!(s.point(20.25, 30.5), Some(81.25));
        assert!(!s.stitch_used());
    }

    #[test]
    fn profile_collection_is_bounded_by_the_allowance() {
        let src = Plane {
            f: |x, y| (x + 2.0 * y) as f32,
            n: 100,
        };
        let line = [[10.0, 10.0], [40.0, 10.0], [40.0, 50.0]];
        let full = TerrainSampler::new(vec![&src], None, u64::MAX)
            .profile(&line, 0.01, 0)
            .unwrap();
        // The segments alone exceed a 64-byte allowance.
        let tight = TerrainSampler::new(vec![&src], None, 64);
        assert!(matches!(
            tight.profile(&line, 0.01, 0),
            Err(crate::MapError::Budget(_))
        ));
        // Bytes reserved elsewhere count against the allowance.
        let roomy = TerrainSampler::new(vec![&src], None, 1 << 20);
        assert_eq!(roomy.profile(&line, 0.01, 0).unwrap(), full);
        assert!(matches!(
            roomy.profile(&line, 0.01, (1 << 20) - 64),
            Err(crate::MapError::Budget(_))
        ));
    }

    #[test]
    fn stitch_index_is_refused_over_its_allowance() {
        let points = vec![
            [100.0, 0.0, 1.0, 1.0],
            [200.0, 0.0, 3.0, 1.0],
            [100.0, 100.0, 1.0, 1.0],
        ];
        assert_eq!(
            StitchTin::build(points.clone(), vec![[0, 1, 2]], 8).err(),
            Some(StitchBuild::Budget)
        );
        assert!(StitchTin::build(points.clone(), vec![[0, 1, 2]], 1 << 10).is_ok());
        assert_eq!(
            StitchTin::build(points.clone(), Vec::new(), 1 << 10).err(),
            Some(StitchBuild::Empty)
        );
        assert_eq!(
            StitchTin::build(points, vec![[0, 1, 3]], 1 << 10).err(),
            Some(StitchBuild::BadIndex)
        );
    }

    #[test]
    fn invalid_blocks_fall_back_to_the_stitch_tin() {
        let src = Plane {
            f: |_, _| 5.0,
            n: 10,
        };
        let tin = StitchTin::new(
            vec![
                [100.0, 0.0, 1.0, 1.0],
                [200.0, 0.0, 3.0, 1.0],
                [100.0, 100.0, 1.0, 1.0],
            ],
            vec![[0, 1, 2]],
        )
        .unwrap();
        let s = TerrainSampler::new(vec![&src], Some(&tin), u64::MAX);
        assert_eq!(s.point(5.0, 5.0), Some(5.0));
        // The source covered the point: the stitch TIN was not consulted.
        assert!(!s.stitch_used());
        assert_eq!(s.point(500.0, 500.0), None);
        assert!(!s.stitch_used());
        assert_eq!(s.point(150.0, 10.0), Some(2.0));
        assert!(s.stitch_used());
        let s = TerrainSampler::new(vec![&src], Some(&tin), u64::MAX);
        let p = s.profile(&[[110.0, 10.0], [150.0, 10.0]], 0.01, 0).unwrap();
        assert!(s.stitch_used());
        assert_eq!(p.first(), Some(&(0.0, 1.2)));
        assert_eq!(p.last(), Some(&(40.0, 2.0)));
    }

    #[test]
    fn introsort_orders_and_keeps_small_ties() {
        let mut v: Vec<Pt> = vec![(1.0, 0.0), (0.0, 1.0), (1.0, 2.0), (0.0, 3.0)];
        sort_by_station(&mut v, 4);
        assert_eq!(v, vec![(0.0, 1.0), (0.0, 3.0), (1.0, 0.0), (1.0, 2.0)]);
    }

    #[test]
    fn raster_profile_peak_budget_covers_live_buffers_and_thinning() {
        // Wavy terrain so Douglas-Peucker keeps many points: the final
        // thinned profile alone is smaller than the peak held while `prof`,
        // `add`, and the thinning buffers coexist.
        let src = Plane {
            f: |x, y| ((x * 0.7).sin() * 5.0 + (y * 0.5).cos() * 3.0) as f32,
            n: 200,
        };
        let line = [[10.0, 10.0], [190.0, 10.0], [190.0, 190.0]];
        let full = TerrainSampler::new(vec![&src], None, u64::MAX)
            .profile(&line, 0.01, 0)
            .unwrap();
        assert!(full.len() > 100);
        // Enough for the final output vector alone, but not for simultaneous
        // piece/add/prof growth and thinning buffers.
        let output_only = (full.len() as u64) * PT_BYTES + 2 * SEG_BYTES + 256;
        assert!(matches!(
            TerrainSampler::new(vec![&src], None, output_only).profile(&line, 0.01, 0),
            Err(crate::MapError::Budget(_))
        ));
        // Find the exact passing threshold and verify the output is bit-exact.
        let (mut lo, mut hi) = (output_only, 1 << 20);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if TerrainSampler::new(vec![&src], None, mid)
                .profile(&line, 0.01, 0)
                .is_ok()
            {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        assert!(lo > output_only);
        assert_eq!(
            TerrainSampler::new(vec![&src], None, lo)
                .profile(&line, 0.01, 0)
                .unwrap(),
            full
        );
        assert!(matches!(
            TerrainSampler::new(vec![&src], None, lo - 1).profile(&line, 0.01, 0),
            Err(crate::MapError::Budget(_))
        ));
    }

    #[test]
    fn stitch_profile_enforces_budget_before_raw_sample_growth() {
        // 256 coplanar overlapping triangles over [0, 100] x [0, 100] at z = 5.
        // Thinning collapses the profile to 2 points (16 bytes), while the
        // raw sample pass pushes hundreds of duplicate points per bin.
        let pts = vec![
            [0.0, 0.0, 5.0, 1.0],
            [100.0, 0.0, 5.0, 1.0],
            [0.0, 100.0, 5.0, 1.0],
        ];
        let tris = vec![[0, 1, 2]; 256];
        let tin = StitchTin::new(pts, tris).unwrap();
        let line = [[10.0, 10.0], [50.0, 10.0], [50.0, 50.0], [10.0, 10.0]];
        let full_sampler = TerrainSampler::new(Vec::new(), Some(&tin), u64::MAX);
        let full = full_sampler.profile(&line, 0.01, 0).unwrap();
        assert!(full_sampler.stitch_used());
        assert_eq!(full.len(), 2);
        // Far larger than the 2-point thinned result, yet below the raw sample
        // peak: must return Budget before collecting all raw samples.
        let tight = TerrainSampler::new(Vec::new(), Some(&tin), 2048);
        assert!(matches!(
            tight.profile(&line, 0.01, 0),
            Err(crate::MapError::Budget(_))
        ));
        assert!(!tight.stitch_used());
    }

    #[test]
    fn filter_handles_deep_sawtooth_without_stack_overflow() {
        // Alternating points force one-sided splits at every step under tol 0:
        // iterative `dp` keeps every point even on a small thread stack.
        let saw: Vec<Pt> = (0..4_000)
            .map(|i| (i as f32, if i % 2 == 0 { 0.0 } else { 1.0 }))
            .collect();
        let expected = saw.clone();
        let out = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || filter(&saw, 0.0))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(out, expected);
    }
}
