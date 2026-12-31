// SPDX-License-Identifier: MIT OR Apache-2.0
//! `stichos validate` routing for ODF packages (audit §11.4 item 2).
//!
//! The CLI validate verb used to run the OOXML `opc_validate` validator on
//! every input, so ODF files (odt/ods/odp) reported bogus OOX-E-023/024/030
//! orphan-part "errors". These tests assert:
//! - validate on a valid ODF (corpus fixtures + a freshly created odt) is
//!   ok:true / exit 0 with NO OOX-E-* diagnostics;
//! - validate on a corrupted ODF (mimetype entry removed) still reports
//!   errors honestly — as ODF-* codes, never OOXML misreads.

use std::process::Command;

fn run_stichos(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_stichos"))
        .args(args)
        .output()
        .expect("failed to run stichos");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (output.status.code().unwrap_or(-1), stdout, stderr)
}

fn corpus_path(rel: &str) -> String {
    format!("{}/../../corpus/blobs/{}", env!("CARGO_MANIFEST_DIR"), rel)
}

/// Run `stichos validate <path> --json`; return (exit_code, parsed JSON).
fn validate_json(path: &str) -> (i32, serde_json::Value) {
    let (code, stdout, stderr) = run_stichos(&["validate", path, "--json"]);
    assert!(
        !stdout.trim().is_empty(),
        "validate produced no stdout (exit {}): {}",
        code,
        stderr
    );
    let data: serde_json::Value =
        serde_json::from_str(&stdout).expect("validate --json should produce valid JSON");
    (code, data)
}

/// Codes of all reported problems.
fn problem_codes(data: &serde_json::Value) -> Vec<String> {
    data["problems"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p["code"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Valid ODF corpus fixtures route to the ODF validator: exit 0, ok:true,
/// and — the regression itself — zero OOX-E-* diagnostics.
#[test]
fn test_validate_valid_odf_fixtures_are_clean() {
    for fixture in [
        "cjk-text-odt-001.odt",
        "cjk-text-ods-001.ods",
        "cjk-text-odp-001.odp",
    ] {
        let path = corpus_path(fixture);
        let (code, data) = validate_json(&path);
        let codes = problem_codes(&data);
        assert_eq!(
            code, 0,
            "validate {} should exit 0, got {}: {:?}",
            fixture, code, codes
        );
        assert_eq!(
            data["ok"].as_bool(),
            Some(true),
            "validate {} should be ok:true: {:?}",
            fixture,
            data
        );
        assert_eq!(
            data["error_count"].as_u64(),
            Some(0),
            "validate {} should report no errors: {:?}",
            fixture,
            data
        );
        assert!(
            !codes.iter().any(|c| c.starts_with("OOX-")),
            "validate {} must not emit OOXML diagnostics on ODF bytes: {:?}",
            fixture,
            codes
        );
    }
}

/// A freshly created odt (the `create` path, which self-gates with the same
/// ODF validator) validates clean through the CLI verb.
#[test]
fn test_validate_created_odt_is_clean() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (code, stdout, stderr) = run_stichos(&[
        "create",
        "--source-type",
        "markdown",
        "--format",
        "odt",
        "--source-content",
        "# Hello\n\nWorld",
        "--json",
    ]);
    assert_eq!(code, 0, "create should succeed: {}", stderr);
    let data: serde_json::Value = serde_json::from_str(&stdout).expect("create JSON");
    assert_eq!(data["status"].as_str(), Some("created"), "{:#?}", data);

    // Blobs are content-addressed under blobs/<prefix>/<hash>; copy the
    // single blob to a .odt path.
    let store_root = data["store_root"].as_str().expect("store_root");
    let blob = std::fs::read_dir(format!("{}/blobs", store_root))
        .expect("blobs dir")
        .flatten()
        .map(|e| e.path())
        .filter_map(|prefix_dir| {
            std::fs::read_dir(&prefix_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .find(|p| p.is_file())
        })
        .next()
        .expect("exactly one blob");
    let odt = dir.path().join("created.odt");
    std::fs::copy(&blob, &odt).expect("copy blob");

    let (code, data) = validate_json(odt.to_str().unwrap());
    let codes = problem_codes(&data);
    assert_eq!(code, 0, "validate created odt should exit 0: {:?}", codes);
    assert_eq!(data["ok"].as_bool(), Some(true), "{:#?}", data);
    assert!(
        !codes.iter().any(|c| c.starts_with("OOX-")),
        "no OOXML diagnostics on a created odt: {:?}",
        codes
    );
}

/// Corrupted ODF (mimetype entry stripped out of the zip) still reports
/// errors honestly — as ODF-* codes from the ODF validator, never as the
/// bogus OOXML orphan-part misread.
#[test]
fn test_validate_corrupted_odf_reports_honest_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = dir.path().join("corrupted.odt");

    // Rebuild the corpus odt without the `mimetype` entry.
    let src = std::fs::File::open(corpus_path("cjk-text-odt-001.odt")).expect("open corpus odt");
    let mut archive = zip::ZipArchive::new(src).expect("corpus odt is a zip");
    let file = std::fs::File::create(&bad).expect("create corrupted odt");
    let mut writer = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).expect("read entry");
        let name = entry.name().to_string();
        if name == "mimetype" {
            continue;
        }
        writer.start_file(name, opts).expect("start file");
        std::io::copy(&mut entry, &mut writer).expect("copy entry");
    }
    writer.finish().expect("finish zip");

    let (code, data) = validate_json(bad.to_str().unwrap());
    let codes = problem_codes(&data);
    assert_eq!(
        code, 1,
        "validate must exit non-zero on a corrupted odt: {:?}",
        codes
    );
    assert_eq!(data["ok"].as_bool(), Some(false), "{:#?}", data);
    assert!(
        data["error_count"].as_u64().unwrap_or(0) > 0,
        "the missing mimetype must be reported as an error: {:?}",
        data
    );
    assert!(
        codes.iter().any(|c| c.starts_with("ODF-")),
        "expected an ODF-* diagnostic for the missing mimetype: {:?}",
        codes
    );
    assert!(
        !codes.iter().any(|c| c.starts_with("OOX-")),
        "no OOXML diagnostics may leak into ODF validation: {:?}",
        codes
    );
}

/// Non-ODF inputs keep the existing path: a valid OOXML corpus docx still
/// validates clean (guards against routing regressions on the OOXML side).
#[test]
fn test_validate_docx_path_unchanged() {
    let path = corpus_path("cjk-text-docx-001.docx");
    let (code, data) = validate_json(&path);
    assert_eq!(
        code,
        0,
        "validate on a valid docx should still exit 0: {:?}",
        problem_codes(&data)
    );
    assert_eq!(data["ok"].as_bool(), Some(true), "{:#?}", data);
}
