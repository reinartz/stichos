// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-odf: ODF (.odt, .ods, .odp) readers for stichos.
//!
//! Provides:
//! - ODF package parsing via `parse_odf()` (ZIP archive with manifest)
//! - ODF manifest parsing via `parse_manifest()` (META-INF/manifest.xml)
//! - Encryption detection via `detect_encryption()` (flag only, no decryption)
//! - ODF census (feature counting) via `census` module
//! - RelaxNG validation gate via `rng_validate` module
//! - `office:annotation` (comment) feature nodes for odt/ods/odp via `comments` (W6.3)
//! - Shared `styles.xml` parsing and style resolution via `styles` (W6.3)
//! - ODF core document properties (meta.xml read/write) via `core_props` (audit B1/C2)
//!
//! Diagnostic codes:
//! - ODF-E-001: ODF package error
//! - ODF-E-002: Manifest parse error
//! - ODF-E-003: Encryption detected
//! - ODF-E-010: ODF IR serialization error
//! - ODF-E-020: patch op not supported for the target ODF format (INV-2 honest rejection)
//! - ODF-E-021: patch element target not resolvable in content.xml
//! - ODF-E-022: patch op operand not applicable to the target format/element
//! - ODF-E-023: patch batch conflict (overlapping mutation targets)
//! - ODF-E-024: dangling ODF manifest entry (create self-gate, A3)
//! - ODF-E-025: orphan ODF part (create self-gate, A3)
//! - ODF-E-026: ODF part not well-formed XML (create self-gate, A3)
//! - ODF-E-027: ODF mimetype invalid (create self-gate, A3)

pub mod census;
pub mod comment_writer;
pub mod comments;
pub mod core_props;
pub mod create;
pub mod formula;
pub mod lossless_suite;
pub mod manifest;
pub mod odf;
pub mod odp;
pub mod ods;
pub mod odt;
pub mod patch;
pub mod patch_executor;
pub mod revision_executor;
pub mod revision_reader;
pub mod revision_writer;
pub mod rng_validate;
pub mod styles;
pub mod validate;
pub mod writer;
pub mod xml;
