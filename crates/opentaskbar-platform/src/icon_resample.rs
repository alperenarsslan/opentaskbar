//! Lanczos3 resampling for icon artwork.
//!
//! Returns the same bytes as `image::imageops::resize` with `FilterType::Lanczos3`: the same
//! weights, summed in the same order. It costs less because the four channels of a pixel are
//! computed together and one output row is finished at a time, so the only scratch memory is
//! a single row instead of a floating point copy of the image.

/// Filter radius in source pixels at 1:1.
const SUPPORT: f32 = 3.0;

fn sinc(t: f32) -> f32 {
    let a = t * std::f32::consts::PI;
    if t == 0.0 { 1.0 } else { a.sin() / a }
}

fn kernel(x: f32) -> f32 {
    if x.abs() < SUPPORT {
        sinc(x) * sinc(x / SUPPORT)
    } else {
        0.0
    }
}

/// Source range and weights of every output pixel along one axis.
struct Axis {
    /// First source pixel and the end of this output pixel's `weights`.
    spans: Vec<(usize, usize)>,
    weights: Vec<f32>,
}

impl Axis {
    fn new(source: u32, out: u32) -> Self {
        let ratio = source as f32 / out as f32;
        let scale = ratio.max(1.0);
        let reach = SUPPORT * scale;
        let mut spans = Vec::with_capacity(out as usize);
        let mut weights = Vec::new();
        for index in 0..out {
            let center = (index as f32 + 0.5) * ratio;
            let left = ((center - reach).floor() as i64).clamp(0, i64::from(source) - 1);
            let right = ((center + reach).ceil() as i64).clamp(left + 1, i64::from(source));
            // The kernel treats the middle of a pixel as zero.
            let center = center - 0.5;
            let start = weights.len();
            weights.extend((left..right).map(|i| kernel((i as f32 - center) / scale)));
            let mut sum = 0.0;
            for weight in &weights[start..] {
                sum += weight;
            }
            for weight in &mut weights[start..] {
                *weight /= sum;
            }
            spans.push((left as usize, weights.len()));
        }
        Self { spans, weights }
    }

    /// `(first source pixel, weights)` of each output pixel.
    fn iter(&self) -> impl Iterator<Item = (usize, &[f32])> {
        let mut start = 0;
        self.spans.iter().map(move |&(left, end)| {
            let weights = &self.weights[start..end];
            start = end;
            (left, weights)
        })
    }
}

/// The four channels of one pixel.
trait Lanes: Copy {
    const ZERO: Self;
    fn from_bytes(bytes: [u8; 4]) -> Self;
    fn add_scaled(self, other: Self, weight: f32) -> Self;
    /// Clamped to a byte and rounded half up.
    fn to_bytes(self) -> [u8; 4];
}

#[cfg(any(test, not(any(target_arch = "x86", target_arch = "x86_64"))))]
impl Lanes for [f32; 4] {
    const ZERO: Self = [0.0; 4];

    fn from_bytes(bytes: [u8; 4]) -> Self {
        bytes.map(f32::from)
    }

    fn add_scaled(self, other: Self, weight: f32) -> Self {
        std::array::from_fn(|lane| self[lane] + other[lane] * weight)
    }

    fn to_bytes(self) -> [u8; 4] {
        self.map(|value| value.clamp(0.0, 255.0).round() as u8)
    }
}

