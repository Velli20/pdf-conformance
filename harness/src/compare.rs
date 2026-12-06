//! Anti-aliasing tolerant pixel comparison following the pixelmatch algorithm.

use crate::model::Metrics;
use anyhow::{Result, bail};
use image::{Rgba, RgbaImage};
use num_traits::ToPrimitive;

/// Per-pixel comparison outcome stored in [`Comparison::mask`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PixelDiff {
    /// Equal within tolerance, or an anti-aliasing difference.
    Same,
    /// The reference has ink where Safe-PDF shows paper.
    Missing,
    /// Safe-PDF has ink where the reference shows paper.
    Extra,
    /// Both show ink (or both paper) in different hues.
    Color,
    /// Both show ink of the same hue at different intensity: glyph or edge shapes differ.
    Shape,
}

/// Comparison of a Safe-PDF render against the reference.
pub struct Comparison {
    /// Summary scores.
    pub metrics: Metrics,
    /// Visualization: faded reference, red missing, blue extra, magenta color, yellow
    /// anti-aliasing, pale blue hatching for ignored (annotation) areas.
    pub diff: RgbaImage,
    /// Row-major per-pixel outcome.
    pub mask: Vec<PixelDiff>,
}

/// Squared YIQ distance for pixelmatch's default threshold of 0.1.
const MAX_DELTA: f64 = 35215.0 * 0.1 * 0.1;

/// Relative darkness by which a glyph pixel may exceed the other image's local range.
///
/// PDFium draws text from cached glyph masks: each glyph's origin is snapped to a whole pixel
/// vertically and a quarter pixel horizontally, and the masks cover more than the exact outline
/// on small text. Safe-PDF fills the exact outline at its exact position, so glyph edges differ by
/// a sub-pixel shift plus heavier coverage.
const GLYPH_COVERAGE_SLACK: f64 = 0.4;

/// Diff color of differences tolerated as anti-aliasing or rasterization.
const TOLERATED: Rgba<u8> = Rgba([255, 220, 0, 255]);

/// Luma below which a pixel counts as ink.
const INK_LUMA: f64 = 200.0;

/// Minimum 3x3 local contrast (luma or channel spread) required to apply the 5x5 low-pass
/// check across an edge, so flat fills replaced by high-frequency patterns still fail.
const MIN_LOCAL_CONTRAST: f64 = 32.0;

/// Separable 1D binomial weights `[1, 4, 6, 4, 1]` for the 5x5 local energy check.
const BINOMIAL_5: [(i32, f64); 5] = [(-2, 1.0), (-1, 4.0), (0, 6.0), (1, 4.0), (2, 1.0)];

