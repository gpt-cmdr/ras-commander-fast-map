//! Safe runtime-dispatched SIMD kernels (`AVX-512F/VL/DQ`, `AVX2+FMA`, `SSE2`, `NEON`, scalar).
//!
//! Uses `pulp` (`#![forbid(unsafe_code)]` preserved) and strictly maintains native
//! IEEE-754 binary32/binary64 operation order with zero FMA contraction and exact
//! `0 ULP` bitwise parity against the scalar reference paths.
use crate::MapError;
use pulp::{Arch, Simd, WithSimd};
use serde_json::{Value, json};
use std::sync::OnceLock;

#[inline]
fn cached_arch() -> Arch {
    static ARCH: OnceLock<Arch> = OnceLock::new();
    *ARCH.get_or_init(Arch::new)
}

/// Runtime SIMD capabilities detected on this CPU.
pub fn capabilities() -> Value {
    let arch = cached_arch();
    let (tier, f32_lanes, f64_lanes) = detect_tier(arch);
    json!({
        "backend": "pulp",
        "active_tier": tier,
        "f32_lanes": f32_lanes,
        "f64_lanes": f64_lanes,
        "bit_exact_ulp": 0,
    })
}

fn detect_tier(arch: Arch) -> (&'static str, usize, usize) {
    struct Probe;
    impl WithSimd for Probe {
        type Output = (usize, usize);
        #[inline(always)]
        fn with_simd<S: Simd>(self, _simd: S) -> Self::Output {
            (S::F32_LANES, S::F64_LANES)
        }
    }
    let (f32_lanes, f64_lanes) = arch.dispatch(Probe);
    let tier = {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if f32_lanes >= 16 {
                "avx512f"
            } else if f32_lanes >= 8 {
                "avx2"
            } else if f32_lanes >= 4 {
                "sse2"
            } else {
                "scalar"
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            if f32_lanes >= 4 { "neon" } else { "scalar" }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            if f32_lanes > 1 { "simd" } else { "scalar" }
        }
    };
    (tier, f32_lanes, f64_lanes)
}

#[inline(always)]
fn sum_u32_lanes<S: Simd>(v: S::u32s) -> usize {
    let mut buf = [0_u32; 16];
    let lanes = S::U32_LANES;
    let (head, _) = S::as_mut_simd_u32s(&mut buf[..lanes]);
    head[0] = v;
    let mut total = 0_usize;
    for &x in &buf[..lanes] {
        total += x as usize;
    }
    total
}

#[inline(always)]
fn any_u32_nonzero<S: Simd>(v: S::u32s) -> bool {
    let mut buf = [0_u32; 16];
    let lanes = S::U32_LANES;
    let (head, _) = S::as_mut_simd_u32s(&mut buf[..lanes]);
    head[0] = v;
    buf[..lanes].iter().any(|&x| x != 0)
}

// ---------------------------------------------------------------------------
// 1. Finalize: NODATA (-9999.0) -> NaN conversion and finite/flooded counts
// ---------------------------------------------------------------------------

/// Replaces `NODATA` (-9999.0) with `f32::NAN` in `depth` and `wse` and returns
/// `(finite_count, flooded_count)` bit-identically to the scalar loop.
pub(crate) fn finalize_nodata_and_count(depth: &mut [f32], wse: &mut [f32]) -> (usize, usize) {
    assert_eq!(depth.len(), wse.len());
    struct Kernel<'a>(&'a mut [f32], &'a mut [f32]);
    impl WithSimd for Kernel<'_> {
        type Output = (usize, usize);
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
            let (d_head, d_tail) = S::as_mut_simd_f32s(self.0);
            let (w_head, w_tail) = S::as_mut_simd_f32s(self.1);
            let nodata = simd.splat_f32s(crate::sloping::NODATA);
            let nan = simd.splat_f32s(f32::NAN);
            let inf = simd.splat_f32s(f32::INFINITY);
            let zero = simd.splat_f32s(0.0);
            let limit = simd.splat_f32s(10000.0);
            let ones = simd.splat_u32s(1);
            let zeros = simd.splat_u32s(0);

            let mut finite_v = zeros;
            let mut flooded_v = zeros;
            for (d, w) in d_head.iter_mut().zip(w_head.iter_mut()) {
                let x = *d;
                let y = *w;
                let is_nd = simd.equal_f32s(x, nodata);
                let x2 = simd.select_f32s(is_nd, nan, x);
                let y2 = simd.select_f32s(is_nd, nan, y);
                *d = x2;
                *w = y2;
                let is_fin = simd.less_than_f32s(simd.abs_f32s(x2), inf);
                let is_fl = simd.and_m32s(
                    simd.greater_than_f32s(x2, zero),
                    simd.less_than_or_equal_f32s(x2, limit),
                );
                finite_v = simd.add_u32s(finite_v, simd.select_u32s(is_fin, ones, zeros));
                flooded_v = simd.add_u32s(flooded_v, simd.select_u32s(is_fl, ones, zeros));
            }
            let mut finite = sum_u32_lanes::<S>(finite_v);
            let mut flooded = sum_u32_lanes::<S>(flooded_v);
            for (d, w) in d_tail.iter_mut().zip(w_tail.iter_mut()) {
                if *d == crate::sloping::NODATA {
                    *d = f32::NAN;
                    *w = f32::NAN;
                }
                finite += usize::from(d.is_finite());
                flooded += usize::from(*d > 0.0 && *d <= 10000.0);
            }
            (finite, flooded)
        }
    }
    cached_arch().dispatch(Kernel(depth, wse))
}

// ---------------------------------------------------------------------------
// 2. Horizontal cell-constant evaluation (exact binary32 plot order)
// ---------------------------------------------------------------------------

/// Vectorized horizontal cell-constant evaluation on a contiguous chunk.
/// Preserves exact IEEE-754 `value >= ground + 0.001_f32`, `value - ground`,
/// overflow detection, and strict `threshold` cutoff.
pub(crate) fn horizontal_eval_chunk(
    owner: &[u32],
    ground: &[f32],
    values: &[f32],
    threshold: f32,
    depth: &mut [f32],
    wse: &mut [f32],
) -> Result<(), MapError> {
    struct Kernel<'a> {
        owner: &'a [u32],
        ground: &'a [f32],
        values: &'a [f32],
        threshold: f32,
        depth: &'a mut [f32],
        wse: &'a mut [f32],
    }
    impl WithSimd for Kernel<'_> {
        type Output = Result<(), MapError>;
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
            let lanes = S::F32_LANES;
            let (o_head, o_tail) = S::as_simd_u32s(self.owner);
            let (g_head, g_tail) = S::as_simd_f32s(self.ground);
            let (d_head, d_tail) = S::as_mut_simd_f32s(self.depth);
            let (w_head, w_tail) = S::as_mut_simd_f32s(self.wse);
            let tol = simd.splat_f32s(0.001_f32);
            let inf = simd.splat_f32s(f32::INFINITY);
            let thresh_v = simd.splat_f32s(self.threshold);
            let use_thresh = self.threshold != 0.0;
            let zero_u = simd.splat_u32s(0);
            let one_u = simd.splat_u32s(1);
            let mut overflow_u = zero_u;
            let mut gathered = [0.0_f32; 16];

            for (chunk_idx, ((&g_vec, d_slot), w_slot)) in g_head
                .iter()
                .zip(d_head.iter_mut())
                .zip(w_head.iter_mut())
                .enumerate()
            {
                let base = chunk_idx * lanes;
                let o_slice = &self.owner[base..base + lanes];
                let o0 = o_slice[0];
                let val_vec = if o_slice[1..].iter().all(|&x| x == o0) {
                    if o0 == 0 {
                        continue;
                    }
                    simd.splat_f32s(self.values[o0 as usize - 1])
                } else {
                    for lane in 0..lanes {
                        let lbl = o_slice[lane] as usize;
                        gathered[lane] = if lbl == 0 {
                            f32::NAN
                        } else {
                            self.values[lbl - 1]
                        };
                    }
                    S::as_simd_f32s(&gathered[..lanes]).0[0]
                };
                let g_fin = simd.less_than_f32s(simd.abs_f32s(g_vec), inf);
                let v_ok = simd.equal_f32s(val_vec, val_vec);
                let active = simd.and_m32s(g_fin, v_ok);
                let delta = simd.sub_f32s(val_vec, g_vec);
                let overflow = simd.and_m32s(active, simd.equal_f32s(simd.abs_f32s(delta), inf));
                overflow_u = simd.or_u32s(overflow_u, simd.select_u32s(overflow, one_u, zero_u));
                let g_plus_tol = simd.add_f32s(g_vec, tol);
                let mut vis =
                    simd.and_m32s(active, simd.greater_than_or_equal_f32s(val_vec, g_plus_tol));
                if use_thresh {
                    vis = simd.and_m32s(vis, simd.greater_than_f32s(delta, thresh_v));
                }
                *d_slot = simd.select_f32s(vis, delta, *d_slot);
                *w_slot = simd.select_f32s(vis, val_vec, *w_slot);
            }
            if any_u32_nonzero::<S>(overflow_u) {
                return Err(MapError::Invalid("float32 depth overflow".into()));
            }
            let _ = o_head;

            for (((&lbl, &g), d), w) in o_tail
                .iter()
                .zip(g_tail.iter())
                .zip(d_tail.iter_mut())
                .zip(w_tail.iter_mut())
            {
                let label = lbl as usize;
                if label == 0 || !g.is_finite() {
                    continue;
                }
                let value = self.values[label - 1];
                if value.is_nan() {
                    continue;
                }
                let delta = value - g;
                if delta.is_infinite() {
                    return Err(MapError::Invalid("float32 depth overflow".into()));
                }
                if value >= g + 0.001_f32 && (!use_thresh || delta > self.threshold) {
                    *d = delta;
                    *w = value;
                }
            }
            Ok(())
        }
    }
    cached_arch().dispatch(Kernel {
        owner,
        ground,
        values,
        threshold,
        depth,
        wse,
    })
}

