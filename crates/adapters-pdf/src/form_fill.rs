// SPDX-License-Identifier: MIT OR Apache-2.0
//! W7 PDF form-fill route: fill an existing AcroForm field in place.
//!
//! The route is honest by construction (INV-2):
//!
//! - It NEVER creates a detached field object.  The field dict is replaced
//!   in place at its own object number (`PdfMutation::Replace`), keeping its
//!   /AcroForm linkage and every other dict key (/T, /FT, /Rect, /DA, ...).
//! - The stale `/AP` appearance stream reference is dropped, because a viewer
//!   would otherwise render the OLD value; PDF-W-008 records that no new
//!   appearance was generated (viewers must re-render from /V).
//! - Every refusal carries a registered diagnostic code: encryption
//!   (PDF-E-011), signature (PDF-E-007, force-overridable with GP-S-002/003
//!   transparency), unfillable field types (PDF-E-013), and the writer's own
//!   structural refusals (PDF-E-001/003/004/005).
//! - State facts that are not registry errors (no AcroForm, field not found,
//!   malformed field dict) are `FormFillError::Plain` — a message, not a code.
//!
//! See PDF 1.7 spec §12.2 (interactive form fields) and §12.7.4 (field
//! values).

use gp_core::diagnostics::{Diagnostic, Severity};

use crate::annot_write::pdf_object_to_lopdf;
use crate::incremental::{
    detect_signatures, set_form_field_value, BTreeVec, IncrementalError, IncrementalWriter,
    PdfMutationSet,
};
use crate::parser::{parse_pdf_data, PdfObject};

/// Which AcroForm field to fill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldSelector {
    /// Exact `/T` field name as parsed by `form::parse_acroform`
    /// (includes fields found in `/Kids` subtrees).
    Name(String),
    /// PDF object number of the field dictionary (as carried by
    /// `PdfFormField::obj_num`).
    ObjNum(u32),
}

/// Why a fill was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormFillError {
    /// Refusal with registered diagnostic codes (PDF-E-011, PDF-E-013,
    /// PDF-E-007, PDF-E-006, PDF-E-001/003/004/005, parse errors).
    Refused(Vec<Diagnostic>),
    /// Honest "nothing to fill" state fact — no AcroForm, field not found,
    /// unconvertible field dict.  Not a registry error; a message only.
    Plain(String),
}

impl std::fmt::Display for FormFillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormFillError::Refused(diags) => {
                let parts: Vec<String> = diags
                    .iter()
                    .map(|d| format!("[{}] {}", d.code, d.message))
                    .collect();
                write!(f, "{}", parts.join("; "))
            }
            FormFillError::Plain(m) => write!(f, "{}", m),
        }
    }
}

impl std::error::Error for FormFillError {}

/// Outcome of a successful (or dry-run) fill.
#[derive(Debug, Clone)]
pub struct FormFillResult {
    /// The written PDF bytes.  `None` in dry-run mode (no bytes are written).
    pub output: Option<Vec<u8>>,
    /// Whether the fill was accepted.  Always `true` on `Ok` — refusals are
    /// `Err`.  Kept explicit so callers do not have to infer it.
    pub accepted: bool,
    /// The field that was filled (`/T` name as parsed).
    pub field: String,
    /// Size of the source document in bytes.
    pub original_size: usize,
    /// Size of the output document in bytes.  In dry-run mode this equals
    /// `original_size` (nothing was written, so no output size exists).
    pub output_size: usize,
    /// Diagnostics recorded alongside the fill: PDF-W-008 (appearance not
    /// regenerated), PDF-W-009 (readonly override), GP-S-002/GP-S-003
    /// (signature force-overrides), PDF-W-004 (XFA propagation).
    pub diagnostics: Vec<Diagnostic>,
    /// Number of signatures detected in the source (0 normally).
    pub signature_count: usize,
}