/// Compares two images of equal size. Pixels inside `ignore` boxes (`[x0, y0, x1, y1]`,
/// exclusive) are not compared and do not count as ink.
pub fn compare(reference: &RgbaImage, safe: &RgbaImage, ignore: &[[u32; 4]]) -> Result<Comparison> {
    if reference.dimensions() != safe.dimensions() {
        bail!(
            "reference is {:?} but Safe-PDF image is {:?}",
            reference.dimensions(),
            safe.dimensions()
        );
    }
    let (width, height) = reference.dimensions();
    let mut diff = RgbaImage::new(width, height);
    let mut mask = Vec::with_capacity(pixel_count(width, height));
    let (mut mismatched, mut total_abs, mut reference_ink, mut safe_ink) = (0u64, 0u64, 0u64, 0u64);
    let mut ignored = 0u64;
    for y in 0..height {
        for x in 0..width {
            if ignore
                .iter()
                .any(|&[x0, y0, x1, y1]| (x0..x1).contains(&x) && (y0..y1).contains(&y))
            {
                ignored = ignored.saturating_add(1);
                mask.push(PixelDiff::Same);
                let hatch = (x.wrapping_add(y) / 4) % 2 == 0;
                diff.put_pixel(
                    x,
                    y,
                    if hatch {
                        Rgba([205, 220, 240, 255])
                    } else {
                        Rgba([235, 242, 250, 255])
                    },
                );
                continue;
            }
            let a = pixel(reference, x, y);
            let b = pixel(safe, x, y);
            let luma_a = luma(a);
            let luma_b = luma(b);
            reference_ink = reference_ink.saturating_add(u64::from(luma_a < INK_LUMA));
            safe_ink = safe_ink.saturating_add(u64::from(luma_b < INK_LUMA));
            let (outcome, color) = if a == b {
                (PixelDiff::Same, faded(luma_a))
            } else {
                total_abs = total_abs.saturating_add(
                    (0..3)
                        .map(|i| u64::from(channel(a, i).abs_diff(channel(b, i))))
                        .sum::<u64>(),
                );
                let delta = color_delta(a, b);
                if delta <= MAX_DELTA {
                    (PixelDiff::Same, faded(luma_a))
                } else if antialiased(reference, x, y, safe)
                    || antialiased(safe, x, y, reference)
                    || displaced(reference, safe, x, y)
                    || within_local_blend(reference, safe, x, y)
                    || local_energy_match(reference, safe, x, y)
                {
                    (PixelDiff::Same, TOLERATED)
                } else if luma_a < INK_LUMA && luma_b >= INK_LUMA {
                    (PixelDiff::Missing, Rgba([230, 0, 0, 255]))
                } else if luma_b < INK_LUMA && luma_a >= INK_LUMA {
                    (PixelDiff::Extra, Rgba([0, 90, 255, 255]))
                } else if chroma_delta(a, b) > MIN_CHROMA_DELTA {
                    (PixelDiff::Color, Rgba([200, 0, 200, 255]))
                } else {
                    (PixelDiff::Shape, Rgba([255, 140, 0, 255]))
                }
            };
            if outcome != PixelDiff::Same {
                mismatched = mismatched.saturating_add(1);
            }
            mask.push(outcome);
            diff.put_pixel(x, y, color);
        }
    }
    let count = f64::from(width) * f64::from(height);
    let ratio = |value: u64| to_f64(value) / count.max(1.0);
    Ok(Comparison {
        metrics: Metrics {
            mismatch: ratio(mismatched),
            mean_abs_rgb: ratio(total_abs) / 3.0,
            reference_ink: ratio(reference_ink),
            safe_ink: ratio(safe_ink),
            ignored: ratio(ignored),
            annotation_mismatch: 0.0,
        },
        diff,
        mask,
    })
}

impl Comparison {
    /// Accepts differing pixels inside the `glyphs` boxes (`[x0, y0, x1, y1]`, exclusive) that
    /// differ only by glyph-mask rasterization: the same hue, placed within a pixel, with up to
    /// [`GLYPH_COVERAGE_SLACK`] more or less coverage. Updates the mismatch ratio.
    pub fn tolerate_glyph_rasterization(
        &mut self,
        reference: &RgbaImage,
        safe: &RgbaImage,
        glyphs: &[[u32; 4]],
    ) {
        let width = reference.width();
        for &[x0, y0, x1, y1] in glyphs {
            for y in y0..y1 {
                for x in x0..x1 {
                    let index = u64::from(y)
                        .saturating_mul(u64::from(width))
                        .saturating_add(u64::from(x));
                    let Some(outcome) = usize::try_from(index)
                        .ok()
                        .and_then(|index| self.mask.get_mut(index))
                    else {
                        continue;
                    };
                    if *outcome == PixelDiff::Same || !rasterized_glyph(reference, safe, x, y) {
                        continue;
                    }
                    *outcome = PixelDiff::Same;
                    self.diff.put_pixel(x, y, TOLERATED);
                }
            }
        }
        let mismatched = self
            .mask
            .iter()
            .filter(|&&outcome| outcome != PixelDiff::Same)
            .count();
        let count = f64::from(reference.width()) * f64::from(reference.height());
        self.metrics.mismatch =
            to_f64(u64::try_from(mismatched).unwrap_or(u64::MAX)) / count.max(1.0);
    }
}

