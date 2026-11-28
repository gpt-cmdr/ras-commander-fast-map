//! Sample the stored stitch triangles along the perimeter of a modification.

use std::collections::HashSet;

type Xy = [f64; 2];

fn subtract([x, y]: Xy, [ox, oy]: Xy) -> Xy {
    [x - ox, y - oy]
}

fn cross([x, y]: Xy, [u, v]: Xy) -> f64 {
    x * v - y * u
}

fn may_cross(a: &[f64; 4], b: &[f64; 4], c: &[f64; 4], p: Xy, q: Xy) -> bool {
    (0..2).all(|axis| {
        let lo = a[axis].min(b[axis]).min(c[axis]);
        let hi = a[axis].max(b[axis]).max(c[axis]);
        p[axis].max(q[axis]) >= lo && p[axis].min(q[axis]) <= hi
    })
}

/// Bound output by the triangle boxes that intersect the edge boxes.
pub(crate) fn sample_bound(
    points: &[[f64; 4]],
    triangles: &[[usize; 3]],
    ring: &[[f64; 2]],
) -> Option<usize> {
    let mut count = 0_usize;
    for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        if p == q {
            continue;
        }
        let hits = triangles
            .iter()
            .filter(|&&[a, b, c]| may_cross(&points[a], &points[b], &points[c], p, q))
            .count();
        count = count.checked_add(hits.checked_mul(2)?)?;
    }
    Some(count)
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
    if !may_cross(a, b, c, p, q) {
        return None;
    }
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

/// Append sorted samples for each perimeter edge. The ring may omit its
/// closing vertex. Points, indices and perimeter coordinates have been
/// validated by the caller. Degenerate triangles contribute no surface.
///
/// Each triangle contributes at most two endpoints per ring edge. Candidate
/// storage is the caller's output vector, with sorting and deduplication scratch
/// bounded by the number of hits on one edge. A shared triangle edge can
/// contribute an identical Float32 pair twice. Keep one copy per polygon edge,
/// retaining stored triangle encounter order when tied stations differ in Z.
pub(crate) fn append_stitch_samples(
    points: &[[f64; 4]],
    triangles: &[[usize; 3]],
    ring: &[[f64; 2]],
    out: &mut Vec<(f32, f32)>,
) {
    if triangles.is_empty() {
        return;
    }
    let mut station = 0.0;
    for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        let [dx, dy] = subtract(q, p);
        let length = dx.hypot(dy);
        if length == 0.0 {
            continue;
        }
        let first = out.len();
        for &[a, b, c] in triangles {
            if let Some(samples) = triangle_samples(&points[a], &points[b], &points[c], p, q) {
                out.extend(
                    samples.map(|[t, elevation]| ((station + t * length) as f32, elevation as f32)),
                );
            }
        }
        sort_and_dedup_edge(out, first);
        station += length;
    }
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
        append_stitch_samples(&points, &triangles, &[[-1.0, 1.0], [3.0, 1.0]], &mut out);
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
        append_stitch_samples(&points, &triangles, &[[-1.0, 1.0], [1.0, -1.0]], &mut out);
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
}
