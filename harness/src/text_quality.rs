//! Detects false positives where the reference renderer (PDFium) produces gibberish or
//! misrendered text while Safe-PDF renders clean, readable text.
//!
//! Two complementary signals feed into [`outlier_reason`]:
//! 1. **Extracted-text gibberish** (`OutlierReason::ReferenceGibberishText`): PDFium extracts
//!    control characters, replacement characters, private-use code points, or raw CIDs mapped
//!    into IPA/phonetic Unicode blocks (or symbol soup) while Safe-PDF extracts clean, readable
//!    text in the same regions.
//! 2. **Non-embedded Identity-H/V CIDFont fallback** (`OutlierReason::IdentityCidFallback`):
//!    even when a PDF supplies `/ToUnicode` (making PDFium's extracted text look clean), PDFium
//!    maps raw CIDs directly to a substitute font's glyph IDs and renders garbled or blank text,
//!    while Safe-PDF lays out clean text and an independent context renderer closely agrees with
//!    Safe-PDF and strongly disagrees with PDFium.

use crate::model::{ContextScore, OutlierReason, PageOutput, Region};

/// Minimum readable letters/digits required in Safe-PDF text across a page to treat it as
/// coherent text rather than isolated punctuation or stray glyphs.
const MIN_PAGE_READABLE: usize = 4;

/// Minimum readable letters/digits in a single region's Safe-PDF text to count as clean.
const MIN_REGION_READABLE: usize = 3;

/// Factor by which a context renderer's mismatch against Safe-PDF may exceed the run's pass
/// tolerance when corroborating strong gibberish or Identity-CID fallback (handles slight
/// substitute-font weight differences when Safe-PDF and pdf.js render the exact same text).
const NEAR_MATCH_TOLERANCE_FACTOR: f64 = 2.0;

/// Minimum ratio by which PDFium's mismatch must exceed the context renderer's mismatch to
/// prove PDFium is the geometric outlier in the near-match case.
const OUTLIER_MISMATCH_RATIO: f64 = 5.0;

/// Character-class breakdown of an extracted text string, ignoring whitespace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextProfile {
    /// Total non-whitespace Unicode scalar values.
    pub total: usize,
    /// Control characters (excluding whitespace), `U+FFFD`, Private Use Area, and
    /// Unicode non-characters.
    pub severe_garbage: usize,
    /// IPA/phonetic/spacing-modifier/control-picture characters typical of raw CIDs read
    /// directly as Unicode code points.
    pub suspicious_symbols: usize,
    /// Ordinary alphabetic letters (outside suspicious blocks) and numeric digits.
    pub readable: usize,
}

impl TextProfile {
    /// Classifies every non-whitespace character in `text`.
    pub fn analyze(text: &str) -> Self {
        let mut profile = Self::default();
        for ch in text.chars() {
            if ch.is_whitespace() {
                continue;
            }
            profile.total = profile.total.saturating_add(1);
            if is_severe_garbage(ch) {
                profile.severe_garbage = profile.severe_garbage.saturating_add(1);
            } else if is_suspicious_symbol(ch) {
                profile.suspicious_symbols = profile.suspicious_symbols.saturating_add(1);
            } else if ch.is_alphabetic() || ch.is_numeric() {
                profile.readable = profile.readable.saturating_add(1);
            }
        }
        profile
    }

    /// Total severe-garbage and suspicious-symbol characters.
    pub fn garbage(self) -> usize {
        self.severe_garbage.saturating_add(self.suspicious_symbols)
    }

    /// Returns true when the text contains almost no garbage (`<= 5%`) and mostly readable
    /// letters or digits (`>= 50%`), with at least [`MIN_REGION_READABLE`] readable characters.
    pub fn is_clean(self) -> bool {
        self.total > 0
            && self.readable >= MIN_REGION_READABLE
            && self.garbage().saturating_mul(20) <= self.total
            && self.readable.saturating_mul(2) >= self.total
    }

    /// Returns true when the text itself looks garbled (used to ensure Safe-PDF is never
    /// producing gibberish).
    pub fn looks_gibberish(self) -> bool {
        self.total > 0
            && (self.severe_garbage >= 1
                || (self.garbage() >= 2 && self.garbage().saturating_mul(20) > self.total))
    }
}

