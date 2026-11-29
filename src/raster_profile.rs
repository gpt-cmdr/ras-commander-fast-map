//! Perimeter samples from a source's owned render blocks. The first filter
//! sees one ring edge in one render-block tile, including repeated endpoints
//! of adjacent blocks.
use crate::MapError;
use crate::sampled_profile::{Profile, filter};

const TILE: usize = 256;

pub(crate) struct Lattice {
    /// Center of the northwest cell.
    pub origin: [f64; 2],
    pub cell: f64,
    pub rows: usize,
    pub cols: usize,
}

#[derive(Clone, Copy)]
struct Sample {
    tile: [usize; 2],
    edge: usize,
    ordinal: usize,
    point: (f32, f32),
}

/// Block-center coordinates increase rightward and downward.
impl Lattice {
    fn project(&self, p: [f64; 2]) -> [f64; 2] {
        [
            (p[0] - self.origin[0]) / self.cell,
            (self.origin[1] - p[1]) / self.cell,
        ]
    }

    fn clip(&self, p: [f64; 2], d: [f64; 2]) -> Option<[f64; 2]> {
        let limits = [self.cols.saturating_sub(1), self.rows.saturating_sub(1)];
        if limits.contains(&0) {
            return None;
        }
        let [mut lo, mut hi] = [0.0_f64, 1.0_f64];
        for i in 0..2 {
            let limit = limits[i] as f64;
            if d[i] == 0.0 {
                if p[i] < 0.0 || p[i] > limit {
                    return None;
                }
                continue;
            }
            let a = -p[i] / d[i];
            let b = (limit - p[i]) / d[i];
            lo = lo.max(a.min(b));
            hi = hi.min(a.max(b));
        }
        (lo < hi).then_some([lo, hi])
    }
}

struct Crossings {
    start: f64,
    delta: f64,
    next_line: f64,
    step: f64,
    limit: f64,
}

impl Crossings {
    fn new(start: f64, delta: f64, from: f64, limit: usize) -> Self {
        let limit = limit as f64;
        let at = (start + delta * from).clamp(0.0, limit);
        let (next_line, step) = if delta > 0.0 {
            (at.floor() + 1.0, 1.0)
        } else {
            (at.ceil() - 1.0, -1.0)
        };
        Self {
            start,
            delta,
            next_line,
            step,
            limit,
        }
    }

    fn next(&mut self, from: f64) -> f64 {
        if self.delta == 0.0 {
            return f64::INFINITY;
        }
        while self.next_line >= 0.0 && self.next_line <= self.limit {
            let t = (self.next_line - self.start) / self.delta;
            if t > from {
                return t;
            }
            self.next_line += self.step;
        }
        f64::INFINITY
    }
}

/// An upper bound for raw source samples before reading mask or raster blocks.
/// A block contributes its two path endpoints, both possible internal
/// diagonal crossings, and any copies of the original ring edge endpoints.
pub(crate) fn plan(lattice: &Lattice, ring: &[[f64; 2]]) -> Result<usize, MapError> {
    let mut bound = 0_usize;
    for edge in ring.windows(2) {
        let [p, q] = [lattice.project(edge[0]), lattice.project(edge[1])];
        let d = [q[0] - p[0], q[1] - p[1]];
        if !p.into_iter().chain(q).chain(d).all(f64::is_finite) {
            return Err(MapError::Unsupported(
                "polygon perimeter cannot be projected onto the terrain lattice".into(),
            ));
        }
        if let Some([lo, hi]) = lattice.clip(p, d) {
            let cells = d
                .iter()
                .map(|delta| (delta.abs() * (hi - lo)).ceil() as usize)
                .try_fold(3_usize, usize::checked_add)
                .ok_or_else(profile_budget)?;
            bound = cells
                .checked_mul(4)
                .and_then(|v| v.checked_add(2))
                .and_then(|v| bound.checked_add(v))
                .ok_or_else(profile_budget)?;
        }
    }
    Ok(bound)
}

fn profile_budget() -> MapError {
    MapError::Budget("terrain boundary profile scratch exceeds the admitted sample count".into())
}

/// Extra storage per planned raw sample, including one filter group, its
/// input, kept points, index stack and the output of the source.
pub(crate) const BYTES_PER_SAMPLE: usize =
    std::mem::size_of::<Sample>() + 2 * std::mem::size_of::<(usize, usize)>() + 4 * 8;

