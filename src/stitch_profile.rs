//! Sample the stored stitch triangles along the perimeter of a modification.

use crate::MapError;
use rstar::{AABB, Envelope};
use std::{collections::HashSet, mem::size_of};

type Xy = [f64; 2];
type Bounds = AABB<Xy>;

struct IndexEntry {
    bounds: Bounds,
    triangle: usize,
}

struct IndexNode {
    bounds: Bounds,
    /// First node after this subtree in the preorder vector.
    end: usize,
    triangle: Option<usize>,
}

/// Balanced bounding boxes in preorder, built once for a stored stitch TIN.
/// Flat storage permits exact capacity admission and stack-free queries.
#[derive(Default)]
pub(crate) struct TriangleIndex {
    nodes: Vec<IndexNode>,
}

impl TriangleIndex {
    pub(crate) fn memory(triangles: usize) -> Option<u64> {
        let nodes = node_count(triangles)?.checked_mul(size_of::<IndexNode>())?;
        // Input entries are dropped after building. Queries can then reuse
        // their memory for up to one candidate index per triangle.
        let scratch = triangles.checked_mul(size_of::<IndexEntry>().max(size_of::<usize>()))?;
        u64::try_from(nodes.checked_add(scratch)?).ok()
    }

    pub(crate) fn new(points: &[[f64; 4]], triangles: &[[usize; 3]]) -> Result<Self, MapError> {
        let count = node_count(triangles.len()).ok_or_else(index_budget)?;
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(count).map_err(|_| index_budget())?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(triangles.len())
            .map_err(|_| index_budget())?;
        for (triangle, &[a, b, c]) in triangles.iter().enumerate() {
            let [a, b, c] = [points[a], points[b], points[c]];
            let lower = std::array::from_fn(|axis| a[axis].min(b[axis]).min(c[axis]));
            let upper = std::array::from_fn(|axis| a[axis].max(b[axis]).max(c[axis]));
            entries.push(IndexEntry {
                bounds: Bounds::from_corners(lower, upper),
                triangle,
            });
        }
        if !entries.is_empty() {
            build_index(&mut entries, &mut nodes);
        }
        Ok(Self { nodes })
    }

    fn candidates(&self, p: Xy, q: Xy) -> impl Iterator<Item = usize> + '_ {
        let bounds = Bounds::from_corners(p, q);
        let mut next = 0;
        std::iter::from_fn(move || {
            while let Some(node) = self.nodes.get(next) {
                if !node.bounds.intersects(&bounds) {
                    next = node.end;
                    continue;
                }
                next += 1;
                if node.triangle.is_some() {
                    return node.triangle;
                }
            }
            None
        })
    }

    /// Each intersecting triangle box can contribute two endpoint samples.
    pub(crate) fn sample_bound(&self, ring: &[Xy], max_rows: usize) -> Option<usize> {
        let mut count = 0_usize;
        if self.nodes.is_empty() {
            return Some(count);
        }
        for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            if p == q {
                continue;
            }
            for _ in self.candidates(p, q) {
                count = count.checked_add(2)?;
                if count > max_rows {
                    return None;
                }
            }
        }
        Some(count)
    }

    /// Append sorted samples for each perimeter edge. The ring may omit its
    /// closing vertex. Degenerate triangles contribute no surface.
    ///
    /// Shared edges can contribute an identical Float32 pair twice. Keep one
    /// copy per polygon edge, in stored triangle order for tied stations.
    pub(crate) fn append_stitch_samples(
        &self,
        points: &[[f64; 4]],
        triangles: &[[usize; 3]],
        ring: &[Xy],
        out: &mut Vec<(f32, f32)>,
    ) -> Result<(), MapError> {
        if self.nodes.is_empty() {
            return Ok(());
        }
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(triangles.len())
            .map_err(|_| index_budget())?;
        let mut station = 0.0;
        for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            let [dx, dy] = subtract(q, p);
            let length = dx.hypot(dy);
            if length == 0.0 {
                continue;
            }
            let first = out.len();
            candidates.clear();
            candidates.extend(self.candidates(p, q));
            candidates.sort_unstable();
            for &triangle in &candidates {
                let [a, b, c] = triangles[triangle];
                if let Some(samples) = triangle_samples(&points[a], &points[b], &points[c], p, q) {
                    out.extend(
                        samples.map(|[t, elevation]| {
                            ((station + t * length) as f32, elevation as f32)
                        }),
                    );
                }
            }
            sort_and_dedup_edge(out, first);
            station += length;
        }
        Ok(())
    }
}