// ---------------------------------------------------------------------------
// 3. Velocity derived products & NaN-safe max accumulation (0 ULP exact)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DerivedKind {
    DepthXVelocity,
    DepthXVelocitySquared,
    Froude,
}

/// Computes one derived product over `depth[..n]` and `velocity[..n]` into `out[..n]`.
/// Preserves exact scalar IEEE-754 operation order (`0 ULP` bitwise match, including NaN).
pub(crate) fn derive_product_chunk(
    kind: DerivedKind,
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
    out: &mut [f32],
) {
    let n = depth.len().min(velocity.len()).min(out.len());
    let depth = &depth[..n];
    let velocity = &velocity[..n];
    let out = &mut out[..n];

    match kind {
        DerivedKind::DepthXVelocity => {
            struct K<'a>(&'a [f32], &'a [f32], &'a mut [f32]);
            impl WithSimd for K<'_> {
                type Output = ();
                #[inline(always)]
                fn with_simd<S: Simd>(self, simd: S) {
                    let (dh, dt) = S::as_simd_f32s(self.0);
                    let (vh, vt) = S::as_simd_f32s(self.1);
                    let (oh, ot) = S::as_mut_simd_f32s(self.2);
                    let nan = simd.splat_f32s(f32::NAN);
                    for ((&d, &v), o) in dh.iter().zip(vh.iter()).zip(oh.iter_mut()) {
                        let ok = simd.and_m32s(simd.equal_f32s(d, d), simd.equal_f32s(v, v));
                        let prod = simd.mul_f32s(d, v);
                        *o = simd.select_f32s(ok, prod, nan);
                    }
                    for ((&d, &v), o) in dt.iter().zip(vt.iter()).zip(ot.iter_mut()) {
                        *o = if d.is_nan() || v.is_nan() {
                            f32::NAN
                        } else {
                            d * v
                        };
                    }
                }
            }
            cached_arch().dispatch(K(depth, velocity, out));
        }
        DerivedKind::DepthXVelocitySquared => {
            struct K<'a>(&'a [f32], &'a [f32], &'a mut [f32]);
            impl WithSimd for K<'_> {
                type Output = ();
                #[inline(always)]
                fn with_simd<S: Simd>(self, simd: S) {
                    let (dh, dt) = S::as_simd_f32s(self.0);
                    let (vh, vt) = S::as_simd_f32s(self.1);
                    let (oh, ot) = S::as_mut_simd_f32s(self.2);
                    let nan = simd.splat_f32s(f32::NAN);
                    for ((&d, &v), o) in dh.iter().zip(vh.iter()).zip(oh.iter_mut()) {
                        let ok = simd.and_m32s(simd.equal_f32s(d, d), simd.equal_f32s(v, v));
                        let dv = simd.mul_f32s(d, v);
                        let dv2 = simd.mul_f32s(dv, v);
                        *o = simd.select_f32s(ok, dv2, nan);
                    }
                    for ((&d, &v), o) in dt.iter().zip(vt.iter()).zip(ot.iter_mut()) {
                        *o = if d.is_nan() || v.is_nan() {
                            f32::NAN
                        } else {
                            (d * v) * v
                        };
                    }
                }
            }
            cached_arch().dispatch(K(depth, velocity, out));
        }
        DerivedKind::Froude => {
            // Froude = (f64::from(v) / f64::from(g * d).sqrt()) as f32
            // Vectorize f64 sqrt + div across S::F64_LANES (8 on AVX-512, 4 on AVX2).
            struct K<'a>(&'a [f32], &'a [f32], f32, &'a mut [f32]);
            impl WithSimd for K<'_> {
                type Output = ();
                #[inline(always)]
                fn with_simd<S: Simd>(self, simd: S) {
                    let lanes = S::F64_LANES;
                    let g = self.2;
                    let chunks = self.0.len() / lanes;
                    let mut gd_f64 = [0.0_f64; 8];
                    let mut v_f64 = [0.0_f64; 8];
                    let mut res_f64 = [0.0_f64; 8];
                    for chunk in 0..chunks {
                        let base = chunk * lanes;
                        let mut any_valid = false;
                        for lane in 0..lanes {
                            let d = self.0[base + lane];
                            let v = self.1[base + lane];
                            if d.is_nan() || v.is_nan() {
                                gd_f64[lane] = 1.0;
                                v_f64[lane] = f64::NAN;
                            } else {
                                any_valid = true;
                                gd_f64[lane] = f64::from(g * d);
                                v_f64[lane] = f64::from(v);
                            }
                        }
                        if !any_valid {
                            self.3[base..base + lanes].fill(f32::NAN);
                            continue;
                        }
                        let gd_v = S::as_simd_f64s(&gd_f64[..lanes]).0[0];
                        let v_v = S::as_simd_f64s(&v_f64[..lanes]).0[0];
                        let root = simd.sqrt_f64s(gd_v);
                        let fr = simd.div_f64s(v_v, root);
                        {
                            let (dst, _) = S::as_mut_simd_f64s(&mut res_f64[..lanes]);
                            dst[0] = fr;
                        }
                        for (lane, &res) in res_f64.iter().enumerate().take(lanes) {
                            let d = self.0[base + lane];
                            let v = self.1[base + lane];
                            self.3[base + lane] = if d.is_nan() || v.is_nan() {
                                f32::NAN
                            } else {
                                res as f32
                            };
                        }
                    }
                    let tail_start = chunks * lanes;
                    for i in tail_start..self.0.len() {
                        let d = self.0[i];
                        let v = self.1[i];
                        self.3[i] = if d.is_nan() || v.is_nan() {
                            f32::NAN
                        } else {
                            (f64::from(v) / f64::from(g * d).sqrt()) as f32
                        };
                    }
                }
            }
            cached_arch().dispatch(K(depth, velocity, gravity, out));
        }
    }
}

/// Vectorized pixelwise max accumulation preserving exact NaN and signed-zero rules:
/// `if !v.is_nan() && (a.is_nan() || v > *a) { *a = v; }`.
pub(crate) fn accumulate_max_chunk(acc: &mut [f32], values: &[f32]) {
    let n = acc.len().min(values.len());
    struct K<'a>(&'a mut [f32], &'a [f32]);
    impl WithSimd for K<'_> {
        type Output = ();
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) {
            let (ah, at) = S::as_mut_simd_f32s(self.0);
            let (vh, vt) = S::as_simd_f32s(self.1);
            for (a, &v) in ah.iter_mut().zip(vh.iter()) {
                let cur = *a;
                let v_ok = simd.equal_f32s(v, v);
                let a_nan = simd.not_m32s(simd.equal_f32s(cur, cur));
                let v_gt_a = simd.greater_than_f32s(v, cur);
                let take = simd.and_m32s(v_ok, simd.or_m32s(a_nan, v_gt_a));
                *a = simd.select_f32s(take, v, cur);
            }
            for (a, &v) in at.iter_mut().zip(vt.iter()) {
                if !v.is_nan() && (a.is_nan() || v > *a) {
                    *a = v;
                }
            }
        }
    }
    cached_arch().dispatch(K(&mut acc[..n], &values[..n]));
}