/// The caller admits the sample capacity and supplies northwestern,
/// northeastern, southeastern and southwestern elevations for owned blocks.
pub(crate) fn append_source_samples(
    lattice: &Lattice,
    ring: &[[f64; 2]],
    tolerance: f64,
    capacity: usize,
    mut block: impl FnMut(usize, usize) -> Result<Option<[f32; 4]>, MapError>,
    output: &mut Profile,
) -> Result<(), MapError> {
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(capacity)
        .map_err(|_| profile_budget())?;
    let mut running = 0.0;
    for (edge, ends) in ring.windows(2).enumerate() {
        let length = (ends[1][0] - ends[0][0]).hypot(ends[1][1] - ends[0][1]);
        if !length.is_finite() || !(running + length).is_finite() {
            return Err(MapError::Unsupported(
                "nonfinite polygon perimeter length".into(),
            ));
        }
        if length != 0.0 {
            let [p, q] = [lattice.project(ends[0]), lattice.project(ends[1])];
            let delta = [q[0] - p[0], q[1] - p[1]];
            if let Some([mut t, end]) = lattice.clip(p, delta) {
                let mut vertical = Crossings::new(p[0], delta[0], t, lattice.cols - 1);
                let mut horizontal = Crossings::new(p[1], delta[1], t, lattice.rows - 1);
                while t < end {
                    let next = end.min(vertical.next(t)).min(horizontal.next(t));
                    let mid = (t + next) * 0.5;
                    let col = ((p[0] + delta[0] * mid).floor() as usize).min(lattice.cols - 2);
                    let row = ((p[1] + delta[1] * mid).floor() as usize).min(lattice.rows - 2);
                    if let Some(corners) = block(row, col)? {
                        let origin = [p[0] - col as f64, p[1] - row as f64];
                        let tile = [row / TILE, col / TILE];
                        for at in block_samples(origin, delta, t, next).into_iter().flatten() {
                            let station = (running + at * length) as f32;
                            let x = p[0] + at * delta[0] - col as f64;
                            let y = p[1] + at * delta[1] - row as f64;
                            let elevation = crate::effective_terrain::render_block(
                                corners,
                                x.clamp(0.0, 1.0),
                                y.clamp(0.0, 1.0),
                            ) as f32;
                            if !station.is_finite() || !elevation.is_finite() {
                                return Err(MapError::Unsupported(
                                    "nonfinite terrain boundary sample".into(),
                                ));
                            }
                            if samples.len() == capacity {
                                return Err(profile_budget());
                            }
                            samples.push(Sample {
                                tile,
                                edge,
                                ordinal: samples.len(),
                                point: (station, elevation),
                            });
                        }
                    }
                    t = next;
                }
            }
        }
        running += length;
    }
    samples.sort_unstable_by_key(|s| (s.tile, s.edge, s.ordinal));
    for group in samples.chunk_by(|a, b| (a.tile, a.edge) == (b.tile, b.edge)) {
        let points: Profile = group.iter().map(|sample| sample.point).collect();
        output.extend(filter(&points, tolerance)?);
    }
    Ok(())
}

fn block_samples(p: [f64; 2], d: [f64; 2], first: f64, last: f64) -> [Option<f64>; 6] {
    let strike = |offset: f64, slope: f64| {
        (slope != 0.0)
            .then(|| -offset / slope)
            .filter(|&t| first < t && t < last)
    };
    let a = strike(p[0] - p[1], d[0] - d[1]);
    let b = strike(p[0] + p[1] - 1.0, d[0] + d[1]);
    let (lo, hi) = match (a, b) {
        (Some(a), Some(b)) if a == b => (Some(a), None),
        (Some(a), Some(b)) if a > b => (Some(b), Some(a)),
        pair => pair,
    };
    let on_diagonal = |t: f64| {
        let [x, y] = [p[0] + t * d[0], p[1] + t * d[1]];
        x == y || x + y == 1.0
    };
    [
        Some(first),
        (first == 0.0 && on_diagonal(first)).then_some(first),
        lo,
        hi,
        (last == 1.0 && on_diagonal(last)).then_some(last),
        Some(last),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonplanar_block_contributes_both_diagonal_crossings() {
        let lattice = Lattice {
            origin: [0.0, 0.0],
            cell: 1.0,
            rows: 2,
            cols: 2,
        };
        let edge = [[0.0, -0.25], [1.0, -0.25]];
        let mut samples = Vec::new();
        append_source_samples(
            &lattice,
            &edge,
            0.01,
            plan(&lattice, &edge).unwrap(),
            |row, col| {
                assert_eq!((row, col), (0, 0));
                Ok(Some([0.0, 0.0, 4.0, 0.0]))
            },
            &mut samples,
        )
        .unwrap();
        assert_eq!(samples, [(0.0, 0.0), (0.25, 0.5), (0.75, 0.5), (1.0, 1.0)]);
    }
}