fn node_count(triangles: usize) -> Option<usize> {
    triangles.checked_add(triangles.saturating_sub(1))
}

fn index_budget() -> MapError {
    MapError::Budget("stored stitch triangle index exceeds the admitted capacity".into())
}

fn build_index(entries: &mut [IndexEntry], nodes: &mut Vec<IndexNode>) {
    let bounds = entries
        .iter()
        .skip(1)
        .fold(entries[0].bounds, |bounds, item| {
            bounds.merged(&item.bounds)
        });
    let index = nodes.len();
    nodes.push(IndexNode {
        bounds,
        end: index + 1,
        triangle: (entries.len() == 1).then_some(entries[0].triangle),
    });
    if entries.len() == 1 {
        return;
    }
    let [dx, dy] = subtract(bounds.upper(), bounds.lower());
    let axis = usize::from(dy > dx);
    let middle = entries.len() / 2;
    let center =
        |item: &IndexEntry| 0.5 * item.bounds.lower()[axis] + 0.5 * item.bounds.upper()[axis];
    entries.select_nth_unstable_by(middle, |a, b| {
        center(a)
            .total_cmp(&center(b))
            .then(a.triangle.cmp(&b.triangle))
    });
    let (left, right) = entries.split_at_mut(middle);
    build_index(left, nodes);
    build_index(right, nodes);
    nodes[index].end = nodes.len();
}

fn subtract([x, y]: Xy, [ox, oy]: Xy) -> Xy {
    [x - ox, y - oy]
}

fn cross([x, y]: Xy, [u, v]: Xy) -> f64 {
    x * v - y * u
}

/// Restrict the segment parameter interval to `value + slope * t >= 0`.
fn clip(interval: &mut [f64; 2], value: f64, slope: f64) -> bool {
    if slope > 0.0 {
        interval[0] = interval[0].max(-value / slope);
    } else if slope < 0.0 {
        interval[1] = interval[1].min(-value / slope);
    } else if value < 0.0 {
        return false;
    }
    interval[0] <= interval[1]
}

/// Clip a segment to the three barycentric half planes and sample its endpoints.
fn triangle_samples(
    a: &[f64; 4],
    b: &[f64; 4],
    c: &[f64; 4],
    p: Xy,
    q: Xy,
) -> Option<[[f64; 2]; 2]> {
    let [ax, ay, az, _] = *a;
    let [bx, by, bz, _] = *b;
    let [cx, cy, cz, _] = *c;
    let ab = subtract([bx, by], [ax, ay]);
    let ac = subtract([cx, cy], [ax, ay]);
    let det = cross(ab, ac);
    if det == 0.0 {
        return None;
    }
    let ap = subtract(p, [ax, ay]);
    let pq = subtract(q, p);
    let u = cross(ap, ac);
    let v = cross(ab, ap);
    let du = cross(pq, ac);
    let dv = cross(ab, pq);
    let sign = det.signum();
    let mut interval = [0.0, 1.0];
    if !clip(&mut interval, u * sign, du * sign)
        || !clip(&mut interval, v * sign, dv * sign)
        || !clip(&mut interval, (det - u - v) * sign, (-du - dv) * sign)
    {
        return None;
    }
    Some(interval.map(|t| {
        let w = (u + du * t) / det;
        let h = (v + dv * t) / det;
        [t, az + (bz - az) * w + (cz - az) * h]
    }))
}