/// Fused single-pass derived-product max reduction (zero intermediate allocations!).
/// Updates `dv_max`, `dv2_max`, and `froude_max` (whichever are `Some`) in one pass over
/// `depth` and `velocity` chunks. Bit-exact `0 ULP` match to separate derive + accumulate_max.
pub(crate) fn accumulate_derived_max_fused_chunk(
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
    mut dv_max: Option<&mut [f32]>,
    mut dv2_max: Option<&mut [f32]>,
    mut froude_max: Option<&mut [f32]>,
) {
    let n = depth.len().min(velocity.len());
    let depth = &depth[..n];
    let velocity = &velocity[..n];

    // Process D*V and D*V^2 together in S::F32_LANES (16 on AVX-512, 8 on AVX2).
    if dv_max.is_some() || dv2_max.is_some() {
        struct K<'a> {
            depth: &'a [f32],
            velocity: &'a [f32],
            dv: Option<&'a mut [f32]>,
            dv2: Option<&'a mut [f32]>,
        }
        impl WithSimd for K<'_> {
            type Output = ();
            #[inline(always)]
            fn with_simd<S: Simd>(mut self, simd: S) {
                let (dh, dt) = S::as_simd_f32s(self.depth);
                let (vh, vt) = S::as_simd_f32s(self.velocity);
                match (self.dv.as_deref_mut(), self.dv2.as_deref_mut()) {
                    (Some(dv_s), Some(dv2_s)) => {
                        let (dvh, dvt) = S::as_mut_simd_f32s(&mut dv_s[..self.depth.len()]);
                        let (dv2h, dv2t) = S::as_mut_simd_f32s(&mut dv2_s[..self.depth.len()]);
                        for (((&d, &v), a1), a2) in dh
                            .iter()
                            .zip(vh.iter())
                            .zip(dvh.iter_mut())
                            .zip(dv2h.iter_mut())
                        {
                            let ok = simd.and_m32s(simd.equal_f32s(d, d), simd.equal_f32s(v, v));
                            let p1 = simd.mul_f32s(d, v);
                            let p2 = simd.mul_f32s(p1, v);

                            let c1 = *a1;
                            let p1_ok = simd.and_m32s(ok, simd.equal_f32s(p1, p1));
                            let t1 = simd.and_m32s(
                                p1_ok,
                                simd.or_m32s(
                                    simd.not_m32s(simd.equal_f32s(c1, c1)),
                                    simd.greater_than_f32s(p1, c1),
                                ),
                            );
                            *a1 = simd.select_f32s(t1, p1, c1);

                            let c2 = *a2;
                            let p2_ok = simd.and_m32s(ok, simd.equal_f32s(p2, p2));
                            let t2 = simd.and_m32s(
                                p2_ok,
                                simd.or_m32s(
                                    simd.not_m32s(simd.equal_f32s(c2, c2)),
                                    simd.greater_than_f32s(p2, c2),
                                ),
                            );
                            *a2 = simd.select_f32s(t2, p2, c2);
                        }
                        for (((&d, &v), a1), a2) in dt
                            .iter()
                            .zip(vt.iter())
                            .zip(dvt.iter_mut())
                            .zip(dv2t.iter_mut())
                        {
                            if !d.is_nan() && !v.is_nan() {
                                let p1 = d * v;
                                if !p1.is_nan() && (a1.is_nan() || p1 > *a1) {
                                    *a1 = p1;
                                }
                                let p2 = p1 * v;
                                if !p2.is_nan() && (a2.is_nan() || p2 > *a2) {
                                    *a2 = p2;
                                }
                            }
                        }
                    }
                    (Some(dv_s), None) => {
                        let (dvh, dvt) = S::as_mut_simd_f32s(&mut dv_s[..self.depth.len()]);
                        for ((&d, &v), a1) in dh.iter().zip(vh.iter()).zip(dvh.iter_mut()) {
                            let ok = simd.and_m32s(simd.equal_f32s(d, d), simd.equal_f32s(v, v));
                            let p1 = simd.mul_f32s(d, v);
                            let c1 = *a1;
                            let p1_ok = simd.and_m32s(ok, simd.equal_f32s(p1, p1));
                            let t1 = simd.and_m32s(
                                p1_ok,
                                simd.or_m32s(
                                    simd.not_m32s(simd.equal_f32s(c1, c1)),
                                    simd.greater_than_f32s(p1, c1),
                                ),
                            );
                            *a1 = simd.select_f32s(t1, p1, c1);
                        }
                        for ((&d, &v), a1) in dt.iter().zip(vt.iter()).zip(dvt.iter_mut()) {
                            if !d.is_nan() && !v.is_nan() {
                                let p1 = d * v;
                                if !p1.is_nan() && (a1.is_nan() || p1 > *a1) {
                                    *a1 = p1;
                                }
                            }
                        }
                    }
                    (None, Some(dv2_s)) => {
                        let (dv2h, dv2t) = S::as_mut_simd_f32s(&mut dv2_s[..self.depth.len()]);
                        for ((&d, &v), a2) in dh.iter().zip(vh.iter()).zip(dv2h.iter_mut()) {
                            let ok = simd.and_m32s(simd.equal_f32s(d, d), simd.equal_f32s(v, v));
                            let p2 = simd.mul_f32s(simd.mul_f32s(d, v), v);
                            let c2 = *a2;
                            let p2_ok = simd.and_m32s(ok, simd.equal_f32s(p2, p2));
                            let t2 = simd.and_m32s(
                                p2_ok,
                                simd.or_m32s(
                                    simd.not_m32s(simd.equal_f32s(c2, c2)),
                                    simd.greater_than_f32s(p2, c2),
                                ),
                            );
                            *a2 = simd.select_f32s(t2, p2, c2);
                        }
                        for ((&d, &v), a2) in dt.iter().zip(vt.iter()).zip(dv2t.iter_mut()) {
                            if !d.is_nan() && !v.is_nan() {
                                let p2 = (d * v) * v;
                                if !p2.is_nan() && (a2.is_nan() || p2 > *a2) {
                                    *a2 = p2;
                                }
                            }
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        cached_arch().dispatch(K {
            depth,
            velocity,
            dv: dv_max.take(),
            dv2: dv2_max.take(),
        });
    }

    // Froude in S::F64_LANES (8 on AVX-512, 4 on AVX2).
    if let Some(fr_acc) = froude_max.take() {
        struct FroudeMax<'a>(&'a [f32], &'a [f32], f32, &'a mut [f32]);
        impl WithSimd for FroudeMax<'_> {
            type Output = ();
            #[inline(always)]
            fn with_simd<S: Simd>(self, simd: S) {
                let lanes = S::F64_LANES;
                let g = self.2;
                let n = self.0.len();
                let chunks = n / lanes;
                let mut gd_f64 = [0.0_f64; 8];
                let mut v_f64 = [0.0_f64; 8];
                let mut res_f64 = [0.0_f64; 8];
                for chunk in 0..chunks {
                    let base = chunk * lanes;
                    let mut any_valid = false;
                    for lane in 0..lanes {
                        let d = self.0[base + lane];
                        let v = self.1[base + lane];
                        if d.is_nan() || v.is_nan() {
                            gd_f64[lane] = 1.0;
                            v_f64[lane] = f64::NAN;
                        } else {
                            any_valid = true;
                            gd_f64[lane] = f64::from(g * d);
                            v_f64[lane] = f64::from(v);
                        }
                    }
                    if !any_valid {
                        continue;
                    }
                    let gd_v = S::as_simd_f64s(&gd_f64[..lanes]).0[0];
                    let v_v = S::as_simd_f64s(&v_f64[..lanes]).0[0];
                    let fr = simd.div_f64s(v_v, simd.sqrt_f64s(gd_v));
                    {
                        let (dst, _) = S::as_mut_simd_f64s(&mut res_f64[..lanes]);
                        dst[0] = fr;
                    }
                    for (lane, &res) in res_f64.iter().enumerate().take(lanes) {
                        let d = self.0[base + lane];
                        let v = self.1[base + lane];
                        if !d.is_nan() && !v.is_nan() {
                            let val = res as f32;
                            let a = &mut self.3[base + lane];
                            if !val.is_nan() && (a.is_nan() || val > *a) {
                                *a = val;
                            }
                        }
                    }
                }
                for i in chunks * lanes..n {
                    let d = self.0[i];
                    let v = self.1[i];
                    if !d.is_nan() && !v.is_nan() {
                        let val = (f64::from(v) / f64::from(g * d).sqrt()) as f32;
                        let a = &mut self.3[i];
                        if !val.is_nan() && (a.is_nan() || val > *a) {
                            *a = val;
                        }
                    }
                }
            }
        }
        cached_arch().dispatch(FroudeMax(depth, velocity, gravity, &mut fr_acc[..n]));
    }
}

// ---------------------------------------------------------------------------
// 4. Whole-simulation SoA pixel step (2D cells & storage-area pools)
// ---------------------------------------------------------------------------

/// Packs `wet: bool` (bit 0) and `periods: u8` (bits 1..9, saturating at 255) into a `u32`.
pub(crate) const STATE_WET_BIT: u32 = 1;
pub(crate) const STATE_PERIOD_SHIFT: u32 = 1;
pub(crate) const STATE_PERIOD_MAX: u32 = 255;

/// Vectorized whole-simulation step for 2D-cell-owned pixels (with cell gate).
/// Returns count of pixels whose plotted depth equals `threshold`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn whole_sim_step_2d_chunk(
    source: &[u32],
    ground: &[f32],
    values: &[f32],
    gate: &[f32],
    position: u32,
    threshold: f32,
    first: &mut [u32],
    last: &mut [u32],
    count: &mut [u32],
    state: &mut [u32],
) -> Result<u64, MapError> {
    struct K<'a> {
        source: &'a [u32],
        ground: &'a [f32],
        values: &'a [f32],
        gate: &'a [f32],
        position: u32,
        threshold: f32,
        first: &'a mut [u32],
        last: &'a mut [u32],
        count: &'a mut [u32],
        state: &'a mut [u32],
    }
    impl WithSimd for K<'_> {
        type Output = Result<u64, MapError>;
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
            let lanes = S::F32_LANES;
            let n = self.source.len();
            let (g_head, g_tail) = S::as_simd_f32s(self.ground);
            let (f_head, f_tail) = S::as_mut_simd_u32s(self.first);
            let (l_head, l_tail) = S::as_mut_simd_u32s(self.last);
            let (c_head, c_tail) = S::as_mut_simd_u32s(self.count);
            let (s_head, s_tail) = S::as_mut_simd_u32s(self.state);

            let tol = simd.splat_f32s(0.001_f32);
            let inf = simd.splat_f32s(f32::INFINITY);
            let thresh_v = simd.splat_f32s(self.threshold);
            let pos_v = simd.splat_u32s(self.position);
            let never_v = simd.splat_u32s(u32::MAX);
            let zero_u = simd.splat_u32s(0);
            let one_u = simd.splat_u32s(1);
            let period_inc_u = simd.splat_u32s(1 << STATE_PERIOD_SHIFT);
            let period_max_shifted = simd.splat_u32s(STATE_PERIOD_MAX << STATE_PERIOD_SHIFT);
            let period_mask = simd.splat_u32s(!STATE_WET_BIT);

            let mut equal_v = zero_u;
            let mut overflow_u = zero_u;
            let mut val_buf = [0.0_f32; 16];
            let mut gate_buf = [0.0_f32; 16];

            for (chunk_idx, ((((&g_vec, f_slot), l_slot), c_slot), s_slot)) in g_head
                .iter()
                .zip(f_head.iter_mut())
                .zip(l_head.iter_mut())
                .zip(c_head.iter_mut())
                .zip(s_head.iter_mut())
                .enumerate()
            {
                let base = chunk_idx * lanes;
                let s_slice = &self.source[base..base + lanes];
                let s0 = s_slice[0];
                let (val_v, gate_v) = if s_slice[1..].iter().all(|&x| x == s0) {
                    let v0 = self.values[s0 as usize];
                    let g0 = self.gate[s0 as usize];
                    if v0.partial_cmp(&g0) != Some(std::cmp::Ordering::Greater) {
                        *s_slot = simd.and_u32s(*s_slot, period_mask);
                        continue;
                    }
                    (simd.splat_f32s(v0), simd.splat_f32s(g0))
                } else {
                    for lane in 0..lanes {
                        let src = s_slice[lane] as usize;
                        val_buf[lane] = self.values[src];
                        gate_buf[lane] = self.gate[src];
                    }
                    (
                        S::as_simd_f32s(&val_buf[..lanes]).0[0],
                        S::as_simd_f32s(&gate_buf[..lanes]).0[0],
                    )
                };

                // Cell gate: value > gate[source] (NaN fails > automatically)
                let passes = simd.greater_than_f32s(val_v, gate_v);
                // ground is finite by prepare(); still check val not NaN via passes
                let delta = simd.sub_f32s(val_v, g_vec);
                let overflow = simd.and_m32s(passes, simd.equal_f32s(simd.abs_f32s(delta), inf));
                overflow_u = simd.or_u32s(overflow_u, simd.select_u32s(overflow, one_u, zero_u));
                let plotted = simd.and_m32s(
                    passes,
                    simd.greater_than_or_equal_f32s(val_v, simd.add_f32s(g_vec, tol)),
                );
                let wet = simd.and_m32s(plotted, simd.greater_than_f32s(delta, thresh_v));
                let eq = simd.and_m32s(plotted, simd.equal_f32s(delta, thresh_v));
                equal_v = simd.add_u32s(equal_v, simd.select_u32s(eq, one_u, zero_u));

                // Update accumulators branchlessly
                let f_cur = *f_slot;
                let is_never = simd.equal_u32s(f_cur, never_v);
                *f_slot = simd.select_u32s(simd.and_m32s(wet, is_never), pos_v, f_cur);
                *l_slot = simd.select_u32s(wet, pos_v, *l_slot);
                *c_slot = simd.add_u32s(*c_slot, simd.select_u32s(wet, one_u, zero_u));

                // Update state: bit 0 = wet, bits 1..9 = periods (saturating at 255)
                let s_cur = *s_slot;
                let was_wet_u = simd.and_u32s(s_cur, one_u);
                let was_dry = simd.equal_u32s(was_wet_u, zero_u);
                let new_period = simd.and_m32s(wet, was_dry);
                let periods_shifted = simd.and_u32s(s_cur, period_mask);
                let at_max = simd.equal_u32s(periods_shifted, period_max_shifted);
                let inc_period = simd.and_m32s(new_period, simd.not_m32s(at_max));
                let next_periods = simd.add_u32s(
                    periods_shifted,
                    simd.select_u32s(inc_period, period_inc_u, zero_u),
                );
                let next_wet = simd.select_u32s(wet, one_u, zero_u);
                *s_slot = simd.or_u32s(next_periods, next_wet);
            }
            if any_u32_nonzero::<S>(overflow_u) {
                return Err(MapError::Invalid("float32 depth overflow".into()));
            }

            let mut equal = sum_u32_lanes::<S>(equal_v) as u64;
            let tail_start = n - g_tail.len();
            for (k, ((((&g, f), l), c), s)) in g_tail
                .iter()
                .zip(f_tail.iter_mut())
                .zip(l_tail.iter_mut())
                .zip(c_tail.iter_mut())
                .zip(s_tail.iter_mut())
                .enumerate()
            {
                let src = self.source[tail_start + k] as usize;
                let value = self.values[src];
                if value.partial_cmp(&self.gate[src]) != Some(std::cmp::Ordering::Greater) {
                    *s &= !STATE_WET_BIT;
                    continue;
                }
                let depth = crate::horizontal::plot(value, g)?;
                let wet = depth.is_some_and(|d| d > self.threshold);
                if wet {
                    if *f == u32::MAX {
                        *f = self.position;
                    }
                    if (*s & STATE_WET_BIT) == 0 {
                        let p = (*s >> STATE_PERIOD_SHIFT).min(STATE_PERIOD_MAX);
                        let p_next = (p + 1).min(STATE_PERIOD_MAX);
                        *s = (p_next << STATE_PERIOD_SHIFT) | STATE_WET_BIT;
                    } else {
                        *s |= STATE_WET_BIT;
                    }
                    *l = self.position;
                    *c += 1;
                } else {
                    *s &= !STATE_WET_BIT;
                }
                equal += u64::from(depth == Some(self.threshold));
            }
            Ok(equal)
        }
    }
    cached_arch().dispatch(K {
        source,
        ground,
        values,
        gate,
        position,
        threshold,
        first,
        last,
        count,
        state,
    })
}

