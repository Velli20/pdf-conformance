//! Lists the PDF features a document uses and the crates that implement them.

use crate::model::Inventory;
use pdf_object_collection::object_collection::ObjectCollection;
use pdf_object_reader::{
    ObjectAccess, ObjectReader, ReadSession, dictionary::Dictionary, object_variant::ObjectVariant,
    pdf_name::PdfName,
};
use std::collections::{BTreeMap, BTreeSet};

/// Color space families worth reporting; device spaces are omitted as ubiquitous.
const COLOR_SPACES: [&[u8]; 9] = [
    b"ICCBased",
    b"Indexed",
    b"Separation",
    b"DeviceN",
    b"Lab",
    b"CalRGB",
    b"CalGray",
    b"Pattern",
    b"NChannel",
];

/// Feature prefixes and the crates that implement them.
const CRATES: [(&str, &str); 22] = [
    ("font:Type3", "pdf-canvas (Type3 glyph procedures)"),
    ("font:", "pdf-font"),
    ("font_program:", "pdf-font"),
    ("non_embedded_font", "pdf-text-engine (font substitution)"),
    ("filter:JBIG2Decode", "pdf-jbig2"),
    ("filter:CCITTFaxDecode", "pdf-ccitt"),
    ("filter:JPXDecode", "pdf-image"),
    ("filter:DCTDecode", "pdf-image"),
    ("filter:", "pdf-filter"),
    ("image", "pdf-image"),
    ("shading:", "pdf-shading"),
    ("pattern:tiling", "pdf-canvas (tiling_shader)"),
    ("pattern:shading", "pdf-shading"),
    ("function:type4", "pdf-postscript"),
    ("function:", "pdf-function"),
    ("colorspace:", "pdf-color-space"),
    ("blend:", "pdf-graphics-skia (blend modes)"),
    ("soft_mask:", "pdf-canvas (mask_layer)"),
    ("transparency_group", "pdf-canvas (mask_layer)"),
    (
        "annotation:",
        "pdf-annotation-core (not part of the compared render)",
    ),
    ("optional_content", "pdf-document (optional content)"),
    ("xfa", "unsupported (XFA forms)"),
];

/// The traversal through which scanned values are resolved.
type Objects<'reader> = ReadSession<'reader, ObjectCollection>;

