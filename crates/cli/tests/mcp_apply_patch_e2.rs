// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wave E2 (defect H2) e2e: MCP `apply_patch` over stdio.
//!
//! Acceptance bar from `docs/reverify-workplan-2026-12-27.md` §4 task E2:
//! "MCP test asserting a real change lands".  Drives the REAL stdio server
//! (`stichos serve --transport stdio`, newline-delimited JSON-RPC — the
//! `run_stdio` loop in crates/mcp/src/server.rs) and proves:
//!
//! 1. object-form ops APPLY (accepted=true, changed_parts non-empty, the
//!    marker lands in the output workbook's shared strings, source untouched);
//! 2. string-form ops (JSON-encoded op strings) apply identically;
//! 3. a number element in `ops` is a JSON-RPC-level refusal naming the index
//!    and the type — NOT a success-shaped response, no output written;
//! 4. an object-form op with a misspelled key flows through the shared Wave E1
//!    strict-parse site: accepted=false + a GP-E-012 diagnostic naming the
//!    key and the variant, no output written.
//!
//! Pre-H2, call 1 silently applied NOTHING (object entries vanished through
//! `filter_map(|v| v.as_str())`) while reporting accepted=true — the exact
//! INV-2 violation this test kills.  Call 2 was equally broken: surviving
//! strings were re-wrapped into an array of JSON strings that the op parser
//! rejected ("invalid type: string … expected internally tagged enum PatchOp").

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Resolve a corpus blob fixture path (same convention as p606_ctx06_compliance.rs).
fn corpus_blob(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../corpus/blobs")
        .join(name)
}

/// The spawned stdio MCP server: one request line in, one response line out.
struct McpStdio {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl McpStdio {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_stichos"))
            .args(["serve", "--transport", "stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn stichos serve --transport stdio");
        let stdout = child.stdout.take().expect("stdout pipe");
        Self {
            child,
            reader: BufReader::new(stdout),
        }
    }

    /// Send one JSON-RPC request; return the parsed response line.
    fn request(&mut self, value: serde_json::Value) -> serde_json::Value {
        let stdin = self.child.stdin.as_mut().expect("stdin pipe");
        writeln!(stdin, "{}", value).expect("write request to server stdin");
        stdin.flush().expect("flush server stdin");
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .expect("read response from server stdout");
        assert!(n > 0, "server closed stdout without responding");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| {
            panic!("server response is not valid JSON ({}): {}", e, line.trim())
        })
    }

    /// tools/call; returns the `result` object (isError/structuredContent live inside).
    fn call(&mut self, id: i64, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        let resp = self.request(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
            "id": id
        }));
        assert!(
            resp.get("error").is_none(),
            "tools/call {} returned a JSON-RPC error: {}",
            name,
            resp
        );
        resp.get("result").cloned().expect("tools/call result")
    }
}

impl Drop for McpStdio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Read one entry of a zip archive as UTF-8.
fn zip_entry(path: &Path, name: &str) -> String {
    let file = std::fs::File::open(path).unwrap_or_else(|e| {
        panic!("open output workbook {}: {}", path.display(), e);
    });
    let mut archive = zip::ZipArchive::new(file).expect("output is a valid zip");
    let mut entry = archive
        .by_name(name)
        .unwrap_or_else(|e| panic!("output workbook lacks entry {}: {}", name, e));
    let mut s = String::new();
    entry.read_to_string(&mut s).expect("read zip entry");
    s
}