/// Returns whether the pixel differs only as a glyph mask rasterized on a coarser grid: both
/// images stay on the local blend hue line, and each image's luma lies within the luma range
/// of the other's 3x3 neighbourhood, widened by [`GLYPH_COVERAGE_SLACK`].
fn rasterized_glyph(reference: &RgbaImage, safe: &RgbaImage, x: u32, y: u32) -> bool {
    let a = rgb(pixel(reference, x, y));
    let b = rgb(pixel(safe, x, y));
    let luma_within = |val: f64, other: &RgbaImage| {
        let (low, high) = window_3x3(other, x, y)
            .map(luma_rgb)
            .fold((f64::MAX, f64::MIN), |(lo, hi), value| {
                (lo.min(value), hi.max(value))
            });
        let margin = (high - low) * GLYPH_COVERAGE_SLACK;
        val >= (low - margin).max(0.0) && val <= (high + margin).min(255.0)
    };
    hue_consistent(a, safe, x, y)
        && hue_consistent(b, reference, x, y)
        && luma_within(luma_rgb(a), safe)
        && luma_within(luma_rgb(b), reference)
}

fn hue_consistent(q: [f64; 3], target: &RgbaImage, x: u32, y: u32) -> bool {
    let (p_min, p_max, p_far) = local_extrema(target, x, y);
    let fits = |p0: [f64; 3], p1: [f64; 3]| {
        let proj = project_to_line(q, p0, p1, -GLYPH_COVERAGE_SLACK, 1.0 + GLYPH_COVERAGE_SLACK);
        chroma_delta_rgb(q, proj) <= MIN_CHROMA_DELTA
    };
    fits(p_min, p_max) || fits(p_min, p_far) || fits(p_max, p_far)
}

/// Converts a count to `f64`; counts here stay far below 2^53.
pub fn to_f64(value: u64) -> f64 {
    value.to_f64().unwrap_or(f64::MAX)
}

/// Returns the number of pixels of an image.
pub fn pixel_count(width: u32, height: u32) -> usize {
    usize::try_from(u64::from(width).saturating_mul(u64::from(height))).unwrap_or(usize::MAX)
}

/// Returns a pixel, or white outside the image.
pub fn pixel(image: &RgbaImage, x: u32, y: u32) -> Rgba<u8> {
    image
        .get_pixel_checked(x, y)
        .copied()
        .unwrap_or(Rgba([255, 255, 255, 255]))
}

fn channel(pixel: Rgba<u8>, index: usize) -> u8 {
    pixel.0.get(index).copied().unwrap_or(255)
}

/// Returns the RGB channels blended over white.
fn rgb(pixel: Rgba<u8>) -> [f64; 3] {
    let alpha = f64::from(channel(pixel, 3)) / 255.0;
    [0, 1, 2].map(|i| 255.0 + (f64::from(channel(pixel, i)) - 255.0) * alpha)
}

/// Returns the YIQ luma (0 to 255) of a pixel blended over white.
pub fn luma(pixel: Rgba<u8>) -> f64 {
    luma_rgb(rgb(pixel))
}

fn luma_rgb([r, g, b]: [f64; 3]) -> f64 {
    r * 0.298_895_31 + g * 0.586_622_47 + b * 0.114_482_23
}

fn chroma_rgb([r, g, b]: [f64; 3]) -> (f64, f64) {
    (
        r * 0.595_977_99 - g * 0.274_176_10 - b * 0.321_801_89,
        r * 0.211_470_17 - g * 0.522_617_11 + b * 0.311_146_94,
    )
}

/// Chroma distance below which two differing pixels count as the same hue.
const MIN_CHROMA_DELTA: f64 = 24.0;

/// Returns the distance between the chroma (YIQ I and Q) of two pixels.
fn chroma_delta(a: Rgba<u8>, b: Rgba<u8>) -> f64 {
    chroma_delta_rgb(rgb(a), rgb(b))
}

fn chroma_delta_rgb(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (i1, q1) = chroma_rgb(a);
    let (i2, q2) = chroma_rgb(b);
    (i1 - i2).hypot(q1 - q2)
}

fn color_delta(a: Rgba<u8>, b: Rgba<u8>) -> f64 {
    color_delta_rgb(rgb(a), rgb(b))
}

fn color_delta_rgb(a: [f64; 3], b: [f64; 3]) -> f64 {
    let y = luma_rgb(a) - luma_rgb(b);
    let (i1, q1) = chroma_rgb(a);
    let (i2, q2) = chroma_rgb(b);
    let i = i1 - i2;
    let q = q1 - q2;
    0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q
}

