//! Station ordering and filtering for profiles sampled from source terrain.

use crate::MapError;

pub(crate) type Profile = Vec<(f32, f32)>;

/// Keep the endpoints and use perpendicular distance in station/elevation
/// space to select intervening points. Widen the inputs before subtracting.
/// The measured terrain-sampling stages use this calculation, independently
/// of the existing filter used to interpret stored modification profiles.
pub(crate) fn filter(input: &[(f32, f32)], tolerance: f64) -> Result<Profile, MapError> {
    if input.len() < 3 {
        return Ok(input.to_vec());
    }

    // A balanced split visits at most every point once per level. Leave room
    // for uneven splits while bounding the quadratic worst case. The floor
    // allows small profiles even when most splits remove a single point.
    let mut work_left = input.len().max(4096).saturating_mul(64);
    let last = input.len() - 1;
    let mut keep = vec![false; input.len()];
    keep[0] = true;
    keep[last] = true;
    let mut spans = Vec::with_capacity(input.len().ilog2() as usize + 1);
    spans.push((0, last));
    let mut kept = 2;
    while let Some((first, last)) = spans.pop() {
        let (sx, sy) = input[first];
        let (ex, ey) = input[last];
        let dx = f64::from(ex) - f64::from(sx);
        let dy = f64::from(ey) - f64::from(sy);
        let length = (dx * dx + dy * dy).sqrt();
        if length == 0.0 {
            continue;
        }

        work_left = work_left.checked_sub(last - first - 1).ok_or_else(|| {
            MapError::Budget(
                "sampled terrain boundary profile exceeds the filter work limit".into(),
            )
        })?;
        let mut max_area = 0.0;
        let mut split = first;
        for (offset, &(x, y)) in input[first + 1..last].iter().enumerate() {
            let qx = f64::from(x) - f64::from(sx);
            let qy = f64::from(y) - f64::from(sy);
            let area = (dx * qy - qx * dy).abs();
            if area > max_area {
                max_area = area;
                split = first + 1 + offset;
            }
        }
        if split == first || max_area / length <= tolerance {
            continue;
        }

        keep[split] = true;
        kept += 1;
        // Process the smaller span first to bound the pending stack.
        let (mut short, mut long) = ((first, split), (split, last));
        if split - first > last - split {
            std::mem::swap(&mut short, &mut long);
        }
        for span in [long, short] {
            if span.1 - span.0 > 1 {
                spans.push(span);
            }
        }
    }

    let mut filtered = Vec::with_capacity(kept);
    filtered.extend(
        input
            .iter()
            .copied()
            .zip(keep)
            .filter_map(|(point, keep)| keep.then_some(point)),
    );
    Ok(filtered)
}

/// Reproduce the station-only sort of finite stations measured in the native export helper.
/// Its CLR host selects legacy depth-limited quicksort. Exchanging equal
/// stations during partitioning matters when the source and stitch
/// elevations differ, so a stable sort would change the final filter input.
pub(crate) fn sort_stations(points: &mut [(f32, f32)]) {
    crate::boundary_clip_legacy::legacy_clr_sort(points, &mut |a, b| a.0.total_cmp(&b.0));
}
#[cfg(test)]
mod tests {
    use super::{filter, sort_stations};

    #[test]
    fn equal_stations_follow_native_partition_order() {
        let mut rows = [(1.0, 0.0), (1.0, 1.0), (1.0, 2.0), (1.0, 3.0)];
        sort_stations(&mut rows);
        assert_eq!(rows, [(1.0, 2.0), (1.0, 3.0), (1.0, 0.0), (1.0, 1.0)]);
    }

    #[test]
    fn filter_selects_first_maximum_and_requires_exceeding_tolerance() {
        let plateau = [(0.0, 0.0), (1.0, 1.0), (2.0, 1.0), (3.0, 0.0)];
        assert_eq!(
            filter(&plateau, 0.5).unwrap(),
            [plateau[0], plateau[1], plateau[3]]
        );

        let boundary = [(0.0, 0.0), (1.0, 0.5), (2.0, 0.0)];
        assert_eq!(filter(&boundary, 0.5).unwrap(), [boundary[0], boundary[2]]);
    }

    #[test]
    fn filter_rejects_a_profile_with_repeatedly_unbalanced_splits() {
        let profile: Vec<_> = (0..4096)
            .map(|i| (i as f32, if i % 2 == 0 { -1.0 } else { 1.0 }))
            .collect();
        assert!(matches!(
            filter(&profile, 0.01),
            Err(crate::MapError::Budget(_))
        ));
    }
}