/// Strength of extracted-text gibberish evidence for one differing region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionGibberish {
    /// Control chars, `U+FFFD`, PUA, or raw-CID IPA/phonetic blocks vs. clean Safe-PDF text.
    Strong,
    /// Punctuation/symbol soup (`<= 15%` letters/digits) vs. strongly readable Safe-PDF text.
    SymbolNoise,
}

/// Result of checking how context renderers (pdf.js, WebKit) relate to Safe-PDF on a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextCorroboration {
    /// No context renderer produced a scored image (e.g. local run without `--pdfjs`).
    Absent,
    /// At least one context renderer agrees with Safe-PDF (within tolerance, or via a strong
    /// triangle-inequality near-match when permitted).
    Agrees,
    /// At least one context renderer ran and none agreed with Safe-PDF.
    Disagrees,
}

/// Returns why a page exceeding `tolerance` against PDFium should be reported as
/// [`crate::model::Status::ReferenceOutlier`], or `None` when it remains a normal mismatch
/// or font substitution.
pub fn outlier_reason(
    output: &PageOutput,
    tolerance: f64,
    non_embedded_identity_cid_fonts: bool,
) -> Option<OutlierReason> {
    if output.reference_outlier() {
        return Some(OutlierReason::ContextConsensus);
    }
    let metrics = output.metrics.as_ref()?;
    if metrics.safe_ink == 0.0 || output.regions.is_empty() {
        return None;
    }
    if !all_regions_are_clean_safe_text(&output.regions) {
        return None;
    }
    if let Some(reason) = reference_gibberish_outlier(output, metrics.mismatch, tolerance) {
        return Some(reason);
    }
    if non_embedded_identity_cid_fonts && identity_cid_outlier(output, metrics.mismatch, tolerance)
    {
        return Some(OutlierReason::IdentityCidFallback);
    }
    None
}

/// Checks whether PDFium's extracted text is gibberish while Safe-PDF's is clean, corroborated
/// by context renderers when any ran.
fn reference_gibberish_outlier(
    output: &PageOutput,
    ref_mismatch: f64,
    tolerance: f64,
) -> Option<OutlierReason> {
    let mut total_pixels = 0u64;
    let mut strong_pixels = 0u64;
    let mut any_gibberish_pixels = 0u64;
    let mut gibberish_safe_readable = 0usize;

    for region in &output.regions {
        total_pixels = total_pixels.saturating_add(region.mismatched);
        if let Some(kind) = classify_region_text(&region.reference_text, &region.safe_text) {
            any_gibberish_pixels = any_gibberish_pixels.saturating_add(region.mismatched);
            if kind == RegionGibberish::Strong {
                strong_pixels = strong_pixels.saturating_add(region.mismatched);
            }
            gibberish_safe_readable = gibberish_safe_readable
                .saturating_add(TextProfile::analyze(&region.safe_text).readable);
        }
    }

    if total_pixels == 0
        || gibberish_safe_readable < MIN_PAGE_READABLE
        || any_gibberish_pixels.saturating_mul(2) < total_pixels
    {
        return None;
    }

    let strong_majority = strong_pixels.saturating_mul(2) >= total_pixels;
    let corroboration =
        context_corroboration(&output.context, ref_mismatch, tolerance, strong_majority);
    match (strong_majority, corroboration) {
        (true, ContextCorroboration::Agrees | ContextCorroboration::Absent)
        | (false, ContextCorroboration::Agrees) => Some(OutlierReason::ReferenceGibberishText),
        _ => None,
    }
}

/// Checks whether a non-embedded `Identity-H`/`Identity-V` CIDFont document has clean Safe-PDF
/// text and a context renderer that closely matches Safe-PDF while strongly disagreeing with
/// PDFium (catches visual gibberish masked by `/ToUnicode`, such as `issue12418` and
/// `issue2840`).
fn identity_cid_outlier(output: &PageOutput, ref_mismatch: f64, tolerance: f64) -> bool {
    let safe_readable: usize = output
        .regions
        .iter()
        .map(|region| TextProfile::analyze(&region.safe_text).readable)
        .fold(0, usize::saturating_add);
    if safe_readable < MIN_PAGE_READABLE {
        return false;
    }
    context_corroboration(&output.context, ref_mismatch, tolerance, true)
        == ContextCorroboration::Agrees
}