fn faded(luma: f64) -> Rgba<u8> {
    let value = (255.0 + (luma - 255.0) * 0.1)
        .round()
        .to_u8()
        .unwrap_or(255);
    Rgba([value, value, value, 255])
}

/// Returns the 3x3 neighbourhood of `(x, y)` clamped to the image, excluding the centre.
fn neighbours(image: &RgbaImage, x: u32, y: u32) -> impl Iterator<Item = (u32, u32)> {
    let x0 = x.saturating_sub(1);
    let y0 = y.saturating_sub(1);
    let x1 = x.saturating_add(1).min(image.width().saturating_sub(1));
    let y1 = y.saturating_add(1).min(image.height().saturating_sub(1));
    (y0..=y1)
        .flat_map(move |ny| (x0..=x1).map(move |nx| (nx, ny)))
        .filter(move |&(nx, ny)| nx != x || ny != y)
}

fn window_3x3(image: &RgbaImage, x: u32, y: u32) -> impl Iterator<Item = [f64; 3]> + '_ {
    neighbours(image, x, y)
        .chain(std::iter::once((x, y)))
        .map(move |(nx, ny)| rgb(pixel(image, nx, ny)))
}

fn project_to_line(
    [qr, qg, qb]: [f64; 3],
    [r0, g0, b0]: [f64; 3],
    [r1, g1, b1]: [f64; 3],
    min_t: f64,
    max_t: f64,
) -> [f64; 3] {
    let (dr, dg, db) = (r1 - r0, g1 - g0, b1 - b0);
    let len2 = dr * dr + dg * dg + db * db;
    if len2 < 1e-6 {
        return [r0, g0, b0];
    }
    let t = (((qr - r0) * dr + (qg - g0) * dg + (qb - b0) * db) / len2).clamp(min_t, max_t);
    [
        (r0 + t * dr).clamp(0.0, 255.0),
        (g0 + t * dg).clamp(0.0, 255.0),
        (b0 + t * db).clamp(0.0, 255.0),
    ]
}

fn segment_delta(q: [f64; 3], p0: [f64; 3], p1: [f64; 3]) -> f64 {
    color_delta_rgb(q, project_to_line(q, p0, p1, 0.0, 1.0))
}

fn local_extrema(image: &RgbaImage, x: u32, y: u32) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let mut min_px = rgb(pixel(image, x, y));
    let mut max_px = min_px;
    let mut min_l = luma_rgb(min_px);
    let mut max_l = min_l;
    for c in window_3x3(image, x, y) {
        let l = luma_rgb(c);
        if l < min_l {
            min_l = l;
            min_px = c;
        }
        if l > max_l {
            max_l = l;
            max_px = c;
        }
    }
    let mut far_px = min_px;
    let mut far_d = -1.0;
    for c in window_3x3(image, x, y) {
        let d = segment_delta(c, min_px, max_px);
        if d > far_d {
            far_d = d;
            far_px = c;
        }
    }
    (min_px, max_px, far_px)
}

fn in_local_blend(q: [f64; 3], target: &RgbaImage, x: u32, y: u32) -> bool {
    let (p_min, p_max, p_far) = local_extrema(target, x, y);
    segment_delta(q, p_min, p_max) <= MAX_DELTA
        || segment_delta(q, p_min, p_far) <= MAX_DELTA
        || segment_delta(q, p_max, p_far) <= MAX_DELTA
}

/// Tolerates sub-pixel edge shifts and anti-aliased vs. snapped boundaries within 1 px: each
/// pixel's color must lie on a blend segment present in the other image's 3x3 neighbourhood.
fn within_local_blend(reference: &RgbaImage, safe: &RgbaImage, x: u32, y: u32) -> bool {
    in_local_blend(rgb(pixel(reference, x, y)), safe, x, y)
        && in_local_blend(rgb(pixel(safe, x, y)), reference, x, y)
}