fn sort_and_dedup_edge(out: &mut Vec<(f32, f32)>, first: usize) {
    out[first..].sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut read = first;
    let mut write = first;
    while read < out.len() {
        let station = out[read].0.to_bits();
        let end = read + out[read..].partition_point(|sample| sample.0.to_bits() == station);
        if read + 1 == end {
            out[write] = out[read];
            write += 1;
        } else {
            let mut elevations = HashSet::new();
            for i in read..end {
                let sample = out[i];
                if elevations.insert(sample.1.to_bits()) {
                    out[write] = sample;
                    write += 1;
                }
            }
        }
        read = end;
    }
    out.truncate(write);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_and_interpolates_a_shared_triangle_edge_once_per_ring_edge() {
        let points = [
            [0.0, 0.0, 10.0, 1.0],
            [2.0, 0.0, 12.0, 1.0],
            [2.0, 2.0, 16.0, 1.0],
            [0.0, 2.0, 14.0, 1.0],
        ];
        let triangles = [[0, 1, 2], [0, 3, 2]];
        // Traverse the descending and ascending triangle orientations, then
        // close the perimeter with a reverse traversal.
        let mut out = vec![(0.0, 100.0)];
        TriangleIndex::new(&points, &triangles)
            .unwrap()
            .append_stitch_samples(&points, &triangles, &[[-1.0, 1.0], [3.0, 1.0]], &mut out)
            .unwrap();
        assert_eq!(
            out,
            [
                (0.0, 100.0),
                (1.0, 12.0),
                (2.0, 13.0),
                (3.0, 14.0),
                (5.0, 14.0),
                (6.0, 13.0),
                (7.0, 12.0),
            ]
        );
    }

    #[test]
    fn keeps_different_elevations_at_a_tied_station_in_triangle_order() {
        let points = [
            [0.0, 0.0, 20.0, 1.0],
            [1.0, 0.0, 20.0, 1.0],
            [0.0, 1.0, 20.0, 1.0],
            [0.0, 0.0, 10.0, 1.0],
            [1.0, 0.0, 10.0, 1.0],
            [0.0, 1.0, 10.0, 1.0],
        ];
        let mut out = Vec::new();
        let triangles = [[0, 1, 2], [3, 4, 5], [0, 1, 2], [0, 1, 1]];
        // The ring touches the triangles at a single vertex.
        TriangleIndex::new(&points, &triangles)
            .unwrap()
            .append_stitch_samples(&points, &triangles, &[[-1.0, 1.0], [1.0, -1.0]], &mut out)
            .unwrap();
        let diagonal = 2.0_f32.sqrt();
        assert_eq!(
            out,
            [
                (diagonal, 20.0),
                (diagonal, 10.0),
                (3.0 * diagonal, 20.0),
                (3.0 * diagonal, 10.0),
            ]
        );
    }

    #[test]
    fn indexes_local_touches_and_checks_the_sample_budget() {
        let mut points = Vec::new();
        let mut triangles = Vec::new();
        for x in (0..64).rev() {
            let i = points.len();
            let x = f64::from(x) * 2.0;
            points.extend([
                [x, 0.0, 10.0, 1.0],
                [x + 1.0, 0.0, 10.0, 1.0],
                [x, 1.0, 10.0, 1.0],
            ]);
            triangles.push([i, i + 1, i + 2]);
        }
        let index = TriangleIndex::new(&points, &triangles).unwrap();
        assert_eq!(index.nodes.len(), 2 * triangles.len() - 1);
        let ring = [[17.0, 0.0], [18.0, 0.0]];
        let mut selected: Vec<_> = index.candidates(ring[0], ring[1]).collect();
        selected.sort_unstable();
        assert_eq!(selected, [54, 55]);
        assert_eq!(index.sample_bound(&ring, 8), Some(8));
        assert_eq!(index.sample_bound(&ring, 7), None);
        assert_eq!(index.sample_bound(&[[17.0, 2.0], [18.0, 2.0]], 0), Some(0));
        assert_eq!(TriangleIndex::memory(0), Some(0));
        assert_eq!(TriangleIndex::memory(usize::MAX), None);
    }
}