/// Vectorized whole-simulation step for storage-area level-pool pixels (no cell gate).
#[allow(clippy::too_many_arguments)]
pub(crate) fn whole_sim_step_storage_chunk(
    source: &[u32],
    ground: &[f32],
    storage_values: &[f32],
    position: u32,
    threshold: f32,
    first: &mut [u32],
    last: &mut [u32],
    count: &mut [u32],
    state: &mut [u32],
) -> Result<u64, MapError> {
    struct K<'a> {
        source: &'a [u32],
        ground: &'a [f32],
        values: &'a [f32],
        position: u32,
        threshold: f32,
        first: &'a mut [u32],
        last: &'a mut [u32],
        count: &'a mut [u32],
        state: &'a mut [u32],
    }
    impl WithSimd for K<'_> {
        type Output = Result<u64, MapError>;
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
            let lanes = S::F32_LANES;
            let n = self.source.len();
            let (g_head, g_tail) = S::as_simd_f32s(self.ground);
            let (f_head, f_tail) = S::as_mut_simd_u32s(self.first);
            let (l_head, l_tail) = S::as_mut_simd_u32s(self.last);
            let (c_head, c_tail) = S::as_mut_simd_u32s(self.count);
            let (s_head, s_tail) = S::as_mut_simd_u32s(self.state);

            let tol = simd.splat_f32s(0.001_f32);
            let inf = simd.splat_f32s(f32::INFINITY);
            let thresh_v = simd.splat_f32s(self.threshold);
            let pos_v = simd.splat_u32s(self.position);
            let never_v = simd.splat_u32s(u32::MAX);
            let zero_u = simd.splat_u32s(0);
            let one_u = simd.splat_u32s(1);
            let period_inc_u = simd.splat_u32s(1 << STATE_PERIOD_SHIFT);
            let period_max_shifted = simd.splat_u32s(STATE_PERIOD_MAX << STATE_PERIOD_SHIFT);
            let period_mask = simd.splat_u32s(!STATE_WET_BIT);

            let mut equal_v = zero_u;
            let mut overflow_u = zero_u;
            let mut val_buf = [0.0_f32; 16];
            let single = self.values.len() == 1;
            let single_v = if single {
                simd.splat_f32s(self.values[0])
            } else {
                simd.splat_f32s(f32::NAN)
            };

            for (chunk_idx, ((((&g_vec, f_slot), l_slot), c_slot), s_slot)) in g_head
                .iter()
                .zip(f_head.iter_mut())
                .zip(l_head.iter_mut())
                .zip(c_head.iter_mut())
                .zip(s_head.iter_mut())
                .enumerate()
            {
                let val_v = if single {
                    single_v
                } else {
                    let base = chunk_idx * lanes;
                    let s_slice = &self.source[base..base + lanes];
                    let s0 = s_slice[0];
                    if s_slice[1..].iter().all(|&x| x == s0) {
                        simd.splat_f32s(self.values[s0 as usize])
                    } else {
                        for lane in 0..lanes {
                            val_buf[lane] = self.values[s_slice[lane] as usize];
                        }
                        S::as_simd_f32s(&val_buf[..lanes]).0[0]
                    }
                };
                let v_ok = simd.equal_f32s(val_v, val_v);
                let delta = simd.sub_f32s(val_v, g_vec);
                let overflow = simd.and_m32s(v_ok, simd.equal_f32s(simd.abs_f32s(delta), inf));
                overflow_u = simd.or_u32s(overflow_u, simd.select_u32s(overflow, one_u, zero_u));
                let plotted = simd.and_m32s(
                    v_ok,
                    simd.greater_than_or_equal_f32s(val_v, simd.add_f32s(g_vec, tol)),
                );
                let wet = simd.and_m32s(plotted, simd.greater_than_f32s(delta, thresh_v));
                let eq = simd.and_m32s(plotted, simd.equal_f32s(delta, thresh_v));
                equal_v = simd.add_u32s(equal_v, simd.select_u32s(eq, one_u, zero_u));

                let f_cur = *f_slot;
                let is_never = simd.equal_u32s(f_cur, never_v);
                *f_slot = simd.select_u32s(simd.and_m32s(wet, is_never), pos_v, f_cur);
                *l_slot = simd.select_u32s(wet, pos_v, *l_slot);
                *c_slot = simd.add_u32s(*c_slot, simd.select_u32s(wet, one_u, zero_u));

                let s_cur = *s_slot;
                let was_dry = simd.equal_u32s(simd.and_u32s(s_cur, one_u), zero_u);
                let new_period = simd.and_m32s(wet, was_dry);
                let periods_shifted = simd.and_u32s(s_cur, period_mask);
                let at_max = simd.equal_u32s(periods_shifted, period_max_shifted);
                let inc_period = simd.and_m32s(new_period, simd.not_m32s(at_max));
                let next_periods = simd.add_u32s(
                    periods_shifted,
                    simd.select_u32s(inc_period, period_inc_u, zero_u),
                );
                *s_slot = simd.or_u32s(next_periods, simd.select_u32s(wet, one_u, zero_u));
            }
            if any_u32_nonzero::<S>(overflow_u) {
                return Err(MapError::Invalid("float32 depth overflow".into()));
            }

            let mut equal = sum_u32_lanes::<S>(equal_v) as u64;
            let tail_start = n - g_tail.len();
            for (k, ((((&g, f), l), c), s)) in g_tail
                .iter()
                .zip(f_tail.iter_mut())
                .zip(l_tail.iter_mut())
                .zip(c_tail.iter_mut())
                .zip(s_tail.iter_mut())
                .enumerate()
            {
                let value = self.values[self.source[tail_start + k] as usize];
                let depth = crate::horizontal::plot(value, g)?;
                let wet = depth.is_some_and(|d| d > self.threshold);
                if wet {
                    if *f == u32::MAX {
                        *f = self.position;
                    }
                    if (*s & STATE_WET_BIT) == 0 {
                        let p = (*s >> STATE_PERIOD_SHIFT).min(STATE_PERIOD_MAX);
                        let p_next = (p + 1).min(STATE_PERIOD_MAX);
                        *s = (p_next << STATE_PERIOD_SHIFT) | STATE_WET_BIT;
                    } else {
                        *s |= STATE_WET_BIT;
                    }
                    *l = self.position;
                    *c += 1;
                } else {
                    *s &= !STATE_WET_BIT;
                }
                equal += u64::from(depth == Some(self.threshold));
            }
            Ok(equal)
        }
    }
    cached_arch().dispatch(K {
        source,
        ground,
        values: storage_values,
        position,
        threshold,
        first,
        last,
        count,
        state,
    })
}