fn local_contrast(image: &RgbaImage, x: u32, y: u32) -> f64 {
    let (mut min_l, mut max_l) = (f64::MAX, f64::MIN);
    let (mut min_r, mut max_r) = (f64::MAX, f64::MIN);
    let (mut min_g, mut max_g) = (f64::MAX, f64::MIN);
    let (mut min_b, mut max_b) = (f64::MAX, f64::MIN);
    for c in window_3x3(image, x, y) {
        let [r, g, b] = c;
        let l = luma_rgb(c);
        min_l = min_l.min(l);
        max_l = max_l.max(l);
        min_r = min_r.min(r);
        max_r = max_r.max(r);
        min_g = min_g.min(g);
        max_g = max_g.max(g);
        min_b = min_b.min(b);
        max_b = max_b.max(b);
    }
    (max_l - min_l)
        .max(max_r - min_r)
        .max(max_g - min_g)
        .max(max_b - min_b)
}

fn has_near_color(wanted: [f64; 3], image: &RgbaImage, x: u32, y: u32) -> bool {
    window_3x3(image, x, y).any(|c| color_delta_rgb(wanted, c) <= MAX_DELTA)
}

fn clamp_coord(coord: u32, offset: i32, limit: u32) -> u32 {
    let max = limit.saturating_sub(1);
    if offset < 0 {
        coord.saturating_sub(offset.unsigned_abs())
    } else {
        coord.saturating_add(offset.unsigned_abs()).min(max)
    }
}

fn binomial_5x5(image: &RgbaImage, x: u32, y: u32) -> [f64; 3] {
    let (width, height) = image.dimensions();
    let (mut sr, mut sg, mut sb, mut sw) = (0.0, 0.0, 0.0, 0.0);
    for (dy, wy) in BINOMIAL_5 {
        let ny = clamp_coord(y, dy, height);
        for (dx, wx) in BINOMIAL_5 {
            let nx = clamp_coord(x, dx, width);
            let wt = wx * wy;
            let [r, g, b] = rgb(pixel(image, nx, ny));
            sr += r * wt;
            sg += g * wt;
            sb += b * wt;
            sw += wt;
        }
    }
    [sr / sw, sg / sw, sb / sw]
}

/// Tolerates snapped 1 px solid lines vs. 2 px anti-aliased lines and subtle 1 px seams inside
/// solid fills by comparing 5x5 binomial low-pass color, guarded against flat-vs-texture errors.
fn local_energy_match(reference: &RgbaImage, safe: &RgbaImage, x: u32, y: u32) -> bool {
    let c_ref = local_contrast(reference, x, y);
    let c_safe = local_contrast(safe, x, y);
    let edge_vs_edge = c_ref >= MIN_LOCAL_CONTRAST && c_safe >= MIN_LOCAL_CONTRAST;
    let seam_ref_flat =
        c_ref < MIN_LOCAL_CONTRAST && has_near_color(rgb(pixel(reference, x, y)), safe, x, y);
    let seam_safe_flat =
        c_safe < MIN_LOCAL_CONTRAST && has_near_color(rgb(pixel(safe, x, y)), reference, x, y);
    if !(edge_vs_edge || seam_ref_flat || seam_safe_flat) {
        return false;
    }
    color_delta_rgb(binomial_5x5(reference, x, y), binomial_5x5(safe, x, y)) <= MAX_DELTA
}

fn on_edge(image: &RgbaImage, x: u32, y: u32) -> bool {
    x == 0
        || y == 0
        || x.saturating_add(1) >= image.width()
        || y.saturating_add(1) >= image.height()
}