/// SSE2 belongs to every supported x86 target, so no run-time check is needed.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod sse2 {
    use super::Lanes;
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    #[derive(Clone, Copy)]
    pub(super) struct Quad(__m128);

    impl Lanes for Quad {
        // SAFETY: both types are 16 bytes and every bit pattern is a valid value.
        const ZERO: Self = Self(unsafe { std::mem::transmute::<[f32; 4], __m128>([0.0; 4]) });

        #[inline]
        fn from_bytes(bytes: [u8; 4]) -> Self {
            // SAFETY: SSE2 is enabled for the whole target; only registers are used.
            unsafe {
                let zero = _mm_setzero_si128();
                let packed = _mm_cvtsi32_si128(i32::from_ne_bytes(bytes));
                let words = _mm_unpacklo_epi8(packed, zero);
                Self(_mm_cvtepi32_ps(_mm_unpacklo_epi16(words, zero)))
            }
        }

        #[inline]
        fn add_scaled(self, other: Self, weight: f32) -> Self {
            // SAFETY: SSE2 is enabled for the whole target; only registers are used.
            unsafe { Self(_mm_add_ps(self.0, _mm_mul_ps(other.0, _mm_set1_ps(weight)))) }
        }

        #[inline]
        fn to_bytes(self) -> [u8; 4] {
            // SAFETY: SSE2 is enabled for the whole target; only registers are used.
            unsafe {
                let value = _mm_min_ps(_mm_max_ps(self.0, _mm_setzero_ps()), _mm_set1_ps(255.0));
                // Truncate and add one where the exact remainder is at least a half: adding 0.5
                // before truncating would round 0.49999997 up.
                let whole = _mm_cvttps_epi32(value);
                let rest = _mm_sub_ps(value, _mm_cvtepi32_ps(whole));
                let up = _mm_castps_si128(_mm_cmpge_ps(rest, _mm_set1_ps(0.5)));
                let rounded = _mm_sub_epi32(whole, up);
                let words = _mm_packs_epi32(rounded, rounded);
                _mm_cvtsi128_si32(_mm_packus_epi16(words, words)).to_ne_bytes()
            }
        }
    }
}

/// Resamples the `source` rectangle at the start of `pixels` to `out`. Rows of `pixels` are
/// `stride` pixels apart, so a crop needs no copy. Colour must be premultiplied by alpha; the
/// channel order does not matter.
///
/// `None` for an empty size or a buffer that is too short.
pub fn resize_lanczos3(
    pixels: &[u8],
    stride: usize,
    source: (u32, u32),
    out: (u32, u32),
) -> Option<Vec<u8>> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    return resize::<sse2::Quad>(pixels, stride, source, out);
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    resize::<[f32; 4]>(pixels, stride, source, out)
}

fn resize<L: Lanes>(
    pixels: &[u8],
    stride: usize,
    source: (u32, u32),
    out: (u32, u32),
) -> Option<Vec<u8>> {
    let (width, height) = (source.0 as usize, source.1 as usize);
    let pixels = pixels.as_chunks::<4>().0;
    let needed = height
        .checked_sub(1)?
        .checked_mul(stride)?
        .checked_add(width)?;
    if width == 0 || stride < width || pixels.len() < needed || out.0 == 0 || out.1 == 0 {
        return None;
    }
    let mut resized = Vec::with_capacity(out.0 as usize * out.1 as usize * 4);
    if source == out {
        for row in pixels.chunks(stride).take(height) {
            resized.extend_from_slice(row[..width].as_flattened());
        }
        return Some(resized);
    }
    let columns = Axis::new(source.0, out.0);
    let mut row = vec![L::ZERO; width];
    for (top, weights) in Axis::new(source.1, out.1).iter() {
        row.fill(L::ZERO);
        for (y, &weight) in (top..).zip(weights) {
            let line = &pixels[y * stride..][..width];
            for (sum, pixel) in row.iter_mut().zip(line) {
                *sum = sum.add_scaled(L::from_bytes(*pixel), weight);
            }
        }
        for (left, weights) in columns.iter() {
            let mut sum = L::ZERO;
            for (pixel, &weight) in row[left..].iter().zip(weights) {
                sum = sum.add_scaled(*pixel, weight);
            }
            resized.extend_from_slice(&sum.to_bytes());
        }
    }
    Some(resized)
}

#[cfg(test)]
#[path = "../tests/unit/icon_resample_tests.rs"]
mod tests;
