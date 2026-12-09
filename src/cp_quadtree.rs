//! The control-point layer's quadtree (`PointFeatureLayer.CreateQuadTree`, interoperability
//! study sections H.2 and I.2) and its rectangle query order, which decides which control point
//! wins when several snap to the same ground-line station. Ported from
//! ras-commander-fast-preprocess (workstream R, MIT), which implemented the study's prose.
//!
//! - Root grid: about 1024 square bins over the points' bounding box (row 0 at the bottom).
//!   Only occupied root bins are stored (keyed by row, then column), so a resize that grows
//!   the grid by many empty bins (two points 0.001 apart grow it past a billion) allocates
//!   nothing for them; traversal visits the occupied bins in the same row-major order.
//! - Insertion in feature-ID order. A point within 1e-4 of the grid's max edge (in practice the
//!   extreme point of the limiting axis) grows the grid, rebuilds the root and re-inserts every
//!   earlier point in traversal order, then the triggering point.
//! - Leaves split above 100 items when the spread (population SD, either axis) exceeds
//!   min(1 % of the side, 0.1); children are upper-left, upper-right, lower-left, lower-right.
//! - The query returns the items of fully covered leaves first, then the box-filtered items of
//!   partly covered leaves, each in traversal order and leaf insertion order.

use std::collections::BTreeMap;

const NUM_BINS: f64 = 1024.0;
const BIN_SIZE: usize = 100;

#[derive(Clone, Debug)]
struct Stats {
    n: f64,
    sx: f64,
    sxx: f64,
    sy: f64,
    syy: f64,
}

impl Stats {
    fn new() -> Self {
        Stats {
            n: 0.0,
            sx: 0.0,
            sxx: 0.0,
            sy: 0.0,
            syy: 0.0,
        }
    }
    fn add(&mut self, x: f64, y: f64) {
        self.n += 1.0;
        self.sx += x;
        self.sxx += x * x;
        self.sy += y;
        self.syy += y * y;
    }
    fn sd(s: f64, ss: f64, n: f64) -> f64 {
        let m = s / n;
        let v = ss / n - m * m;
        if v > 0.0 { v.sqrt() } else { 0.0 }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Leaf { items: Vec<u32>, stats: Stats },
    Inner(Box<[Node; 4]>),
}

#[derive(Clone, Debug)]
struct Bounds {
    x0: f64,
    y0: f64,
    side: f64,
}

impl Bounds {
    fn child(&self, q: usize) -> Bounds {
        let h = self.side * 0.5;
        match q {
            0 => Bounds {
                x0: self.x0,
                y0: self.y0 + h,
                side: h,
            },
            1 => Bounds {
                x0: self.x0 + h,
                y0: self.y0 + h,
                side: h,
            },
            2 => Bounds {
                x0: self.x0,
                y0: self.y0,
                side: h,
            },
            _ => Bounds {
                x0: self.x0 + h,
                y0: self.y0,
                side: h,
            },
        }
    }
    fn quadrant(&self, x: f64, y: f64) -> usize {
        let (cx, cy) = (self.x0 + self.side * 0.5, self.y0 + self.side * 0.5);
        let upper = y >= cy;
        match (upper, x < cx) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        }
    }
}

fn leaf() -> Node {
    Node::Leaf {
        items: Vec::new(),
        stats: Stats::new(),
    }
}

fn insert(node: &mut Node, b: &Bounds, pts: &[[f64; 2]], id: u32) {
    match node {
        Node::Inner(ch) => {
            let q = b.quadrant(pts[id as usize][0], pts[id as usize][1]);
            insert(&mut ch[q], &b.child(q), pts, id);
        }
        Node::Leaf { items, stats } => {
            let p = pts[id as usize];
            stats.add(p[0] - b.x0, p[1] - b.y0);
            let lim = (0.01 * b.side).min(0.1);
            if items.len() + 1 > BIN_SIZE
                && (Stats::sd(stats.sx, stats.sxx, stats.n) > lim
                    || Stats::sd(stats.sy, stats.syy, stats.n) > lim)
            {
                let old = std::mem::take(items);
                *node = Node::Inner(Box::new([leaf(), leaf(), leaf(), leaf()]));
                for i in old {
                    insert(node, b, pts, i);
                }
                insert(node, b, pts, id);
            } else {
                items.push(id);
            }
        }
    }
}

fn traverse(node: &Node, out: &mut Vec<u32>) {
    match node {
        Node::Leaf { items, .. } => out.extend_from_slice(items),
        Node::Inner(ch) => ch.iter().for_each(|c| traverse(c, out)),
    }
}