/// pixelmatch's anti-aliasing test: the pixel sits between a darkest and brightest neighbour
/// that both lie in flat areas of both images.
fn antialiased(image: &RgbaImage, x: u32, y: u32, other: &RgbaImage) -> bool {
    let centre = luma(pixel(image, x, y));
    let mut zeroes = u8::from(on_edge(image, x, y));
    let (mut min, mut max) = (0.0f64, 0.0f64);
    let (mut min_at, mut max_at) = ((x, y), (x, y));
    for (nx, ny) in neighbours(image, x, y) {
        let delta = centre - luma(pixel(image, nx, ny));
        if delta == 0.0 {
            zeroes = zeroes.saturating_add(1);
            if zeroes > 2 {
                return false;
            }
        } else if delta < min {
            min = delta;
            min_at = (nx, ny);
        } else if delta > max {
            max = delta;
            max_at = (nx, ny);
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    let flat =
        |(px, py): (u32, u32)| has_many_siblings(image, px, py) && has_many_siblings(other, px, py);
    flat(min_at) || flat(max_at)
}

/// Tolerates rasterization differences of at most one pixel, such as glyph stems that
/// FreeType and Skia place on neighbouring pixels: each image's color must occur within
/// the other image's 3x3 neighbourhood.
fn displaced(reference: &RgbaImage, safe: &RgbaImage, x: u32, y: u32) -> bool {
    let near = |source: &RgbaImage, target: &RgbaImage| {
        let wanted = pixel(source, x, y);
        neighbours(target, x, y)
            .any(|(nx, ny)| color_delta(wanted, pixel(target, nx, ny)) <= MAX_DELTA)
    };
    near(reference, safe) && near(safe, reference)
}

fn has_many_siblings(image: &RgbaImage, x: u32, y: u32) -> bool {
    let centre = pixel(image, x, y);
    let mut zeroes = u8::from(on_edge(image, x, y));
    for (nx, ny) in neighbours(image, x, y) {
        if pixel(image, nx, ny) == centre {
            zeroes = zeroes.saturating_add(1);
            if zeroes > 2 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);
    const GRAY50: Rgba<u8> = Rgba([128, 128, 128, 255]);
    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
    const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);
    const YELLOW: Rgba<u8> = Rgba([255, 255, 64, 255]);
    const GREEN: Rgba<u8> = Rgba([0, 255, 0, 255]);

    fn canvas(fill: impl Fn(u32, u32) -> Rgba<u8>) -> RgbaImage {
        RgbaImage::from_fn(20, 20, fill)
    }

    fn mismatched(reference: &RgbaImage, safe: &RgbaImage) -> usize {
        compare(reference, safe, &[])
            .unwrap()
            .mask
            .into_iter()
            .filter(|outcome| *outcome != PixelDiff::Same)
            .count()
    }

    #[test]
    fn accepts_pixel_snapping_differences() {
        let snapped_rule = canvas(|_, y| if y == 10 { BLACK } else { WHITE });
        let aa_50_50 = canvas(|_, y| if y == 10 || y == 11 { GRAY50 } else { WHITE });
        let aa_67_33 = canvas(|_, y| match y {
            10 => Rgba([85, 85, 85, 255]),
            11 => Rgba([170, 170, 170, 255]),
            _ => WHITE,
        });
        assert_eq!(mismatched(&snapped_rule, &aa_50_50), 0);
        assert_eq!(mismatched(&snapped_rule, &aa_67_33), 0);

        let box_ref = canvas(|x, _| if x >= 10 { BLACK } else { WHITE });
        let box_half_px = canvas(|x, _| {
            if x > 10 {
                BLACK
            } else if x == 10 {
                GRAY50
            } else {
                WHITE
            }
        });
        let box_one_px = canvas(|x, _| if x >= 11 { BLACK } else { WHITE });
        assert_eq!(mismatched(&box_ref, &box_half_px), 0);
        assert_eq!(mismatched(&box_ref, &box_one_px), 0);

        let blue_yellow_ref = canvas(|x, _| if x >= 10 { BLUE } else { YELLOW });
        let blue_yellow_aa = canvas(|x, _| {
            if x > 10 {
                BLUE
            } else if x == 10 {
                Rgba([128, 128, 160, 255])
            } else {
                YELLOW
            }
        });
        assert_eq!(mismatched(&blue_yellow_ref, &blue_yellow_aa), 0);

        let solid_black = canvas(|_, _| BLACK);
        let seam_black = canvas(|x, _| {
            if x == 10 {
                Rgba([50, 50, 50, 255])
            } else {
                BLACK
            }
        });
        assert_eq!(mismatched(&solid_black, &seam_black), 0);
    }

    #[test]
    fn rejects_real_rendering_bugs() {
        let rule = canvas(|_, y| if y == 10 { BLACK } else { WHITE });
        let blank = canvas(|_, _| WHITE);
        let half_opacity_rule = canvas(|_, y| if y == 10 { GRAY50 } else { WHITE });
        let shifted_2px_rule = canvas(|_, y| if y == 12 { BLACK } else { WHITE });
        assert!(mismatched(&rule, &blank) > 0);
        assert!(mismatched(&rule, &half_opacity_rule) > 0);
        assert!(mismatched(&rule, &shifted_2px_rule) > 0);

        let barcode_with_gap = canvas(|x, _| if x == 10 { WHITE } else { BLACK });
        let merged_barcode = canvas(|_, _| BLACK);
        assert!(mismatched(&barcode_with_gap, &merged_barcode) > 0);

        let hatching = canvas(|x, _| if x % 2 == 0 { BLACK } else { WHITE });
        let solid_gray = canvas(|_, _| GRAY50);
        assert!(mismatched(&hatching, &solid_gray) > 0);

        let blue_rule = canvas(|_, y| if y == 10 { BLUE } else { WHITE });
        let red_rule = canvas(|_, y| if y == 10 { RED } else { WHITE });
        assert!(mismatched(&blue_rule, &red_rule) > 0);

        let box_ref = canvas(|x, _| if x >= 10 { BLACK } else { WHITE });
        let box_2px = canvas(|x, _| if x >= 12 { BLACK } else { WHITE });
        assert!(mismatched(&box_ref, &box_2px) > 0);

        let blue_red_ref = canvas(|x, _| if x >= 10 { BLUE } else { RED });
        let blue_red_aa = canvas(|x, _| {
            if x > 10 {
                BLUE
            } else if x == 10 {
                Rgba([128, 0, 128, 255])
            } else {
                RED
            }
        });
        assert_eq!(mismatched(&blue_red_ref, &blue_red_aa), 0);
        let green_on_blue_red = canvas(|x, _| {
            if x > 10 {
                BLUE
            } else if x == 10 {
                GREEN
            } else {
                RED
            }
        });
        assert!(mismatched(&blue_red_ref, &green_on_blue_red) > 0);
    }

    #[test]
    fn glyph_tolerance_handles_colored_and_inverted_text_but_rejects_wrong_hue_or_missing() {
        let glyphs = [[4, 4, 16, 16]];

        // Colored blue text on white with heavier mask coverage.
        let blue_ref = canvas(|x, y| {
            if x == 10 && (6..14).contains(&y) {
                Rgba([60, 105, 165, 255])
            } else {
                WHITE
            }
        });
        let blue_safe = canvas(|x, y| {
            if x == 10 && (6..14).contains(&y) {
                Rgba([115, 155, 205, 255])
            } else {
                WHITE
            }
        });
        let mut cmp = compare(&blue_ref, &blue_safe, &[]).unwrap();
        cmp.tolerate_glyph_rasterization(&blue_ref, &blue_safe, &glyphs);
        assert_eq!(cmp.metrics.mismatch, 0.0);

        // White text on dark blue background with heavier coverage.
        let bg = Rgba([40, 95, 162, 255]);
        let inv_ref = canvas(|x, y| {
            if x == 10 && (6..14).contains(&y) {
                WHITE
            } else {
                bg
            }
        });
        let inv_safe = canvas(|x, y| {
            if x == 10 && (6..14).contains(&y) {
                Rgba([205, 220, 238, 255])
            } else {
                bg
            }
        });
        let mut cmp = compare(&inv_ref, &inv_safe, &[]).unwrap();
        cmp.tolerate_glyph_rasterization(&inv_ref, &inv_safe, &glyphs);
        assert_eq!(cmp.metrics.mismatch, 0.0);

        // Missing white glyph on dark blue background must still fail.
        let inv_missing = canvas(|_, _| bg);
        let mut cmp = compare(&inv_ref, &inv_missing, &[]).unwrap();
        cmp.tolerate_glyph_rasterization(&inv_ref, &inv_missing, &glyphs);
        assert!(cmp.metrics.mismatch > 0.0);

        // Wrong-hue glyph (red vs blue) must still fail.
        let red_safe = canvas(|x, y| {
            if x == 10 && (6..14).contains(&y) {
                RED
            } else {
                WHITE
            }
        });
        let mut cmp = compare(&blue_ref, &red_safe, &[]).unwrap();
        cmp.tolerate_glyph_rasterization(&blue_ref, &red_safe, &glyphs);
        assert!(cmp.metrics.mismatch > 0.0);
    }
}