// ---------------------------------------------------------------------------
// 5. Storage-area level-pool SIMD evaluation
// ---------------------------------------------------------------------------

/// Vectorized level-pool evaluation on contiguous storage-area pixels, returning
/// `(visible_count, flooded_count)`. Computes `delta` and `vis` in AVX-512/AVX2
/// and scatters visible pixels into `depth` and `wse`.
pub(crate) fn storage_area_apply_slice(
    pixels: &[usize],
    labels: &[u32],
    ground: &[f32],
    values: &[f32],
    threshold: f32,
    depth: &mut [f32],
    wse: &mut [f32],
) -> Result<(usize, usize), MapError> {
    struct K<'a> {
        pixels: &'a [usize],
        labels: &'a [u32],
        ground: &'a [f32],
        values: &'a [f32],
        threshold: f32,
        depth: &'a mut [f32],
        wse: &'a mut [f32],
    }
    impl WithSimd for K<'_> {
        type Output = Result<(usize, usize), MapError>;
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
            let lanes = S::F32_LANES;
            let n = self.pixels.len();
            let (g_head, g_tail) = S::as_simd_f32s(self.ground);
            let tol = simd.splat_f32s(0.001_f32);
            let inf = simd.splat_f32s(f32::INFINITY);
            let thresh_v = simd.splat_f32s(self.threshold);
            let use_thresh = self.threshold != 0.0;
            let ones = simd.splat_u32s(1);
            let zeros = simd.splat_u32s(0);
            let single = self.values.len() == 1;
            let single_v = if single {
                simd.splat_f32s(self.values[0])
            } else {
                simd.splat_f32s(f32::NAN)
            };

            let mut overflow_u = zeros;
            let mut val_buf = [0.0_f32; 16];
            let mut delta_buf = [0.0_f32; 16];
            let mut vis_buf = [0_u32; 16];
            let mut visible = 0_usize;
            let mut flooded = 0_usize;

            for (chunk_idx, &g_vec) in g_head.iter().enumerate() {
                let base = chunk_idx * lanes;
                let val_v = if single {
                    single_v
                } else {
                    for (lane, slot) in val_buf.iter_mut().enumerate().take(lanes) {
                        *slot = self.values[self.labels[base + lane] as usize];
                    }
                    S::as_simd_f32s(&val_buf[..lanes]).0[0]
                };
                let g_fin = simd.less_than_f32s(simd.abs_f32s(g_vec), inf);
                let delta = simd.sub_f32s(val_v, g_vec);
                let overflow = simd.and_m32s(g_fin, simd.equal_f32s(simd.abs_f32s(delta), inf));
                overflow_u = simd.or_u32s(overflow_u, simd.select_u32s(overflow, ones, zeros));
                let mut vis = simd.and_m32s(
                    g_fin,
                    simd.greater_than_or_equal_f32s(val_v, simd.add_f32s(g_vec, tol)),
                );
                if use_thresh {
                    vis = simd.and_m32s(vis, simd.greater_than_f32s(delta, thresh_v));
                }
                let vis_u = simd.select_u32s(vis, ones, zeros);
                if !any_u32_nonzero::<S>(vis_u) {
                    continue;
                }
                {
                    let (vb, _) = S::as_mut_simd_u32s(&mut vis_buf[..lanes]);
                    vb[0] = vis_u;
                    let (db, _) = S::as_mut_simd_f32s(&mut delta_buf[..lanes]);
                    db[0] = delta;
                }
                for lane in 0..lanes {
                    if vis_buf[lane] != 0 {
                        let p = self.pixels[base + lane];
                        if !self.depth[p].is_nan() || !self.wse[p].is_nan() {
                            return Err(MapError::Internal(
                                "storage-area pixel already rendered by a 2D cell".into(),
                            ));
                        }
                        let d_val = delta_buf[lane];
                        let w_val = if single {
                            self.values[0]
                        } else {
                            val_buf[lane]
                        };
                        self.depth[p] = d_val;
                        self.wse[p] = w_val;
                        visible += 1;
                        if d_val > 0.0 && d_val <= 10000.0 {
                            flooded += 1;
                        }
                    }
                }
            }
            if any_u32_nonzero::<S>(overflow_u) {
                return Err(MapError::Invalid("float32 depth overflow".into()));
            }

            let tail_start = n - g_tail.len();
            for (k, &g) in g_tail.iter().enumerate() {
                if !g.is_finite() {
                    continue;
                }
                let idx = tail_start + k;
                let p = self.pixels[idx];
                let value = self.values[self.labels[idx] as usize];
                let delta = value - g;
                if delta.is_infinite() {
                    return Err(MapError::Invalid("float32 depth overflow".into()));
                }
                if value >= g + 0.001_f32 && (!use_thresh || delta > self.threshold) {
                    if !self.depth[p].is_nan() || !self.wse[p].is_nan() {
                        return Err(MapError::Internal(
                            "storage-area pixel already rendered by a 2D cell".into(),
                        ));
                    }
                    self.depth[p] = delta;
                    self.wse[p] = value;
                    visible += 1;
                    if delta > 0.0 && delta <= 10000.0 {
                        flooded += 1;
                    }
                }
            }
            Ok((visible, flooded))
        }
    }
    cached_arch().dispatch(K {
        pixels,
        labels,
        ground,
        values,
        threshold,
        depth,
        wse,
    })
}