/// The control-point quadtree.
#[derive(Clone, Debug)]
pub struct QuadTree {
    pts: Vec<[f64; 2]>,
    min_x: f64,
    min_y: f64,
    /// Absolute grid corners: sizes are `max - min`, so their rounding decides edge points.
    max_x: f64,
    max_y: f64,
    rows: usize,
    cols: usize,
    side: f64,
    /// Occupied root bins by `(row, column)`: iteration is row-major traversal order.
    bins: BTreeMap<(usize, usize), Node>,
}

impl QuadTree {
    /// Build over `pts` (feature-ID order), the layer's extent being their bounding box.
    pub fn new(pts: Vec<[f64; 2]>) -> Self {
        let (mut x0, mut x1, mut y0, mut y1) = (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        );
        for p in &pts {
            x0 = x0.min(p[0]);
            x1 = x1.max(p[0]);
            y0 = y0.min(p[1]);
            y1 = y1.max(p[1]);
        }
        if pts.is_empty() {
            (x0, x1, y0, y1) = (0.0, 1.0, 0.0, 1.0);
        }
        // A degenerate axis is padded by 1 % on both sides.
        if x1 - x0 == 0.0 {
            let d = (x0.abs() * 0.01).max(0.01);
            (x0, x1) = (x0 - d, x1 + d);
        }
        if y1 - y0 == 0.0 {
            let d = (y0.abs() * 0.01).max(0.01);
            (y0, y1) = (y0 - d, y1 + d);
        }
        let (dx, dy) = (x1 - x0, y1 - y0);
        let a = dx / dy;
        let s = (NUM_BINS / a).sqrt();
        let (mut rows, mut cols) = (s.floor() as usize, (s * a).floor() as usize);
        if rows == 0 {
            (rows, cols) = (1, NUM_BINS as usize);
        } else if cols == 0 {
            (rows, cols) = (NUM_BINS as usize, 1);
        }
        let side = (dx / cols as f64).max(dy / rows as f64);
        let mut t = QuadTree {
            pts,
            min_x: x0,
            min_y: y0,
            max_x: x0 + cols as f64 * side,
            max_y: y0 + rows as f64 * side,
            rows,
            cols,
            side,
            bins: BTreeMap::new(),
        };
        for id in 0..t.pts.len() as u32 {
            t.insert(id);
        }
        t
    }

    fn size_x(&self) -> f64 {
        self.max_x - self.min_x
    }

    fn size_y(&self) -> f64 {
        self.max_y - self.min_y
    }

    fn bounds(&self, r: usize, c: usize) -> Bounds {
        Bounds {
            x0: self.min_x + c as f64 * self.side,
            y0: self.min_y + r as f64 * self.side,
            side: self.side,
        }
    }

    fn order(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for n in self.bins.values() {
            traverse(n, &mut out);
        }
        out
    }

    /// Bins added past the max edge: `ceil(1 / side)`, plus one when it divides exactly (the
    /// overshoot is the hard-coded 1.0 for a point within 1e-4 of the edge).
    fn grow(&self) -> usize {
        // `as` saturates; the grid only grows by counts, never allocates per bin.
        let k = (1.0 / self.side).ceil() as usize;
        if 1.0 % self.side == 0.0 {
            k + 1
        } else {
            k.max(1)
        }
    }

    fn insert(&mut self, id: u32) {
        let p = self.pts[id as usize];
        let (dx, dy) = (p[0] - self.min_x, p[1] - self.min_y);
        let gx = dx < 0.0 || dx >= self.size_x() - 1e-4;
        let gy = dy < 0.0 || dy >= self.size_y() - 1e-4;
        if gx || gy {
            let order = self.order();
            if gx {
                let k = self.grow();
                self.cols = self.cols.saturating_add(k);
                self.max_x += k as f64 * self.side;
            }
            if gy {
                let k = self.grow();
                self.rows = self.rows.saturating_add(k);
                self.max_y += k as f64 * self.side;
            }
            let (sx, sy) = (self.size_x(), self.size_y());
            self.side = if self.cols < self.rows {
                sy / self.rows as f64
            } else {
                sx / self.cols as f64
            };
            self.bins.clear();
            for i in order {
                self.insert(i);
            }
            self.insert(id);
            return;
        }
        let r = ((dy / self.side).floor() as usize).min(self.rows - 1);
        let c = ((dx / self.side).floor() as usize).min(self.cols - 1);
        let b = self.bounds(r, c);
        let pts = std::mem::take(&mut self.pts);
        insert(self.bins.entry((r, c)).or_insert_with(leaf), &b, &pts, id);
        self.pts = pts;
    }