/// Verifies that every differing region on the page is page-content text (no graphics or
/// annotation diffs), Safe-PDF produced no gibberish in any region, and Safe-PDF did not drop
/// clean text that PDFium extracted.
fn all_regions_are_clean_safe_text(regions: &[Region]) -> bool {
    regions.iter().all(|region| {
        if region.annotation.is_some()
            || (region.reference_text.is_empty() && region.safe_text.is_empty())
        {
            return false;
        }
        let reference = TextProfile::analyze(&region.reference_text);
        let safe = TextProfile::analyze(&region.safe_text);
        if safe.looks_gibberish() {
            return false;
        }
        // Reject pages where PDFium extracted clean readable text and Safe-PDF dropped most
        // of it (e.g. missing glyphs in `issue11131_reduced` or `issue15893_reduced`).
        if reference.is_clean()
            && reference.readable >= MIN_PAGE_READABLE
            && safe.readable.saturating_mul(2) < reference.readable
        {
            return false;
        }
        true
    })
}

/// Classifies whether `reference` is gibberish compared to clean `safe` text in one region.
fn classify_region_text(reference: &str, safe: &str) -> Option<RegionGibberish> {
    if reference == safe {
        return None;
    }
    let ref_profile = TextProfile::analyze(reference);
    let safe_profile = TextProfile::analyze(safe);
    if ref_profile.total == 0 || !safe_profile.is_clean() {
        return None;
    }
    let ref_garbage = ref_profile.garbage();
    if ref_profile.severe_garbage >= 1
        || (ref_garbage >= 3 && ref_garbage.saturating_mul(4) >= ref_profile.total)
    {
        return Some(RegionGibberish::Strong);
    }
    if ref_profile.total >= MIN_PAGE_READABLE
        && ref_profile.readable.saturating_mul(20) <= ref_profile.total.saturating_mul(3)
        && safe_profile.readable >= MIN_PAGE_READABLE
        && safe_profile.readable.saturating_mul(20) >= safe_profile.total.saturating_mul(13)
    {
        return Some(RegionGibberish::SymbolNoise);
    }
    None
}

/// Evaluates whether scored context renderers corroborate Safe-PDF against PDFium.
fn context_corroboration(
    scores: &[ContextScore],
    ref_mismatch: f64,
    tolerance: f64,
    allow_near_match: bool,
) -> ContextCorroboration {
    let mut any_scored = false;
    let mut any_agrees = false;
    for score in scores {
        let Some(mismatch) = score.mismatch else {
            continue;
        };
        any_scored = true;
        if score.matches
            || (allow_near_match
                && is_triangle_near_match(score, mismatch, ref_mismatch, tolerance))
        {
            any_agrees = true;
        }
    }
    if !any_scored {
        ContextCorroboration::Absent
    } else if any_agrees {
        ContextCorroboration::Agrees
    } else {
        ContextCorroboration::Disagrees
    }
}

/// Returns true when a context renderer is slightly above `tolerance` (e.g. bold vs. regular
/// weight of the same substituted text) while PDFium differs dramatically from both Safe-PDF
/// and the context renderer.
fn is_triangle_near_match(
    score: &ContextScore,
    context_mismatch: f64,
    ref_mismatch: f64,
    tolerance: f64,
) -> bool {
    if context_mismatch > tolerance * NEAR_MATCH_TOLERANCE_FACTOR {
        return false;
    }
    let threshold = context_mismatch * OUTLIER_MISMATCH_RATIO;
    if ref_mismatch < threshold {
        return false;
    }
    score
        .reference_mismatch
        .is_none_or(|ref_vs_context| ref_vs_context >= threshold)
}

fn is_severe_garbage(ch: char) -> bool {
    ch.is_control()
        || ch == '\u{FFFD}'
        || matches!(
            ch,
            '\u{E000}'..='\u{F8FF}'
                | '\u{F0000}'..='\u{FFFFD}'
                | '\u{100000}'..='\u{10FFFD}'
                | '\u{FDD0}'..='\u{FDEF}'
                | '\u{FFFE}'
                | '\u{FFFF}'
        )
}