#[test]
fn mcp_apply_patch_ops_dual_encoding_and_honest_refusals_e2e() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let src = dir.path().join("probe.xlsx");
    std::fs::copy(corpus_blob("shared-strings-xlsx-001.xlsx"), &src).expect("copy xlsx fixture");
    let src_before = std::fs::read(&src).expect("read fixture");
    let edited = dir.path().join("probe.edited.xlsx");

    let mut mcp = McpStdio::spawn();

    // Handshake: initialize (required params per server.rs handle_initialize).
    let init = mcp.request(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "clientInfo": { "name": "mcp_apply_patch_e2", "version": "1.0" }
        },
        "id": 1
    }));
    assert!(init.get("error").is_none(), "initialize failed: {}", init);
    assert_eq!(
        init["result"]["protocolVersion"], "2024-11-05",
        "unexpected protocolVersion: {}",
        init
    );

    // ---- Call 1: OBJECT-form ops — a real change must land (H2's kill shot).
    let marker1 = "E2_OBJECT_MARKER";
    let r = mcp.call(
        2,
        "apply_patch",
        serde_json::json!({
            "path": src,
            "ops": [{ "op": "set_cell_value", "cell": "A1", "value": marker1 }],
            "dry_run": false
        }),
    );
    assert_eq!(
        r["isError"], false,
        "object-form apply must not error: {}",
        r
    );
    let env = &r["structuredContent"];
    assert_eq!(env["accepted"], true, "object-form op must apply: {}", env);
    let changed = env["changed_parts"]
        .as_array()
        .expect("changed_parts array");
    assert!(
        !changed.is_empty(),
        "changed_parts must be non-empty when a real op applied: {}",
        env
    );
    assert_eq!(
        env["output_path"].as_str(),
        Some(edited.to_str().unwrap()),
        "output_path must name the written file: {}",
        env
    );
    assert!(edited.exists(), "output file must be written");
    let sst = zip_entry(&edited, "xl/sharedStrings.xml");
    assert!(
        sst.contains(marker1),
        "the applied value must land in the output workbook's shared strings:\n{}",
        sst
    );
    assert_eq!(
        std::fs::read(&src).expect("re-read source"),
        src_before,
        "the source file must be untouched"
    );

    // ---- Call 2: STRING-form ops (JSON-encoded op string) — same change, same result.
    let marker2 = "E2_STRING_MARKER";
    let r = mcp.call(
        3,
        "apply_patch",
        serde_json::json!({
            "path": src,
            "ops": [r#"{"op": "set_cell_value", "cell": "A1", "value": "E2_STRING_MARKER"}"#],
            "dry_run": false
        }),
    );
    assert_eq!(
        r["isError"], false,
        "string-form apply must not error: {}",
        r
    );
    let env = &r["structuredContent"];
    assert_eq!(env["accepted"], true, "string-form op must apply: {}", env);
    assert!(
        !env["changed_parts"]
            .as_array()
            .expect("changed_parts array")
            .is_empty(),
        "string-form apply must report changed parts: {}",
        env
    );
    let sst = zip_entry(&edited, "xl/sharedStrings.xml");
    assert!(
        sst.contains(marker2),
        "string-form value must land in the output workbook:\n{}",
        sst
    );
    assert!(
        !sst.contains(marker1),
        "call 2 re-applied from the untouched source — call 1's marker must not be present:\n{}",
        sst
    );
    assert_eq!(
        std::fs::read(&src).expect("re-read source"),
        src_before,
        "the source file must be untouched"
    );

    // ---- Call 3: a NUMBER element — JSON-RPC-level refusal naming index + type.
    std::fs::remove_file(&edited).expect("remove output before call 3");
    let r = mcp.call(
        4,
        "apply_patch",
        serde_json::json!({
            "path": src,
            "ops": [{ "op": "set_cell_value", "cell": "A1", "value": "x" }, 42],
            "dry_run": false
        }),
    );
    assert_eq!(
        r["isError"], true,
        "a junk ops entry must be an honest refusal, not a success-shaped response: {}",
        r
    );
    let text = r["content"][0]["text"].as_str().expect("error text");
    assert!(
        text.contains("ops[1]"),
        "error must name the index: {}",
        text
    );
    assert!(
        text.contains("number"),
        "error must name the JSON type: {}",
        text
    );
    assert!(
        r["structuredContent"].is_null(),
        "no structured envelope on a refusal: {}",
        r
    );
    assert!(
        !edited.exists(),
        "a refused batch must write no output file"
    );

    // ---- Call 4: misspelled key — Wave E1 GP-E-012 flows through the MCP boundary.
    let r = mcp.call(
        5,
        "apply_patch",
        serde_json::json!({
            "path": src,
            "ops": [{ "op": "set_cell_value", "cell": "A1", "vale": "x" }],
            "dry_run": false
        }),
    );
    assert_eq!(
        r["isError"], false,
        "GP-E-012 is an envelope refusal (Ok + success:false), not a transport error: {}",
        r
    );
    let env = &r["structuredContent"];
    assert_eq!(env["accepted"], false, "unknown key must refuse: {}", env);
    assert_eq!(env["success"], false, "unknown key must refuse: {}", env);
    assert!(
        env["output_path"].is_null(),
        "a refused batch must report no output: {}",
        env
    );
    let diags = env["diagnostics"].as_array().expect("diagnostics array");
    let gp = diags.iter().find(|d| d["code"] == "GP-E-012");
    let gp = gp.unwrap_or_else(|| {
        panic!(
            "expected a GP-E-012 diagnostic, got: {}",
            env["diagnostics"]
        )
    });
    let msg = gp["message"].as_str().expect("diagnostic message");
    assert!(
        msg.contains("vale"),
        "diagnostic must name the key: {}",
        msg
    );
    assert!(
        msg.contains("set_cell_value"),
        "diagnostic must name the variant: {}",
        msg
    );
    assert!(
        !edited.exists(),
        "a GP-E-012 refusal must write no output file"
    );

    // Source untouched across ALL calls (applies, refusals, and the envelope path).
    assert_eq!(
        std::fs::read(&src).expect("re-read source"),
        src_before,
        "the source file must be untouched by every call"
    );
}