/// Fill one AcroForm field in an existing PDF.
///
/// Policy order (each step refuses honestly, never silently):
/// 1. parse (parse errors keep their own codes),
/// 2. encryption → PDF-E-011,
/// 3. signatures → PDF-E-007 (force overrides with GP-S-002/GP-S-003),
/// 4. AcroForm / field lookup → `Plain` state facts,
/// 5. field-level checks on the RAW field dict: /Sig and /Btn → PDF-E-013,
///    multi-select choice → PDF-E-013, readonly → PDF-E-013 (or proceed +
///    PDF-W-009 under force),
/// 6. in-place `/V` Replace via the incremental writer (structural refusals
///    PDF-E-001/003/004/005 pass through from `check_writable`).
pub fn fill_route(
    source_bytes: &[u8],
    selector: &FieldSelector,
    value: &str,
    dry_run: bool,
    force: bool,
) -> Result<FormFillResult, FormFillError> {
    // 1. Parse.
    let doc = match parse_pdf_data(source_bytes) {
        Ok(d) => d,
        Err(diags) => return Err(FormFillError::Refused(diags)),
    };

    // 2. Encryption refusal (form-specific code; mirrors redact's PDF-E-008).
    if doc.has_encryption {
        return Err(FormFillError::Refused(vec![Diagnostic::new(
            "PDF-E-011",
            Severity::Error,
            "Form fill refused: PDF is encrypted".to_string(),
        )]));
    }

    // 3. Signature refusal unless the caller explicitly overrides.
    let sigs = detect_signatures(source_bytes);
    if !force && sigs.is_some() {
        return Err(FormFillError::Refused(vec![Diagnostic::new(
            "PDF-E-007",
            Severity::Error,
            "Form fill refused: document has digital signatures (override with force)".to_string(),
        )]));
    }

    // 4. AcroForm presence + field lookup.
    if crate::form::find_acroform(&doc).is_none() {
        return Err(FormFillError::Plain(
            "document has no AcroForm — no form fields to fill".to_string(),
        ));
    }
    let (fields, form_diags) = crate::form::parse_acroform(&doc);
    let field = match selector {
        FieldSelector::Name(n) => fields.iter().find(|f| &f.name == n),
        FieldSelector::ObjNum(num) => fields.iter().find(|f| f.obj_num == *num),
    };
    let field = match field {
        Some(f) => f.clone(),
        None => {
            return Err(FormFillError::Plain(match selector {
                FieldSelector::Name(n) => format!("no AcroForm field named '{}'", n),
                FieldSelector::ObjNum(num) => {
                    format!("no AcroForm field with object number {}", num)
                }
            }));
        }
    };

    // Inline /Fields entries carry the obj_num 0 sentinel (PDF-W-010 at
    // parse time): there is no object to Replace in place.
    if field.obj_num == 0 {
        return Err(FormFillError::Plain(format!(
            "field '{}' is embedded inline in /Fields (no object number) — not addressable for in-place write",
            field.name
        )));
    }

    // 5. Field-level checks on the RAW field dict (not the IR — the IR
    //    normalizes away exactly what the refusals need).
    let raw_obj = match doc.objects.get(&field.obj_num) {
        Some(o) => o,
        None => {
            return Err(FormFillError::Plain(format!(
                "field '{}' references missing object {}",
                field.name, field.obj_num
            )))
        }
    };
    let raw_dict = match raw_obj.as_stream_dict().or_else(|| raw_obj.as_dict()) {
        Some(d) => d,
        None => {
            return Err(FormFillError::Plain(format!(
                "field '{}' object {} is not a dictionary",
                field.name, field.obj_num
            )))
        }
    };

    // /FT: names are stored slash-less by the parser ("Tx", "Btn", ...).
    let ft = match raw_dict.get("FT") {
        Some(PdfObject::Name(n)) => n.clone(),
        _ => String::new(),
    };
    // Signature signal: /FT /Sig, or /Type /Sig — including the string
    // spelling (/Type (/Sig)) that adversarial fixtures use (W7 lead
    // fix-up; mirrors the annotation reader's string-subtype handling).
    let type_sig = raw_dict
        .get("Type")
        .and_then(crate::annot::type_name_of)
        .is_some_and(|t| t == "Sig");
    if ft == "Sig" || type_sig {
        return Err(FormFillError::Refused(vec![Diagnostic::new(
            "PDF-E-013",
            Severity::Error,
            format!(
                "field '{}' is a signature field — cannot be filled",
                field.name
            ),
        )]));
    }
    if ft == "Btn" {
        return Err(FormFillError::Refused(vec![Diagnostic::new(
            "PDF-E-013",
            Severity::Error,
            format!(
                "field '{}' is a button — text fill not supported",
                field.name
            ),
        )]));
    }

    // /Ff flag bits (Integer or Real in the wild).
    let ff_bits: i64 = match raw_dict.get("Ff") {
        Some(PdfObject::Integer(i)) => *i,
        Some(PdfObject::Real(r)) => *r as i64,
        _ => 0,
    };

    // Multi-select choice fields cannot hold a single text value honestly.
    //
    // Dual signal, because the spec bit position is the weak link:
    //   (a) /Ff bit 21 (1 << 21 = 2097152) — the MultiSelect bit per the
    //       field-flags table; NOTE: this bit position is NOT independently
    //       verified against a reference implementation (residual risk
    //       recorded in the W7 report),
    //   (b) the current /V is an Array — unambiguous multi-selection state,
    //       independent of any bit position.
    if ft == "Ch" {
        let v_is_array = matches!(raw_dict.get("V"), Some(PdfObject::Array(_)));
        if ff_bits & (1 << 21) != 0 || v_is_array {
            return Err(FormFillError::Refused(vec![Diagnostic::new(
                "PDF-E-013",
                Severity::Error,
                format!(
                    "field '{}' is a multi-select choice — single-value fill not supported",
                    field.name
                ),
            )]));
        }
    }

    // Readonly: /F bit 1 (Table 228 common field flags).  /Ff holds
    // type-specific flags — bit 0 of /Ff is NOT readonly; reading /Ff here
    // would miss every correctly flagged readonly field (W7 lead fix-up).
    // Refuse unless forced; when forced, proceed with transparency.
    let f_bits: i64 = match raw_dict.get("F") {
        Some(PdfObject::Integer(i)) => *i,
        Some(PdfObject::Real(r)) => *r as i64,
        _ => 0,
    };
    let readonly = f_bits & 0x1 != 0;
    let mut extra_diags: Vec<Diagnostic> = Vec::new();
    if readonly {
        if !force {
            return Err(FormFillError::Refused(vec![Diagnostic::new(
                "PDF-E-013",
                Severity::Error,
                format!("field '{}' is readonly (override with force)", field.name),
            )]));
        }
        extra_diags.push(Diagnostic::new(
            "PDF-W-009",
            Severity::Warning,
            format!(
                "field '{}' filled despite readonly flag — explicit --force override",
                field.name
            ),
        ));
    }

    // 6. Build the in-place Replace mutation from the ORIGINAL field dict.
    let lopdf_obj = pdf_object_to_lopdf(raw_obj).map_err(|e| {
        FormFillError::Plain(format!(
            "field '{}' object {} cannot be converted for writing: {}",
            field.name, field.obj_num, e
        ))
    })?;
    let base_dict: BTreeVec = match lopdf_obj {
        lopdf::Object::Dictionary(d) => d
            .as_hashmap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        _ => {
            return Err(FormFillError::Plain(format!(
                "field '{}' object {} is not a dictionary",
                field.name, field.obj_num
            )))
        }
    };
    // Live objects carry generation 0 by PDF convention; the parser only
    // tracks object numbers.
    let mutation = set_form_field_value((field.obj_num, 0), &base_dict, value);

    // 7. Writability gate (encryption / xref-stream / object-stream /
    //    signature), mirroring apply_annot_ops.
    let writer = IncrementalWriter::new(source_bytes);
    let mut override_diags: Vec<Diagnostic> = Vec::new();
    let mut signature_count = sigs.as_ref().map(|s| s.len()).unwrap_or(0);
    if let Err(e) = writer.check_writable() {
        let diags: Vec<Diagnostic> = match e {
            IncrementalError::ParseError(d) => vec![d],
            IncrementalError::EncryptionDetected(d) => vec![d],
            IncrementalError::XrefStreamDetected(d) => vec![d],
            IncrementalError::ObjectStreamDetected(d) => vec![d],
            IncrementalError::WriteError(d) => vec![d],
            IncrementalError::SignatureDetected { locations } => {
                // Only reachable under force (step 3 already refused without
                // it): C13 policy override — proceed, record transparency.
                signature_count = locations.len();
                let parts: String = locations
                    .iter()
                    .map(|l| format!("{}@{}", l.kind, l.offset))
                    .collect::<Vec<_>>()
                    .join(", ");
                override_diags = vec![
                    Diagnostic::new(
                        "GP-S-002",
                        Severity::Warning,
                        format!(
                            "Signature invalidated: mutation applied with explicit policy override: {}",
                            parts
                        ),
                    ),
                    Diagnostic::new(
                        "GP-S-003",
                        Severity::Info,
                        format!("{} signature(s) will be invalidated", signature_count),
                    ),
                ];
                Vec::new()
            }
        };
        if !diags.is_empty() {
            return Err(FormFillError::Refused(diags));
        }
    }

    // 8. Dry run: report what would happen, write nothing.
    if dry_run {
        let mut diags = override_diags;
        diags.extend(form_diags);
        diags.extend(extra_diags);
        return Ok(FormFillResult {
            output: None,
            accepted: true,
            field: field.name.clone(),
            original_size: source_bytes.len(),
            output_size: source_bytes.len(),
            diagnostics: diags,
            signature_count,
        });
    }

    // 9. Write.
    let mutations = PdfMutationSet {
        mutations: vec![mutation],
    };
    let result = writer.write(&mutations).map_err(|e| {
        let d = match e {
            IncrementalError::ParseError(d) => d,
            IncrementalError::EncryptionDetected(d) => d,
            IncrementalError::XrefStreamDetected(d) => d,
            IncrementalError::ObjectStreamDetected(d) => d,
            IncrementalError::WriteError(d) => d,
            IncrementalError::SignatureDetected { .. } => Diagnostic::new(
                "PDF-E-006",
                Severity::Error,
                "Form fill refused: digital signature detected".to_string(),
            ),
        };
        FormFillError::Refused(vec![d])
    })?;

    // 10. Assemble: appearance warning is ALWAYS recorded on a real write —
    //     the /AP stream was dropped, not regenerated.
    let mut diags = override_diags;
    diags.extend(form_diags);
    diags.extend(extra_diags);
    diags.push(Diagnostic::new(
        "PDF-W-008",
        Severity::Warning,
        format!(
            "field '{}' appearance not regenerated — viewers must re-render from /V",
            field.name
        ),
    ));

    Ok(FormFillResult {
        accepted: true,
        field: field.name.clone(),
        original_size: source_bytes.len(),
        output_size: result.bytes.len(),
        output: Some(result.bytes),
        diagnostics: diags,
        signature_count,
    })
}
// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_pdf_data;

    /// Minimal PDF with one AcroForm text field at object 5, wired through
    /// /AcroForm (object 6).  `field_dict` and `acroform_dict` are the raw
    /// dict bodies (without the `<< >>` wrappers).
    fn make_form_pdf(field_dict: &str, acroform_dict: &str) -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = [0u32; 7];
        let objects: [Vec<u8>; 6] = [
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /AcroForm 6 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << >> /Contents 4 0 R >>\nendobj\n"
                .to_vec(),
            b"4 0 obj\n<< /Length 0 >>\nstream\nendstream\nendobj\n".to_vec(),
            format!("5 0 obj\n<< {} >>\nendobj\n", field_dict).into_bytes(),
            format!("6 0 obj\n<< {} >>\nendobj\n", acroform_dict).into_bytes(),
        ];
        for (idx, obj) in objects.iter().enumerate() {
            offsets[idx + 1] = pdf.len() as u32;
            pdf.extend_from_slice(obj);
        }
        let xref_off = pdf.len();
        pdf.extend_from_slice(b"xref\n0 7\n");
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets.iter().skip(1) {
            pdf.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
        }
        pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
        pdf.extend_from_slice(format!("startxref\n{}\n%%EOF\n", xref_off).as_bytes());
        pdf
    }

    const DEFAULT_FIELD: &str = "/FT /Tx /T (FullName) /V () /AP 4 0 R /Rect [72 700 300 720]";
    const DEFAULT_ACROFORM: &str = "/Fields [5 0 R]";

    fn field_dict_of(pdf: &[u8], obj_num: u32) -> std::collections::BTreeMap<String, PdfObject> {
        let doc = parse_pdf_data(pdf).expect("output must parse");
        match doc.objects.get(&obj_num) {
            Some(PdfObject::Dict(d)) => d.clone(),
            other => panic!("expected dict at {}, got {:?}", obj_num, other),
        }
    }

    fn has_code(diags: &[Diagnostic], code: &str) -> bool {
        diags.iter().any(|d| d.code == code)
    }

    /// The core promise: /V replaced IN PLACE at the field's own object
    /// number, /AP dropped, every other key preserved, append-only prefix
    /// intact, PDF-W-008 recorded.
    #[test]
    fn fill_by_name_updates_value_in_place() {
        let pdf = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        let result = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "Ada Lovelace",
            false,
            false,
        )
        .expect("clean fill must succeed");
        assert!(result.accepted);
        assert_eq!(result.field, "FullName");
        assert_eq!(result.original_size, pdf.len());
        assert!(has_code(&result.diagnostics, "PDF-W-008"));

        let out = result.output.expect("real write produces bytes");
        assert!(out.starts_with(&pdf[..]), "append-only prefix invariant");
        assert_eq!(result.output_size, out.len());

        let dict = field_dict_of(&out, 5);
        match dict.get("V") {
            Some(PdfObject::String(s)) => {
                assert_eq!(std::str::from_utf8(s).unwrap(), "Ada Lovelace")
            }
            other => panic!("expected /V string, got {:?}", other),
        }
        assert!(!dict.contains_key("AP"), "stale /AP must be dropped");
        assert!(dict.contains_key("FT"), "/FT preserved");
        assert!(dict.contains_key("T"), "/T preserved");
        assert!(dict.contains_key("Rect"), "/Rect preserved");
    }

    /// An existing value is replaced, not appended to.
    #[test]
    fn fill_replaces_existing_value() {
        let pdf = make_form_pdf(
            "/FT /Tx /T (FullName) /V (Old Value) /AP 4 0 R",
            DEFAULT_ACROFORM,
        );
        let result = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "New Value",
            false,
            false,
        )
        .expect("fill must succeed");
        let out = result.output.unwrap();
        let dict = field_dict_of(&out, 5);
        match dict.get("V") {
            Some(PdfObject::String(s)) => {
                assert_eq!(std::str::from_utf8(s).unwrap(), "New Value")
            }
            other => panic!("expected /V string, got {:?}", other),
        }
    }

    /// Addressing by object number works and fills the same dict.
    #[test]
    fn fill_by_obj_num() {
        let pdf = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        let result = fill_route(
            &pdf,
            &FieldSelector::ObjNum(5),
            "obj-num fill",
            false,
            false,
        )
        .expect("obj-num fill must succeed");
        assert_eq!(result.field, "FullName");
        let out = result.output.unwrap();
        let dict = field_dict_of(&out, 5);
        match dict.get("V") {
            Some(PdfObject::String(s)) => {
                assert_eq!(std::str::from_utf8(s).unwrap(), "obj-num fill")
            }
            other => panic!("expected /V string, got {:?}", other),
        }
    }

    /// Unknown field name: honest Plain state fact, no diagnostic code.
    #[test]
    fn field_not_found_is_plain() {
        let pdf = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        let err = fill_route(
            &pdf,
            &FieldSelector::Name("NoSuchField".into()),
            "x",
            false,
            false,
        )
        .expect_err("missing field must refuse");
        match err {
            FormFillError::Plain(m) => assert!(m.contains("NoSuchField"), "{}", m),
            other => panic!("expected Plain, got {:?}", other),
        }
    }

    /// Document without AcroForm: honest Plain state fact.
    #[test]
    fn no_acroform_is_plain() {
        let with_af = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        let needle = b"/AcroForm 6 0 R".to_vec();
        let mut pdf = Vec::new();
        let mut i = 0;
        while i < with_af.len() {
            if with_af[i..].starts_with(&needle) {
                i += needle.len();
            } else {
                pdf.push(with_af[i]);
                i += 1;
            }
        }
        let err = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "x",
            false,
            false,
        )
        .expect_err("no AcroForm must refuse");
        match err {
            FormFillError::Plain(m) => assert!(m.contains("no AcroForm"), "{}", m),
            other => panic!("expected Plain, got {:?}", other),
        }
    }

    /// Readonly field (/F bit 1, Table 228): refusal PDF-E-013 without
    /// force; with force the fill proceeds and records PDF-W-009
    /// transparency.  (W7 lead fix-up: the flag lives in /F, not /Ff.)
    #[test]
    fn readonly_refused_then_forced_with_warning() {
        let pdf = make_form_pdf(
            "/FT /Tx /T (FullName) /V () /F 1 /AP 4 0 R",
            DEFAULT_ACROFORM,
        );
        let refused = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "x",
            false,
            false,
        )
        .expect_err("readonly must refuse without force");
        match refused {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-013"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }

        let forced = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "forced",
            false,
            true,
        )
        .expect("force must proceed");
        assert!(has_code(&forced.diagnostics, "PDF-W-009"));
        let out = forced.output.unwrap();
        let dict = field_dict_of(&out, 5);
        match dict.get("V") {
            Some(PdfObject::String(s)) => assert_eq!(std::str::from_utf8(s).unwrap(), "forced"),
            other => panic!("expected /V string, got {:?}", other),
        }
    }

    /// /Ff bit 0 is NOT the readonly flag (readonly lives in /F, Table
    /// 228).  A field carrying only /Ff 1 must fill normally — regression
    /// guard for the W7 lead fix-up that read /Ff bit 0 as readonly.
    #[test]
    fn ff_bit0_is_not_readonly() {
        let pdf = make_form_pdf("/FT /Tx /T (FullName) /V () /Ff 1", DEFAULT_ACROFORM);
        let result = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "x",
            false,
            false,
        )
        .expect("/Ff 1 alone must not refuse");
        assert!(result.accepted);
        assert!(
            !has_code(&result.diagnostics, "PDF-E-013")
                && !has_code(&result.diagnostics, "PDF-W-009"),
            "no readonly refusal/warning expected: {:?}",
            result.diagnostics
        );
    }

    /// Signature-field detection must also catch the string spelling
    /// (/Type (/Sig), no /FT) that adversarial fixtures use — PDF-E-013.
    #[test]
    fn string_typed_sig_field_refused() {
        let pdf = make_form_pdf("/Type (/Sig) /T (SigStr) /V ()", DEFAULT_ACROFORM);
        let doc = parse_pdf_data(&pdf).expect("fixture parses");
        let (fields, _) = crate::form::parse_acroform(&doc);
        assert_eq!(fields.len(), 1);
        assert_eq!(
            fields[0].field_type, "signature",
            "/Type (/Sig) must map to signature"
        );
        let err = fill_route(
            &pdf,
            &FieldSelector::Name("SigStr".into()),
            "x",
            false,
            true, // force does NOT unlock signature fields
        )
        .expect_err("string-typed signature field must refuse");
        match err {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-013"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }
    }

    /// Inline /Fields dict entries (the signed-pdf corpus shape): surfaced
    /// with the obj_num 0 sentinel + PDF-W-010, and the fill route refuses
    /// them as unaddressable instead of silently dropping or mis-writing.
    #[test]
    fn inline_fields_entry_surfaced_and_fill_refused() {
        let pdf = make_form_pdf(DEFAULT_FIELD, "/Fields [<< /FT /Tx /T (Inline1) /V () >>]");
        let doc = parse_pdf_data(&pdf).expect("fixture parses");
        let (fields, diags) = crate::form::parse_acroform(&doc);
        assert_eq!(fields.len(), 1, "inline entry must surface");
        assert_eq!(fields[0].name, "Inline1");
        assert_eq!(fields[0].obj_num, 0, "inline sentinel object number");
        assert!(
            has_code(&diags, "PDF-W-010"),
            "inline entry must warn: {:?}",
            diags
        );
        let err = fill_route(
            &pdf,
            &FieldSelector::Name("Inline1".into()),
            "x",
            false,
            false,
        )
        .expect_err("inline field must refuse");
        match err {
            FormFillError::Plain(m) => assert!(
                m.contains("inline"),
                "refusal must explain the inline sentinel: {}",
                m
            ),
            other => panic!("expected Plain, got {:?}", other),
        }
    }

    /// Signature fields cannot be filled — PDF-E-013, even under force.
    #[test]
    fn sig_field_refused() {
        let pdf = make_form_pdf("/FT /Sig /T (Sig1) /V ()", DEFAULT_ACROFORM);
        let err = fill_route(
            &pdf,
            &FieldSelector::Name("Sig1".into()),
            "x",
            false,
            true, // force does NOT unlock signature fields
        )
        .expect_err("signature field must refuse");
        match err {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-013"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }
    }

    /// Button fields: text fill not supported — PDF-E-013.
    #[test]
    fn button_field_refused() {
        let pdf = make_form_pdf("/FT /Btn /T (Btn1) /V ()", DEFAULT_ACROFORM);
        let err = fill_route(&pdf, &FieldSelector::Name("Btn1".into()), "x", false, false)
            .expect_err("button field must refuse");
        match err {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-013"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }
    }

    /// Multi-select choice fields (both signals: /Ff bit 21 and /V-as-array)
    /// refuse with PDF-E-013.
    #[test]
    fn multi_select_choice_refused() {
        // Signal (a): /Ff bit 21 set.
        let pdf_a = make_form_pdf("/FT /Ch /T (Choices) /V () /Ff 2097152", DEFAULT_ACROFORM);
        let err = fill_route(
            &pdf_a,
            &FieldSelector::Name("Choices".into()),
            "x",
            false,
            false,
        )
        .expect_err("multi-select via bit 21 must refuse");
        assert!(matches!(err, FormFillError::Refused(_)));

        // Signal (b): current /V is an array (multi-selection state).
        let pdf_b = make_form_pdf("/FT /Ch /T (Choices) /V [(a) (b)]", DEFAULT_ACROFORM);
        let err = fill_route(
            &pdf_b,
            &FieldSelector::Name("Choices".into()),
            "x",
            false,
            false,
        )
        .expect_err("multi-select via /V array must refuse");
        match err {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-013"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }
    }

    /// A single-select choice field fills like a text field.
    #[test]
    fn single_select_choice_fills() {
        let pdf = make_form_pdf(
            "/FT /Ch /T (Color) /V (Red) /Opt [(Red) (Green) (Blue)]",
            DEFAULT_ACROFORM,
        );
        let result = fill_route(
            &pdf,
            &FieldSelector::Name("Color".into()),
            "Green",
            false,
            false,
        )
        .expect("single-select fill must succeed");
        let out = result.output.unwrap();
        let dict = field_dict_of(&out, 5);
        match dict.get("V") {
            Some(PdfObject::String(s)) => assert_eq!(std::str::from_utf8(s).unwrap(), "Green"),
            other => panic!("expected /V string, got {:?}", other),
        }
        // /Opt must survive the replace untouched.
        assert!(dict.contains_key("Opt"), "/Opt preserved");
    }

    /// Dry run: accepted, no bytes written, no PDF-W-008 (nothing written).
    #[test]
    fn dry_run_writes_nothing() {
        let pdf = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        let result = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "x",
            true,
            false,
        )
        .expect("dry run must succeed");
        assert!(result.accepted);
        assert!(result.output.is_none(), "dry run writes no bytes");
        assert_eq!(result.output_size, result.original_size);
        assert!(!has_code(&result.diagnostics, "PDF-W-008"));
    }

    /// Encrypted document: refusal PDF-E-011 at the route level.
    #[test]
    fn encrypted_refused() {
        let pdf = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        // Splice /Encrypt into the trailer dict (same trick as the redact
        // route's encrypted fixture).
        let trailer_at = pdf
            .windows(b" /Root 1 0 R".len())
            .position(|w| w == b" /Root 1 0 R")
            .expect("trailer /Root present");
        let mut encrypted = pdf[..trailer_at].to_vec();
        encrypted.extend_from_slice(b" /Encrypt << /Filter /Standard >>");
        encrypted.extend_from_slice(&pdf[trailer_at..]);

        let err = fill_route(
            &encrypted,
            &FieldSelector::Name("FullName".into()),
            "x",
            false,
            false,
        )
        .expect_err("encrypted document must refuse");
        match err {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-011"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }
    }

    /// Signed document: PDF-E-007 without force; with force the fill proceeds
    /// and records GP-S-002 transparency.
    #[test]
    fn signed_refusal_and_force() {
        let mut pdf = make_form_pdf(DEFAULT_FIELD, DEFAULT_ACROFORM);
        // Inject a signature marker object before startxref (offsets before
        // the injection point stay valid; detect_signatures is a byte scan).
        let inject_at = pdf.len() - b"startxref".len();
        pdf.splice(
            inject_at..inject_at,
            b"\n7 0 obj\n<< /Filter /Adobe.PPKMS /V 8 0 R >>\nendobj\n"
                .iter()
                .copied(),
        );

        let refused = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "x",
            false,
            false,
        )
        .expect_err("signed document must refuse without force");
        match refused {
            FormFillError::Refused(diags) => {
                assert!(has_code(&diags, "PDF-E-007"), "{:?}", diags)
            }
            other => panic!("expected Refused, got {:?}", other),
        }

        let forced = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "forced",
            false,
            true,
        )
        .expect("force must proceed");
        assert!(has_code(&forced.diagnostics, "GP-S-002"));
        assert!(forced.signature_count >= 1);
        let out = forced.output.unwrap();
        assert!(out.starts_with(&pdf[..]));
        let dict = field_dict_of(&out, 5);
        match dict.get("V") {
            Some(PdfObject::String(s)) => assert_eq!(std::str::from_utf8(s).unwrap(), "forced"),
            other => panic!("expected /V string, got {:?}", other),
        }
    }

    /// XFA forms: the fill proceeds at the AcroForm level but the PDF-W-004
    /// warning propagates into the result (never vanishes).
    #[test]
    fn xfa_warning_propagates() {
        let pdf = make_form_pdf(DEFAULT_FIELD, "/Fields [5 0 R] /XFA /xfa");
        let result = fill_route(
            &pdf,
            &FieldSelector::Name("FullName".into()),
            "x",
            false,
            false,
        )
        .expect("AcroForm-level fill proceeds despite XFA");
        assert!(has_code(&result.diagnostics, "PDF-W-004"));
        assert!(has_code(&result.diagnostics, "PDF-W-008"));
    }
}