// ---------------------------------------------------------------------------
// 6. final_tiff.rs aligned 2x2 GDAL AVERAGE overview row (0 ULP exact f64)
// ---------------------------------------------------------------------------

/// Specialized fast path for aligned 2x2 GDAL `AVERAGE` overview rows where
/// `row_a` and `row_b` are both present and weights are all 1.0.
/// Preserves the exact row-then-column `f64` sum order (`(s00 + s01) + (s10 + s11)`),
/// GDAL `ARE_REAL_EQUAL` nodata mask, and `replacement` value bit-for-bit.
pub(crate) fn overview_average_2x2_aligned_row(
    row0: &[f32],
    row1: &[f32],
    dst: &mut [f32],
    col_start: usize,
    nodata: f32,
    replace: f32,
) {
    struct K<'a>(&'a [f32], &'a [f32], &'a mut [f32], usize, f32, f32);
    impl WithSimd for K<'_> {
        type Output = ();
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) {
            let lanes = S::F64_LANES;
            let nodata = self.4;
            let replace = self.5;
            let eps2 = f32::EPSILON * 2.0;
            let n = self.2.len();
            let chunks = n / lanes;

            let mut total_buf = [0.0_f64; 8];
            let mut weight_buf = [0.0_f64; 8];
            let mut out_buf = [0.0_f64; 8];
            let mut has_any = [false; 8];

            for chunk in 0..chunks {
                let base = chunk * lanes;
                let mut any = false;
                for lane in 0..lanes {
                    let sx = (self.3 + base + lane) * 2;
                    let a = self.0[sx];
                    let b = self.0[sx + 1];
                    let c = self.1[sx];
                    let d = self.1[sx + 1];
                    let ma = a == nodata || (a - nodata).abs() < eps2 * (a + nodata).abs();
                    let mb = b == nodata || (b - nodata).abs() < eps2 * (b + nodata).abs();
                    let mc = c == nodata || (c - nodata).abs() < eps2 * (c + nodata).abs();
                    let md = d == nodata || (d - nodata).abs() < eps2 * (d + nodata).abs();
                    if ma && mb && mc && md {
                        has_any[lane] = false;
                        total_buf[lane] = 0.0;
                        weight_buf[lane] = 1.0;
                        continue;
                    }
                    any = true;
                    has_any[lane] = true;
                    // Exact row-then-column f64 accumulation order matching GDAL & final_tiff.rs
                    let mut sum0 = 0.0_f64;
                    let mut w0 = 0.0_f64;
                    if !ma {
                        sum0 = f64::from(a);
                        w0 = 1.0;
                    }
                    if !mb {
                        sum0 += f64::from(b);
                        w0 += 1.0;
                    }
                    let mut sum1 = 0.0_f64;
                    let mut w1 = 0.0_f64;
                    if !mc {
                        sum1 = f64::from(c);
                        w1 = 1.0;
                    }
                    if !md {
                        sum1 += f64::from(d);
                        w1 += 1.0;
                    }
                    total_buf[lane] = sum0 + sum1;
                    weight_buf[lane] = w0 + w1;
                }
                if !any {
                    continue;
                }
                let t_v = S::as_simd_f64s(&total_buf[..lanes]).0[0];
                let w_v = S::as_simd_f64s(&weight_buf[..lanes]).0[0];
                let q_v = simd.div_f64s(t_v, w_v);
                {
                    let (dst_b, _) = S::as_mut_simd_f64s(&mut out_buf[..lanes]);
                    dst_b[0] = q_v;
                }
                for lane in 0..lanes {
                    if has_any[lane] {
                        let v = out_buf[lane] as f32;
                        self.2[base + lane] = if v == nodata { replace } else { v };
                    }
                }
            }

            for i in chunks * lanes..n {
                let sx = (self.3 + i) * 2;
                let a = self.0[sx];
                let b = self.0[sx + 1];
                let c = self.1[sx];
                let d = self.1[sx + 1];
                let mut sum0 = 0.0_f64;
                let mut w0 = 0.0_f64;
                let mut count = 0_usize;
                if !(a == nodata || (a - nodata).abs() < eps2 * (a + nodata).abs()) {
                    count += 1;
                    w0 = 1.0;
                    sum0 = f64::from(a);
                }
                if !(b == nodata || (b - nodata).abs() < eps2 * (b + nodata).abs()) {
                    count += 1;
                    w0 += 1.0;
                    sum0 += f64::from(b);
                }
                let mut sum1 = 0.0_f64;
                let mut w1 = 0.0_f64;
                if !(c == nodata || (c - nodata).abs() < eps2 * (c + nodata).abs()) {
                    count += 1;
                    w1 = 1.0;
                    sum1 = f64::from(c);
                }
                if !(d == nodata || (d - nodata).abs() < eps2 * (d + nodata).abs()) {
                    count += 1;
                    w1 += 1.0;
                    sum1 += f64::from(d);
                }
                if count > 0 {
                    let v = ((sum0 + sum1) / (w0 + w1)) as f32;
                    self.2[i] = if v == nodata { replace } else { v };
                }
            }
        }
    }
    cached_arch().dispatch(K(row0, row1, dst, col_start, nodata, replace));
}

// ---------------------------------------------------------------------------
// 7. Plain-corner sloping cell evaluation (SoA cached weights, exact 0 ULP)
// ---------------------------------------------------------------------------

/// Vectorized horizontal fallback for a single sloping cell's owned pixels.
/// Preserves exact IEEE-754 `deliver_pixel(value, terrain, tolerance)` order.
pub(crate) fn sloping_horizontal_cell(
    value: f32,
    terrain: &[f32],
    tolerance: f32,
    depth_out: &mut [f32],
    wse_out: Option<&mut [f32]>,
    nodata_fill: f32,
) {
    assert_eq!(terrain.len(), depth_out.len());
    if let Some(w) = wse_out.as_ref() {
        assert_eq!(terrain.len(), w.len());
    }
    if !value.is_finite() || value == crate::sloping::NODATA {
        depth_out.fill(nodata_fill);
        if let Some(w) = wse_out {
            w.fill(nodata_fill);
        }
        return;
    }
    struct K<'a>(
        f32,
        &'a [f32],
        f32,
        &'a mut [f32],
        Option<&'a mut [f32]>,
        f32,
    );
    impl WithSimd for K<'_> {
        type Output = ();
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) {
            let K(val, terrain, tol, depth_out, wse_out, fill) = self;
            let (t_head, t_tail) = S::as_simd_f32s(terrain);
            let (d_head, d_tail) = S::as_mut_simd_f32s(depth_out);
            let val_v = simd.splat_f32s(val);
            let tol_v = simd.splat_f32s(tol);
            let inf_v = simd.splat_f32s(f32::INFINITY);
            let nd_v = simd.splat_f32s(crate::sloping::NODATA);
            let fill_v = simd.splat_f32s(fill);

            if let Some(wse) = wse_out {
                let (w_head, w_tail) = S::as_mut_simd_f32s(wse);
                for ((&t, d_slot), w_slot) in
                    t_head.iter().zip(d_head.iter_mut()).zip(w_head.iter_mut())
                {
                    let t_fin = simd.less_than_f32s(simd.abs_f32s(t), inf_v);
                    let t_ok = simd.not_m32s(simd.equal_f32s(t, nd_v));
                    let above = simd.greater_than_or_equal_f32s(val_v, simd.add_f32s(t, tol_v));
                    let vis = simd.and_m32s(simd.and_m32s(t_fin, t_ok), above);
                    *d_slot = simd.select_f32s(vis, simd.sub_f32s(val_v, t), fill_v);
                    *w_slot = simd.select_f32s(vis, val_v, fill_v);
                }
                for ((&t, d), w) in t_tail.iter().zip(d_tail.iter_mut()).zip(w_tail.iter_mut()) {
                    if let Some([delta, wv]) = crate::sloping::deliver_pixel(val, t, tol) {
                        *d = delta;
                        *w = wv;
                    } else {
                        *d = fill;
                        *w = fill;
                    }
                }
            } else {
                for (&t, d_slot) in t_head.iter().zip(d_head.iter_mut()) {
                    let t_fin = simd.less_than_f32s(simd.abs_f32s(t), inf_v);
                    let t_ok = simd.not_m32s(simd.equal_f32s(t, nd_v));
                    let above = simd.greater_than_or_equal_f32s(val_v, simd.add_f32s(t, tol_v));
                    let vis = simd.and_m32s(simd.and_m32s(t_fin, t_ok), above);
                    *d_slot = simd.select_f32s(vis, simd.sub_f32s(val_v, t), fill_v);
                }
                for (&t, d) in t_tail.iter().zip(d_tail.iter_mut()) {
                    *d =
                        crate::sloping::deliver_pixel(val, t, tol).map_or(fill, |[delta, _]| delta);
                }
            }
        }
    }
    cached_arch().dispatch(K(
        value,
        terrain,
        tolerance,
        depth_out,
        wse_out,
        nodata_fill,
    ));
}