    /// Feature indices in the box `[x0, x1] x [y0, y1]`, in native query order.
    pub fn query(&self, x0: f64, x1: f64, y0: f64, y1: f64) -> Vec<u32> {
        let (mut full, mut part) = (Vec::new(), Vec::new());
        fn walk(n: &Node, b: &Bounds, q: [f64; 4], full: &mut Vec<u32>, part: &mut Vec<u32>) {
            let (bx1, by1) = (b.x0 + b.side, b.y0 + b.side);
            if bx1 < q[0] || b.x0 > q[1] || by1 < q[2] || b.y0 > q[3] {
                return;
            }
            match n {
                Node::Inner(ch) => {
                    for (k, c) in ch.iter().enumerate() {
                        walk(c, &b.child(k), q, full, part);
                    }
                }
                Node::Leaf { items, .. } => {
                    if b.x0 >= q[0] && bx1 <= q[1] && b.y0 >= q[2] && by1 <= q[3] {
                        full.extend_from_slice(items);
                    } else {
                        part.extend_from_slice(items);
                    }
                }
            }
        }
        let q = [x0, x1, y0, y1];
        // Empty bins hold no items, so visiting only the occupied ones in row-major order
        // gives the same result as walking every bin.
        for (&(r, c), node) in &self.bins {
            walk(node, &self.bounds(r, c), q, &mut full, &mut part);
        }
        // Fully covered leaves first (over all bins), then the box-filtered partly covered
        // ones. Splitting per root bin instead fails p_cpend_t feature 9 (workstream R).
        part.retain(|&i| {
            let p = self.pts[i as usize];
            p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1
        });
        full.extend(part);
        full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_returns_every_point_in_the_box_once() {
        let pts: Vec<[f64; 2]> = (0..2000)
            .map(|i| [(i * 37 % 1000) as f64, (i * 91 % 700) as f64 * 0.5])
            .collect();
        let t = QuadTree::new(pts.clone());
        let mut q = t.query(100.0, 400.0, 50.0, 200.0);
        q.sort();
        let want: Vec<u32> = (0..pts.len() as u32)
            .filter(|&i| {
                let p = pts[i as usize];
                p[0] >= 100.0 && p[0] <= 400.0 && p[1] >= 50.0 && p[1] <= 200.0
            })
            .collect();
        assert_eq!(q, want);
    }

    #[test]
    fn extreme_point_resize_reinserts_in_traversal_order() {
        // Extent (0, 0)-(100, 10): 10 x 101 bins of side 1. Points 0 and 1 share the leaf of
        // bin (9, 10) in ID order; point 2 lies in bin (1, 10), which traversal visits first.
        // Point 3 is the max-y point (dy = 10 >= size_y - 1e-4): it grows the grid by two rows
        // and replays 2, 0, 1 in traversal order before inserting itself in row 10. Point 4,
        // the max-x point, does not trigger a resize (dx = 100 < 101 - 1e-4).
        let pts = vec![
            [10.5, 9.5],
            [10.25, 9.25],
            [10.5, 1.5],
            [0.0, 10.0],
            [100.0, 0.0],
        ];
        let t = QuadTree::new(pts);
        assert_eq!((t.rows, t.cols), (12, 101));
        assert_eq!(t.order(), vec![4, 2, 0, 1, 3]);
        // Every bin is fully covered: the unsorted query is the traversal order.
        assert_eq!(t.query(-1.0, 102.0, -1.0, 13.0), vec![4, 2, 0, 1, 3]);
    }

    #[test]
    fn tiny_extent_growth_allocates_only_occupied_bins() {
        // 32 x 32 bins of side 0.001 / 32: the max point grows both axes by ceil(1 / side)
        // bins, past a billion root bins, of which only two are occupied.
        let t = QuadTree::new(vec![[0.0, 0.0], [0.001, 0.001]]);
        assert!(t.rows.saturating_mul(t.cols) > 1_000_000_000);
        assert_eq!(t.bins.len(), 2);
        assert_eq!(t.query(-1.0, 1.0, -1.0, 1.0), vec![0, 1]);
        assert_eq!(t.query(0.0005, 1.0, 0.0005, 1.0), vec![1]);
    }

    #[test]
    fn fully_covered_leaves_come_before_partly_covered_ones() {
        // 32 x 32 bins of side 0.625 over (0, 0)-(20, 20). The box cuts the bin of point 0
        // ([0.625, 1.25]) and covers those of points 1 and 3; point 2 lies outside it.
        let pts = vec![[1.0, 1.0], [15.0, 15.0], [0.0, 0.0], [20.0, 20.0]];
        let t = QuadTree::new(pts);
        assert_eq!(t.query(0.9, 25.0, 0.9, 25.0), vec![1, 3, 0]);
    }
}
