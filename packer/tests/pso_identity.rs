//! Offline archive identity fixtures. No engine checkout or Metal device needed.
use serde_json::json;
use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

// JSON numbers here are supplied by the driver's compact encoder. Re-parsing
// them as f64 would lose either the exact spelling or the large integer.
const REQUEST: &str = r#"{
    "libraries":"fixture", "toolchain":"tool", "os_min":"26.6", "platform":"macos",
    "archs":["applegpu_g16s","applegpu_g14s"],
    "configuration":{
        "pipeline_descriptors":{"render_pipeline_descriptors":[{"vertex":"v"}]},
        "libraries":[{"path":"/one/tool.metallib","label":"shade雪🚀"}],
        "extras":[-0.0,1e-09,36893488147419103232]
    },
    "template":[{"pixel_format":"Unspecialized"}]
}"#;

fn identity(request: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .arg("pso-identity")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn archive_key_preserves_python_identity_after_relocation_and_template_compression() {
    // These two values come from the pinned archive_key function with the
    // attachment expanded in place and the original library path.
    let expected = json!({
        "applegpu_g16s":"777148121a7d3211ce726b8db097e6481e4699f136d44f0041f3cfd24d4593e4",
        "applegpu_g14s":"ea91a927e1bf8a28eb5f8a60816fe690c0bb11d733e4aefeec245db7d302a3eb"
    });
    let expanded = REQUEST
        .replace("/one/tool.metallib", "/moved/other.metallib")
        .replace(
            r#""template":[{"pixel_format":"Unspecialized"}]"#,
            r#""template":null"#,
        )
        .replace(
            r#""vertex":"v""#,
            r#""color_attachments":[{"pixel_format":"Unspecialized"}],"vertex":"v""#,
        );
    for request in [REQUEST, &expanded] {
        let out = identity(request);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
            expected
        );
    }
}

#[test]
fn invalid_archive_input_cannot_emit_partial_keys() {
    for request in [
        REQUEST.replace(r#""vertex":"v""#, r#""vertex":"v","color_attachments":[]"#),
        REQUEST.replace(r#""label""#, r#""missing""#),
        REQUEST.replace("1e-09", "NaN"),
    ] {
        let out = identity(&request);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
}