/// Scans every loaded object.
pub fn scan(reader: &ObjectReader<ObjectCollection>) -> Inventory {
    let mut features = BTreeMap::<String, usize>::new();
    let mut non_embedded = BTreeSet::new();
    let mut non_embedded_identity_cid = BTreeSet::new();
    let objects = &mut reader.session();
    for object in reader.source().map.values() {
        let dictionary = match object {
            ObjectVariant::Dictionary(dictionary) => dictionary,
            ObjectVariant::Stream(stream) => {
                let dictionary = &stream.dictionary;
                for filter in names(objects, dictionary.get(b"Filter")) {
                    count(&mut features, format!("filter:{filter}"));
                }
                dictionary
            }
            _ => continue,
        };
        scan_dictionary(
            objects,
            dictionary,
            &mut features,
            &mut non_embedded,
            &mut non_embedded_identity_cid,
        );
        walk(objects, object, 0, &mut features);
    }
    if !non_embedded.is_empty() {
        count(&mut features, "non_embedded_font".to_owned());
    }
    let likely_crates = features
        .keys()
        .filter_map(|feature| {
            CRATES
                .iter()
                .find(|(prefix, _)| feature.starts_with(prefix))
                .map(|(_, name)| (*name).to_owned())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Inventory {
        features: features.into_iter().collect(),
        non_embedded_fonts: non_embedded.into_iter().collect(),
        non_embedded_identity_cid_fonts: non_embedded_identity_cid.into_iter().collect(),
        likely_crates,
    }
}

fn count(features: &mut BTreeMap<String, usize>, feature: String) {
    let entry = features.entry(feature).or_default();
    *entry = entry.saturating_add(1);
}

fn name(objects: &mut Objects<'_>, value: &ObjectVariant) -> Option<String> {
    let name = objects.read::<PdfName>(value).ok()?;
    Some(String::from_utf8_lossy(name.as_bytes()).into_owned())
}

/// Returns a name, or the names of an array.
fn names(objects: &mut Objects<'_>, value: Option<&ObjectVariant>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    let Ok(resolved) = objects.resolve(value) else {
        return Vec::new();
    };
    match resolved.value() {
        ObjectVariant::Array(items) => items
            .iter()
            .filter_map(|item| name(objects, item))
            .collect(),
        _ => name(objects, value).into_iter().collect(),
    }
}

fn get_name(objects: &mut Objects<'_>, dictionary: &Dictionary, key: &[u8]) -> Option<String> {
    name(objects, dictionary.get(key)?)
}

fn get_integer(objects: &mut Objects<'_>, dictionary: &Dictionary, key: &[u8]) -> Option<i64> {
    objects.read(dictionary.get(key)?).ok()
}

/// Returns the `/S` name of the dictionary held by `key`, such as a soft mask or a group.
fn get_dictionary_kind(
    objects: &mut Objects<'_>,
    dictionary: &Dictionary,
    key: &[u8],
) -> Option<String> {
    let resolved = objects.resolve(dictionary.get(key)?).ok()?;
    match resolved.value() {
        ObjectVariant::Dictionary(entry) => get_name(objects, entry, b"S"),
        _ => None,
    }
}

fn scan_dictionary(
    objects: &mut Objects<'_>,
    dictionary: &Dictionary,
    features: &mut BTreeMap<String, usize>,
    non_embedded: &mut BTreeSet<String>,
    non_embedded_identity_cid: &mut BTreeSet<String>,
) {
    let kind = get_name(objects, dictionary, b"Type");
    let subtype = get_name(objects, dictionary, b"Subtype");
    match (kind.as_deref(), subtype.as_deref()) {
        (Some("Font"), Some(subtype)) => {
            count(features, format!("font:{subtype}"));
            // Simple fonts without a descriptor are the standard 14, never embedded.
            if matches!(subtype, "Type1" | "MMType1" | "TrueType")
                && dictionary.get(b"FontDescriptor").is_none()
                && let Some(font) = get_name(objects, dictionary, b"BaseFont")
            {
                non_embedded.insert(font);
            }
            if subtype == "Type0"
                && matches!(
                    get_name(objects, dictionary, b"Encoding").as_deref(),
                    Some("Identity-H" | "Identity-V")
                )
            {
                scan_identity_cid_descendants(
                    objects,
                    dictionary,
                    non_embedded,
                    non_embedded_identity_cid,
                );
            }
        }
        (Some("Annot"), Some(subtype)) => count(features, format!("annotation:{subtype}")),
        (_, Some("Image")) => {
            count(features, "image".to_owned());
            if dictionary.get(b"SMask").is_some() {
                count(features, "image:soft_mask".to_owned());
            }
            if matches!(
                dictionary.get(b"ImageMask"),
                Some(ObjectVariant::Boolean(true))
            ) {
                count(features, "image:stencil_mask".to_owned());
            }
            if let Some(bits) = get_integer(objects, dictionary, b"BitsPerComponent")
                && bits != 8
            {
                count(features, format!("image:{bits}_bits"));
            }
        }
        _ => {}
    }
    if kind.as_deref() == Some("FontDescriptor") {
        let program = [&b"FontFile"[..], b"FontFile2", b"FontFile3"]
            .into_iter()
            .find(|key| dictionary.get(key).is_some());
        match program {
            Some(key) => count(
                features,
                format!("font_program:{}", String::from_utf8_lossy(key)),
            ),
            None => {
                if let Some(font) = get_name(objects, dictionary, b"FontName") {
                    non_embedded.insert(font);
                }
            }
        }
    }
    if let Some(shading) = get_integer(objects, dictionary, b"ShadingType") {
        count(features, format!("shading:type{shading}"));
    }
    match get_integer(objects, dictionary, b"PatternType") {
        Some(1) => count(features, "pattern:tiling".to_owned()),
        Some(2) => count(features, "pattern:shading".to_owned()),
        _ => {}
    }
    if let Some(function) = get_integer(objects, dictionary, b"FunctionType") {
        count(features, format!("function:type{function}"));
    }
    for mode in names(objects, dictionary.get(b"BM")) {
        if mode != "Normal" && mode != "Compatible" {
            count(features, format!("blend:{mode}"));
        }
    }
    if let Some(kind) = get_dictionary_kind(objects, dictionary, b"SMask") {
        count(features, format!("soft_mask:{kind}"));
    }
    if get_dictionary_kind(objects, dictionary, b"Group").as_deref() == Some("Transparency") {
        count(features, "transparency_group".to_owned());
    }
    if dictionary.get(b"OCProperties").is_some() {
        count(features, "optional_content".to_owned());
    }
    if dictionary.get(b"XFA").is_some() {
        count(features, "xfa".to_owned());
    }
}

/// Finds color space arrays nested anywhere in an object without following references
/// into nested values.
fn walk(
    objects: &mut Objects<'_>,
    object: &ObjectVariant,
    depth: usize,
    features: &mut BTreeMap<String, usize>,
) {
    if depth > 8 {
        return;
    }
    let next = depth.saturating_add(1);
    match object {
        ObjectVariant::Array(items) => {
            if let Some(family) = items.first().and_then(|item| name(objects, item))
                && COLOR_SPACES.contains(&family.as_bytes())
            {
                count(features, format!("colorspace:{family}"));
            }
            for item in items.iter() {
                walk(objects, item, next, features);
            }
        }
        ObjectVariant::Dictionary(dictionary) => {
            for (_, value) in dictionary.iter() {
                walk(objects, value, next, features);
            }
        }
        ObjectVariant::Stream(stream) => {
            for (_, value) in stream.dictionary.iter() {
                walk(objects, value, next, features);
            }
        }
        _ => {}
    }
}

/// Checks a `Type0` font's `/DescendantFonts` for CIDFonts without an embedded font program.
fn scan_identity_cid_descendants(
    objects: &mut Objects<'_>,
    type0: &Dictionary,
    non_embedded: &mut BTreeSet<String>,
    non_embedded_identity_cid: &mut BTreeSet<String>,
) {
    let Some(descendants_value) = type0.get(b"DescendantFonts") else {
        return;
    };
    let Ok(resolved) = objects.resolve(descendants_value) else {
        return;
    };
    let descendants: Vec<ObjectVariant> = match resolved.value() {
        ObjectVariant::Array(items) => items.iter().cloned().collect(),
        ObjectVariant::Dictionary(_) => vec![resolved.value().clone()],
        _ => return,
    };
    let base_font = get_name(objects, type0, b"BaseFont");
    for item in &descendants {
        let Ok(resolved_desc) = objects.resolve(item) else {
            continue;
        };
        let ObjectVariant::Dictionary(descendant) = resolved_desc.value() else {
            continue;
        };
        let (embedded, descriptor_name) = match descendant
            .get(b"FontDescriptor")
            .and_then(|value| objects.resolve(value).ok())
        {
            Some(resolved_fd) => match resolved_fd.value() {
                ObjectVariant::Dictionary(fd) => {
                    let has_program = [&b"FontFile"[..], b"FontFile2", b"FontFile3"]
                        .into_iter()
                        .any(|key| fd.get(key).is_some());
                    (has_program, get_name(objects, fd, b"FontName"))
                }
                _ => (false, None),
            },
            None => (false, None),
        };
        if !embedded {
            let font_name = descriptor_name
                .or_else(|| get_name(objects, descendant, b"BaseFont"))
                .or_else(|| base_font.clone())
                .unwrap_or_else(|| "Identity-CID".to_owned());
            non_embedded.insert(font_name.clone());
            non_embedded_identity_cid.insert(font_name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use pdf_document::reader::PdfReader;

    fn scan_pdf(pdf: &[u8]) -> Inventory {
        let report = PdfReader
            .read_with_report(Bytes::copy_from_slice(pdf), None)
            .unwrap();
        scan(report.document().objects())
    }

    fn minimal_pdf(extra_objects: &[&str]) -> Vec<u8> {
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Font << /F1 4 0 R >> >> >>",
        ];
        objects.extend_from_slice(extra_objects);
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            let number = index.saturating_add(1);
            out.push_str(&format!("{number} 0 obj\n{body}\nendobj\n"));
        }
        let xref_offset = out.len();
        let count = objects.len().saturating_add(1);
        out.push_str(&format!("xref\n0 {count}\n0000000000 65535 f \n"));
        for offset in offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        ));
        out.into_bytes()
    }

    #[test]
    fn detects_non_embedded_identity_cid_fonts() {
        let pdf = minimal_pdf(&[
            "<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-H /DescendantFonts [5 0 R] >>",
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial /FontDescriptor 6 0 R >>",
            "<< /Type /FontDescriptor /FontName /Arial >>",
        ]);
        let inv = scan_pdf(&pdf);
        assert_eq!(inv.non_embedded_identity_cid_fonts, vec!["Arial"]);
        assert!(inv.non_embedded_fonts.contains(&"Arial".to_owned()));

        // Indirect /DescendantFonts array (as in issue19550.pdf).
        let indirect = minimal_pdf(&[
            "<< /Type /Font /Subtype /Type0 /BaseFont /Arial,Bold /Encoding /Identity-V /DescendantFonts 5 0 R >>",
            "[6 0 R]",
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial,Bold /FontDescriptor 7 0 R >>",
            "<< /Type /FontDescriptor /FontName /Arial,Bold >>",
        ]);
        assert_eq!(
            scan_pdf(&indirect).non_embedded_identity_cid_fonts,
            vec!["Arial,Bold"]
        );
    }

    #[test]
    fn ignores_embedded_identity_cid_fonts_and_simple_fonts() {
        let embedded = minimal_pdf(&[
            "<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-H /DescendantFonts [5 0 R] >>",
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial /FontDescriptor 6 0 R >>",
            "<< /Type /FontDescriptor /FontName /Arial /FontFile2 7 0 R >>",
            "<< /Length 0 >>\nstream\n\nendstream",
        ]);
        assert!(
            scan_pdf(&embedded)
                .non_embedded_identity_cid_fonts
                .is_empty()
        );

        let simple = minimal_pdf(&[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding /WinAnsiEncoding >>",
        ]);
        let inv = scan_pdf(&simple);
        assert!(inv.non_embedded_identity_cid_fonts.is_empty());
        assert_eq!(inv.non_embedded_fonts, vec!["Times-Roman"]);
    }
}