/// Vectorized plain-corner sloping paint + `deliver_pixel` for one cell's owned
/// pixels using SoA weights (`weights_soa[k * len .. (k + 1) * len]`).
/// Bit-identical (`0 ULP`, no FMA contraction) to `paint_corner_values` + `deliver_pixel`.
pub(crate) fn sloping_paint_cell_soa(
    corner_values: &[f32],
    weights_soa: &[f32],
    terrain: &[f32],
    tolerance: f32,
    depth_out: &mut [f32],
    wse_out: Option<&mut [f32]>,
    nodata_fill: f32,
) {
    let len = terrain.len();
    let n = corner_values.len();
    assert_eq!(depth_out.len(), len);
    assert_eq!(weights_soa.len(), n * len);
    if let Some(w) = wse_out.as_ref() {
        assert_eq!(w.len(), len);
    }
    if n == 0 || len == 0 {
        depth_out.fill(nodata_fill);
        if let Some(w) = wse_out {
            w.fill(nodata_fill);
        }
        return;
    }
    let anchor = corner_values[0];
    // Pre-filter active corners once per cell in exact index order 0..n.
    let mut active_stack = [(0_usize, 0.0_f32); 16];
    let mut active_heap = Vec::new();
    let mut active_count = 0_usize;
    for (k, &val) in corner_values.iter().enumerate() {
        let diff = val - anchor;
        if diff != crate::sloping::NODATA {
            if n <= 16 {
                active_stack[active_count] = (k, diff);
                active_count += 1;
            } else {
                active_heap.push((k, diff));
            }
        }
    }
    let active: &[(usize, f32)] = if n <= 16 {
        &active_stack[..active_count]
    } else {
        &active_heap
    };
    if active.is_empty() {
        depth_out.fill(nodata_fill);
        if let Some(w) = wse_out {
            w.fill(nodata_fill);
        }
        return;
    }

    struct K<'a>(
        f32,
        &'a [(usize, f32)],
        &'a [f32],
        &'a [f32],
        f32,
        &'a mut [f32],
        Option<&'a mut [f32]>,
        f32,
    );
    impl WithSimd for K<'_> {
        type Output = ();
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) {
            let K(anchor, active, weights_soa, terrain, tol, depth_out, wse_out, fill) = self;
            let len = terrain.len();
            let lanes = S::F32_LANES;
            let chunks = len / lanes;
            let (t_head, _) = S::as_simd_f32s(terrain);
            let (d_head, _) = S::as_mut_simd_f32s(depth_out);
            let zero_v = simd.splat_f32s(0.0);
            let anchor_v = simd.splat_f32s(anchor);
            let tol_v = simd.splat_f32s(tol);
            let inf_v = simd.splat_f32s(f32::INFINITY);
            let nd_v = simd.splat_f32s(crate::sloping::NODATA);
            let fill_v = simd.splat_f32s(fill);

            if let Some(wse) = wse_out {
                let (w_head, _) = S::as_mut_simd_f32s(wse);
                for c in 0..chunks {
                    let mut delta = zero_v;
                    for &(k, diff) in active {
                        let w_slice = &weights_soa[k * len..(k + 1) * len];
                        let w_v = S::as_simd_f32s(w_slice).0[c];
                        delta = simd.add_f32s(delta, simd.mul_f32s(w_v, simd.splat_f32s(diff)));
                    }
                    let wse_v = simd.add_f32s(delta, anchor_v);
                    let t_v = t_head[c];
                    let w_fin = simd.less_than_f32s(simd.abs_f32s(wse_v), inf_v);
                    let t_fin = simd.less_than_f32s(simd.abs_f32s(t_v), inf_v);
                    let w_ok = simd.not_m32s(simd.equal_f32s(wse_v, nd_v));
                    let t_ok = simd.not_m32s(simd.equal_f32s(t_v, nd_v));
                    let above = simd.greater_than_or_equal_f32s(wse_v, simd.add_f32s(t_v, tol_v));
                    let vis = simd.and_m32s(
                        simd.and_m32s(simd.and_m32s(w_fin, t_fin), simd.and_m32s(w_ok, t_ok)),
                        above,
                    );
                    d_head[c] = simd.select_f32s(vis, simd.sub_f32s(wse_v, t_v), fill_v);
                    w_head[c] = simd.select_f32s(vis, wse_v, fill_v);
                }
                for i in chunks * lanes..len {
                    let mut delta = 0.0_f32;
                    for &(k, diff) in active {
                        delta += weights_soa[k * len + i] * diff;
                    }
                    let wv = delta + anchor;
                    if let Some([d_val, w_val]) = crate::sloping::deliver_pixel(wv, terrain[i], tol)
                    {
                        depth_out[i] = d_val;
                        wse[i] = w_val;
                    } else {
                        depth_out[i] = fill;
                        wse[i] = fill;
                    }
                }
            } else {
                for c in 0..chunks {
                    let mut delta = zero_v;
                    for &(k, diff) in active {
                        let w_slice = &weights_soa[k * len..(k + 1) * len];
                        let w_v = S::as_simd_f32s(w_slice).0[c];
                        delta = simd.add_f32s(delta, simd.mul_f32s(w_v, simd.splat_f32s(diff)));
                    }
                    let wse_v = simd.add_f32s(delta, anchor_v);
                    let t_v = t_head[c];
                    let w_fin = simd.less_than_f32s(simd.abs_f32s(wse_v), inf_v);
                    let t_fin = simd.less_than_f32s(simd.abs_f32s(t_v), inf_v);
                    let w_ok = simd.not_m32s(simd.equal_f32s(wse_v, nd_v));
                    let t_ok = simd.not_m32s(simd.equal_f32s(t_v, nd_v));
                    let above = simd.greater_than_or_equal_f32s(wse_v, simd.add_f32s(t_v, tol_v));
                    let vis = simd.and_m32s(
                        simd.and_m32s(simd.and_m32s(w_fin, t_fin), simd.and_m32s(w_ok, t_ok)),
                        above,
                    );
                    d_head[c] = simd.select_f32s(vis, simd.sub_f32s(wse_v, t_v), fill_v);
                }
                for i in chunks * lanes..len {
                    let mut delta = 0.0_f32;
                    for &(k, diff) in active {
                        delta += weights_soa[k * len + i] * diff;
                    }
                    let wv = delta + anchor;
                    depth_out[i] =
                        crate::sloping::deliver_pixel(wv, terrain[i], tol).map_or(fill, |[d, _]| d);
                }
            }
        }
    }
    cached_arch().dispatch(K(
        anchor,
        active,
        weights_soa,
        terrain,
        tolerance,
        depth_out,
        wse_out,
        nodata_fill,
    ));
}

// ---------------------------------------------------------------------------
// 8. Velocity donated-weight cell evaluation (SoA cached weights, exact 0 ULP)
// ---------------------------------------------------------------------------