fn is_suspicious_symbol(ch: char) -> bool {
    matches!(
        ch,
        '\u{0250}'..='\u{02FF}'
            | '\u{1D00}'..='\u{1DBF}'
            | '\u{2400}'..='\u{243F}'
            | '\u{FFF0}'..='\u{FFFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContextRenderer, Metrics, RegionClass};

    const TOLERANCE: f64 = 0.002;

    fn text_region(reference: &str, safe: &str, mismatched: u64) -> Region {
        Region {
            pixels: [0, 0, 100, 30],
            page_space: None,
            mismatched,
            class: RegionClass::MissingInk,
            shift: None,
            reference_text: reference.to_owned(),
            safe_text: safe.to_owned(),
            draws: Vec::new(),
            annotation: None,
        }
    }

    fn context(
        renderer: ContextRenderer,
        mismatch: f64,
        reference_mismatch: Option<f64>,
    ) -> ContextScore {
        ContextScore {
            renderer,
            mismatch: Some(mismatch),
            reference_mismatch,
            matches: mismatch <= TOLERANCE,
            error: None,
            file: None,
        }
    }

    fn page(mismatch: f64, regions: Vec<Region>, context: Vec<ContextScore>) -> PageOutput {
        PageOutput {
            metrics: Some(Metrics {
                mismatch,
                reference_ink: 0.05,
                safe_ink: 0.05,
                ..Metrics::default()
            }),
            regions,
            context,
            ..PageOutput::default()
        }
    }

    #[test]
    fn detects_issue15033_hebrew_vs_pdfium_gibberish() {
        let regions = vec![
            text_region("ʮ\u{0005}ʲʡ\u{0003}\u{0003}", "מ\"עב     לו", 2695),
            text_region("\u{001d}ʡ\u{0003}ʥʰʺʥ", ":ב ונתוא ור", 2336),
            text_region("ʣʥʡʫʬ\n510", "דובכלמ.ע510", 769),
            text_region("\u{001d}ʭʥʬʹʺʬ", ":םולשתל כ\"ה", 734),
        ];

        // With single agreeing context renderer (pdf.js, as on Linux CI).
        let with_pdfjs = page(
            0.0076,
            regions.clone(),
            vec![context(ContextRenderer::Pdfjs, 0.00075, Some(0.0076))],
        );
        assert_eq!(
            outlier_reason(&with_pdfjs, TOLERANCE, true),
            Some(OutlierReason::ReferenceGibberishText)
        );

        // Without context renderers (local run / repro), strong gibberish still triggers.
        let without_context = page(0.0076, regions.clone(), Vec::new());
        assert_eq!(
            outlier_reason(&without_context, TOLERANCE, true),
            Some(OutlierReason::ReferenceGibberishText)
        );

        // If a context renderer ran and disagreed, never override.
        let context_disagrees = page(
            0.0076,
            regions,
            vec![context(ContextRenderer::Pdfjs, 0.02, Some(0.001))],
        );
        assert_eq!(outlier_reason(&context_disagrees, TOLERANCE, true), None);
    }

    #[test]
    fn detects_issue12418_and_issue2840_identity_cid_fallbacks() {
        // issue12418: /ToUnicode makes PDFium's extracted text clean, while pixels are gibberish.
        let issue12418 = page(
            0.034,
            vec![text_region(
                "Uvolnění vinkulace –",
                "Uvolnění vinkulace –",
                1200,
            )],
            vec![context(ContextRenderer::Pdfjs, 0.00218, Some(0.033))],
        );
        assert_eq!(
            outlier_reason(&issue12418, TOLERANCE, true),
            Some(OutlierReason::IdentityCidFallback)
        );
        // Without a non-embedded Identity CIDFont, do not treat clean text near-match as outlier.
        assert_eq!(outlier_reason(&issue12418, TOLERANCE, false), None);

        // issue2840: PDFium dropped Cyrillic text entirely, Safe-PDF & pdf.js rendered it.
        let issue2840 = page(
            0.0336,
            vec![text_region("", "Номер полиса", 900)],
            vec![context(ContextRenderer::Pdfjs, 0.00307, Some(0.033))],
        );
        assert_eq!(
            outlier_reason(&issue2840, TOLERANCE, true),
            Some(OutlierReason::IdentityCidFallback)
        );
    }

    #[test]
    fn rejects_real_safe_pdf_bugs_and_normal_font_substitution() {
        // issue19550: PDFium rendered gibberish, Safe-PDF dropped Cyrillic text (only "."),
        // and pdf.js strongly disagrees.
        let issue19550 = page(
            0.0135,
            vec![text_region("ĚÁ Á Á", ".", 800)],
            vec![context(ContextRenderer::Pdfjs, 0.0367, Some(0.035))],
        );
        assert_eq!(outlier_reason(&issue19550, TOLERANCE, true), None);

        // issue11131_reduced: Safe-PDF dropped glyphs from clean English text.
        let missing_glyphs = page(
            0.0228,
            vec![text_region(
                "Operating Account Consolidated Statement",
                "p r ti g ou t o soli t St t t",
                1400,
            )],
            vec![context(ContextRenderer::Pdfjs, 0.0163, Some(0.001))],
        );
        assert_eq!(outlier_reason(&missing_glyphs, TOLERANCE, true), None);

        // issue5954: normal serif vs. sans substitution on a simple Type1 font (no Identity CID).
        let normal_sub = page(
            0.0254,
            vec![text_region("Issue 5954", "Issue 5954", 600)],
            vec![context(ContextRenderer::Pdfjs, 0.00151, Some(0.025))],
        );
        assert_eq!(outlier_reason(&normal_sub, TOLERANCE, false), None);

        // Mixed text + non-text graphics difference (like issue6413) must not be dismissed.
        let mixed = page(
            0.012,
            vec![
                text_region("ʮ\u{0005}ʲʡ\u{0003}", "מ\"עב לו", 1000),
                text_region("", "", 400),
            ],
            vec![context(ContextRenderer::Pdfjs, 0.0005, Some(0.012))],
        );
        assert_eq!(outlier_reason(&mixed, TOLERANCE, true), None);

        // Reverse gibberish (Safe-PDF garbled, PDFium clean) is a real Safe-PDF bug.
        let reverse = page(
            0.01,
            vec![text_region(
                "Hello World",
                "ʮ\u{0005}ʲʡ\u{0003}\u{0003}",
                1000,
            )],
            Vec::new(),
        );
        assert_eq!(outlier_reason(&reverse, TOLERANCE, true), None);

        // Identical IPA text in both renderers (e.g. linguistics PDF) is not gibberish.
        let ipa = page(0.01, vec![text_region("ʡʣʥʫʬ", "ʡʣʥʫʬ", 500)], Vec::new());
        assert_eq!(outlier_reason(&ipa, TOLERANCE, false), None);
    }

    #[test]
    fn symbol_noise_requires_context_corroboration() {
        let regions = vec![text_region("%$%$( +", "חשבונית מס", 900)];
        let no_ctx = page(0.01, regions.clone(), Vec::new());
        assert_eq!(outlier_reason(&no_ctx, TOLERANCE, false), None);

        let with_ctx = page(
            0.01,
            regions,
            vec![context(ContextRenderer::Pdfjs, 0.0008, Some(0.01))],
        );
        assert_eq!(
            outlier_reason(&with_ctx, TOLERANCE, false),
            Some(OutlierReason::ReferenceGibberishText)
        );
    }

    #[test]
    fn context_consensus_takes_priority_over_text_heuristics() {
        let both = page(
            0.01,
            vec![text_region("ʮ\u{0005}ʲʡ\u{0003}", "מ\"עב לו", 900)],
            vec![
                context(ContextRenderer::Pdfjs, 0.0005, Some(0.01)),
                context(ContextRenderer::Webkit, 0.0006, Some(0.01)),
            ],
        );
        assert_eq!(
            outlier_reason(&both, TOLERANCE, true),
            Some(OutlierReason::ContextConsensus)
        );
    }
}
