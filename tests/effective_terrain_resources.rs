use ras_commander_fast_map::effective_terrain::{Request, compute};
use serde_json::json;

#[test]
fn oversized_output_is_refused_before_source_access() {
    let request: Request = serde_json::from_value(json!({
        "schema": "ras-commander-effective-terrain-request/1",
        "sources": [{"path": "missing.tif", "mask": {
            "path": "missing.mask", "dtype": "|u1", "shape": [1, 65536]
        }}],
        "epsg": 26915, "crs_identity": {"kind": "epsg"},
        "modifications": 0, "threads": 1, "max_working_bytes": u64::MAX,
        "grid": {"origin_x": 0.0, "origin_y": 0.0, "cell_size": 1.0,
                 "width": usize::MAX, "height": 2}
    }))
    .unwrap();
    let error = compute(&request, std::path::Path::new(".")).err().unwrap();
    assert!(matches!(error, ras_commander_fast_map::MapError::Budget(_)));
}

#[test]
fn cache_floor_and_strip_results_are_admitted_before_mask_payload_reads() {
    use ras_commander_fast_map::effective_terrain::{Effective, Grid, write_geotiff};
    let dir = std::env::temp_dir().join(format!("effective-admission-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    write_geotiff(
        &dir.join("source.tif"),
        Effective {
            grid: Grid {
                origin_x: 0.0,
                origin_y: 4.0,
                cell_size: 1.0,
                width: 4,
                height: 4,
            },
            values: vec![1.0; 16],
            report: serde_json::Value::Null,
        },
        26915,
    )
    .unwrap();
    std::fs::write(dir.join("mask.bin"), vec![1u8; 65536]).unwrap();
    let mut request: Request = serde_json::from_value(json!({
        "schema": "ras-commander-effective-terrain-request/1",
        "sources": [{"path": "source.tif", "mask": {
            "path": "mask.bin", "dtype": "|u1", "shape": [1, 65536]
        }}],
        "epsg": 26915, "crs_identity": {"kind": "epsg"},
        "modifications": 0, "threads": 1, "max_working_bytes": 1048576
    }))
    .unwrap();
    let error = compute(&request, &dir).err().unwrap();
    assert!(matches!(error, ras_commander_fast_map::MapError::Budget(_)));
    assert!(error.to_string().contains("sampler scratch"));

    // The raster is narrow, but the indexed parallel collection retains
    // 100,000 result entries as well as one counter per entry.
    request.grid = Some(Grid {
        origin_x: 0.0,
        origin_y: 4.0,
        cell_size: 1.0,
        width: 1,
        height: 6_400_000,
    });
    request.max_working_bytes = 37 << 20;
    let error = compute(&request, &dir).err().unwrap();
    assert!(matches!(error, ras_commander_fast_map::MapError::Budget(_)));
    assert!(error.to_string().contains("sampler scratch"));
    std::fs::remove_dir_all(dir).unwrap();
}