/// Vectorized velocity magnitude paint for one cell's owned pixels using SoA
/// donated weights (`weights_soa[k * len .. (k + 1) * len]` for `k in 0..2*n`).
/// Clipped to `clip_depth > 0.0` (NaN elsewhere). Exact `0 ULP` parity with
/// `velocity::paint` (`(f64::from(x * x + y * y)).sqrt() as f32`).
pub(crate) fn velocity_paint_cell_soa(
    node_xy: &[[f32; 2]],
    weights_soa: &[f32],
    clip_depth: &[f32],
    vel_out: &mut [f32],
) {
    let len = clip_depth.len();
    let m = node_xy.len();
    assert_eq!(vel_out.len(), len);
    assert_eq!(weights_soa.len(), m * len);
    if len == 0 {
        return;
    }
    struct K<'a>(&'a [[f32; 2]], &'a [f32], &'a [f32], &'a mut [f32]);
    impl WithSimd for K<'_> {
        type Output = ();
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) {
            let K(node_xy, weights_soa, clip_depth, vel_out) = self;
            let len = clip_depth.len();
            let lanes = S::F32_LANES;
            let chunks = len / lanes;
            let (d_head, _) = S::as_simd_f32s(clip_depth);
            let (v_head, _) = S::as_mut_simd_f32s(vel_out);
            let zero_v = simd.splat_f32s(0.0);
            let nan_v = simd.splat_f32s(f32::NAN);

            for c in 0..chunks {
                let d_v = d_head[c];
                let vis = simd.greater_than_f32s(d_v, zero_v);
                // Fast-skip completely dry SIMD chunks.
                if !any_u32_nonzero::<S>(simd.select_u32s(
                    vis,
                    simd.splat_u32s(1),
                    simd.splat_u32s(0),
                )) {
                    v_head[c] = nan_v;
                    continue;
                }
                let mut x = zero_v;
                let mut y = zero_v;
                for (k, &[vx, vy]) in node_xy.iter().enumerate() {
                    let w_slice = &weights_soa[k * len..(k + 1) * len];
                    let w_v = S::as_simd_f32s(w_slice).0[c];
                    x = simd.add_f32s(x, simd.mul_f32s(simd.splat_f32s(vx), w_v));
                    y = simd.add_f32s(y, simd.mul_f32s(simd.splat_f32s(vy), w_v));
                }
                let sq = simd.add_f32s(simd.mul_f32s(x, x), simd.mul_f32s(y, y));
                let mag = simd.sqrt_f32s(sq);
                v_head[c] = simd.select_f32s(vis, mag, nan_v);
            }
            for i in chunks * lanes..len {
                let d = clip_depth[i];
                if d.is_nan() || d <= 0.0 {
                    vel_out[i] = f32::NAN;
                    continue;
                }
                let (mut x, mut y) = (0.0_f32, 0.0_f32);
                for (k, &[vx, vy]) in node_xy.iter().enumerate() {
                    let w = weights_soa[k * len + i];
                    x += vx * w;
                    y += vy * w;
                }
                vel_out[i] = f64::from(x * x + y * y).sqrt() as f32;
            }
        }
    }
    cached_arch().dispatch(K(node_xy, weights_soa, clip_depth, vel_out));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_report_active_tier() {
        let caps = capabilities();
        assert_eq!(caps["backend"], "pulp");
        assert_eq!(caps["bit_exact_ulp"], 0);
        assert!(caps["f32_lanes"].as_u64().unwrap() >= 1);
    }

    #[test]
    fn derived_and_max_simd_match_scalar_bit_for_bit() {
        let special = [
            f32::NAN,
            f32::from_bits(0x7fc01234),
            -0.0,
            0.0,
            0.0001,
            0.5,
            1.0,
            2.345_678_9,
            100.0,
            f32::INFINITY,
            -1.5,
        ];
        let mut seed = 42_u32;
        let n = 4099;
        let mut depth = Vec::with_capacity(n);
        let mut vel = Vec::with_capacity(n);
        for i in 0..n {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let d = if i % 7 == 0 {
                special[i % special.len()]
            } else {
                (seed >> 12) as f32 * 1e-3
            };
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = if i % 9 == 0 {
                special[(i + 3) % special.len()]
            } else {
                (seed >> 13) as f32 * 1e-3
            };
            depth.push(d);
            vel.push(v);
        }
        let g = 32.174_f32;
        let mut dv_simd = vec![0.0; n];
        let mut dv2_simd = vec![0.0; n];
        let mut fr_simd = vec![0.0; n];
        derive_product_chunk(DerivedKind::DepthXVelocity, &depth, &vel, g, &mut dv_simd);
        derive_product_chunk(
            DerivedKind::DepthXVelocitySquared,
            &depth,
            &vel,
            g,
            &mut dv2_simd,
        );
        derive_product_chunk(DerivedKind::Froude, &depth, &vel, g, &mut fr_simd);

        let mut dv_fused = vec![f32::NAN; n];
        let mut dv2_fused = vec![f32::NAN; n];
        let mut fr_fused = vec![f32::NAN; n];
        accumulate_derived_max_fused_chunk(
            &depth,
            &vel,
            g,
            Some(&mut dv_fused),
            Some(&mut dv2_fused),
            Some(&mut fr_fused),
        );

        let mut dv_acc = vec![f32::NAN; n];
        accumulate_max_chunk(&mut dv_acc, &dv_simd);

        for i in 0..n {
            let (d, v) = (depth[i], vel[i]);
            let exp_dv = if d.is_nan() || v.is_nan() {
                f32::NAN
            } else {
                d * v
            };
            let exp_dv2 = if d.is_nan() || v.is_nan() {
                f32::NAN
            } else {
                (d * v) * v
            };
            let exp_fr = if d.is_nan() || v.is_nan() {
                f32::NAN
            } else {
                (f64::from(v) / f64::from(g * d).sqrt()) as f32
            };
            let check = |got: f32, exp: f32, label: &str| {
                assert_eq!(got.is_nan(), exp.is_nan(), "{label} nan at {i}");
                if !exp.is_nan() {
                    assert_eq!(got.to_bits(), exp.to_bits(), "{label} bits at {i}");
                }
            };
            check(dv_simd[i], exp_dv, "dv");
            check(dv2_simd[i], exp_dv2, "dv2");
            check(fr_simd[i], exp_fr, "fr");
            check(dv_fused[i], exp_dv, "dv_fused");
            check(dv2_fused[i], exp_dv2, "dv2_fused");
            check(fr_fused[i], exp_fr, "fr_fused");
            check(dv_acc[i], exp_dv, "dv_acc");
        }
    }

    #[test]
    fn sloping_and_velocity_soa_simd_match_scalar_bit_for_bit() {
        let len = 1029; // non-multiple of 16 to exercise SIMD + tail
        let n = 6;
        let mut seed = 12345_u32;
        let mut next_f = |scale: f32, bias: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 9) as f32 / ((1_u32 << 23) as f32)) * scale + bias
        };
        let corners = [650.125_f32, 651.25, 649.875, 650.5, 652.0, 648.75];
        let mut w_wse = vec![0.0_f32; n * len];
        let mut terrain = vec![0.0_f32; len];
        for i in 0..len {
            let mut sum = 0.0_f32;
            for k in 0..n {
                let w = next_f(1.0, 0.01);
                w_wse[k * len + i] = w;
                sum += w;
            }
            for k in 0..n {
                w_wse[k * len + i] /= sum;
            }
            terrain[i] = match i % 19 {
                0 => crate::sloping::NODATA,
                1 => f32::NAN,
                2 => f32::INFINITY,
                3 => 650.5,
                4 => 660.0,
                _ => next_f(10.0, 645.0),
            };
        }
        let tol = 0.001_f32;
        let mut d_simd = vec![0.0_f32; len];
        let mut w_simd = vec![0.0_f32; len];
        sloping_paint_cell_soa(
            &corners,
            &w_wse,
            &terrain,
            tol,
            &mut d_simd,
            Some(&mut w_simd),
            crate::sloping::NODATA,
        );
        let mut d_nan = vec![0.0_f32; len];
        sloping_paint_cell_soa(&corners, &w_wse, &terrain, tol, &mut d_nan, None, f32::NAN);

        for i in 0..len {
            let weights: Vec<f32> = (0..n).map(|k| w_wse[k * len + i]).collect();
            let wse_val = crate::sloping::paint_corner_values(&weights, &corners).unwrap();
            let exp = crate::sloping::deliver_pixel(wse_val, terrain[i], tol);
            match exp {
                Some([ed, ew]) => {
                    assert_eq!(d_simd[i].to_bits(), ed.to_bits(), "sloping d bits at {i}");
                    assert_eq!(w_simd[i].to_bits(), ew.to_bits(), "sloping w bits at {i}");
                    assert_eq!(
                        d_nan[i].to_bits(),
                        ed.to_bits(),
                        "sloping d_nan bits at {i}"
                    );
                }
                None => {
                    assert_eq!(d_simd[i].to_bits(), crate::sloping::NODATA.to_bits());
                    assert_eq!(w_simd[i].to_bits(), crate::sloping::NODATA.to_bits());
                    assert!(d_nan[i].is_nan());
                }
            }
        }

        // Horizontal sloping cell test
        let mut dh = vec![0.0_f32; len];
        let mut wh = vec![0.0_f32; len];
        sloping_horizontal_cell(
            650.25,
            &terrain,
            tol,
            &mut dh,
            Some(&mut wh),
            crate::sloping::NODATA,
        );
        for i in 0..len {
            match crate::sloping::deliver_pixel(650.25, terrain[i], tol) {
                Some([ed, ew]) => {
                    assert_eq!(dh[i].to_bits(), ed.to_bits());
                    assert_eq!(wh[i].to_bits(), ew.to_bits());
                }
                None => {
                    assert_eq!(dh[i].to_bits(), crate::sloping::NODATA.to_bits());
                    assert_eq!(wh[i].to_bits(), crate::sloping::NODATA.to_bits());
                }
            }
        }

        // Velocity paint cell SoA test (2*n = 12 donated weights)
        let m = 2 * n;
        let node_xy: Vec<[f32; 2]> = (0..m)
            .map(|_| [next_f(10.0, -5.0), next_f(10.0, -5.0)])
            .collect();
        let mut w_vel = vec![0.0_f32; m * len];
        for i in 0..len {
            for k in 0..m {
                w_vel[k * len + i] = next_f(0.5, 0.0);
            }
        }
        let mut v_simd = vec![0.0_f32; len];
        velocity_paint_cell_soa(&node_xy, &w_vel, &d_nan, &mut v_simd);
        for i in 0..len {
            if d_nan[i].is_nan() || d_nan[i] <= 0.0 {
                assert!(v_simd[i].is_nan(), "vel dry at {i}");
            } else {
                let (mut x, mut y) = (0.0_f32, 0.0_f32);
                for k in 0..m {
                    let w = w_vel[k * len + i];
                    x += node_xy[k][0] * w;
                    y += node_xy[k][1] * w;
                }
                let exp = f64::from(x * x + y * y).sqrt() as f32;
                assert_eq!(v_simd[i].to_bits(), exp.to_bits(), "vel bits at {i}");
            }
        }
    }
}
