use super::*;
use crate::image::ImageSource;
use crate::tests::FakeClient;
use crate::{handle_request_with_image, BridgeClient, ExportSource};
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn empty_exports() -> ExportSource {
    ExportSource::from_descriptor(r#"{"exports":[]}"#)
}


fn call_suggest(
    client: &dyn BridgeClient,
    image: &ImageSource,
    arguments: Value,
) -> Value {
    handle_request_with_image(
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {"name": session::SUGGEST_CONTAINERFILE_TOOL, "arguments": arguments},
        }),
        client,
        &empty_exports(),
        image,
    )
    .unwrap()
}



#[test]
fn suggest_containerfile_writes_a_pending_suggestion_without_a_bridge() {
    let temp = tempfile::tempdir().unwrap();
    let suggestions_dir = temp.path().join("suggestions");
    fs::create_dir_all(&suggestions_dir).unwrap();
    let path = suggestions_dir.join(session::SUGGESTION_FILE_NAME);
    let descriptor = crate::image::sample_image_descriptor(Some(&path), session::ImageKind::Containerfile);
    let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
    let client = FakeClient::err("suggest_containerfile must not call the bridge");

    let proposed = "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN true\n";
    let response = call_suggest(
        &client,
        &image,
        json!({"containerfile": proposed, "summary": "add a build step"}),
    );
    assert_eq!(response["result"]["isError"], false, "{response}");
    let payload: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(payload["status"], "pending_human_approval");
    assert!(
        payload["message"]
            .as_str()
            .unwrap()
            .contains("skybox image approve"),
        "{payload}"
    );
    assert_eq!(payload["target"]["name"], "rust");
    assert_eq!(payload["summary"], "add a build step");
    assert!(client.seen().is_none());

    let text = fs::read_to_string(&path).unwrap();
    let stored = session::parse_containerfile_suggestion(&text).unwrap();
    assert_eq!(stored.target.name, "rust");
    assert_eq!(
        stored.target.reference,
        "localhost/skybox/rust:1.2.3"
    );
    assert_eq!(stored.target.kind, session::ImageKind::Containerfile);
    assert_eq!(
        stored.target.source.as_deref(),
        Some("/config/skybox/images/rust/Containerfile")
    );
    assert_eq!(stored.digest, descriptor.digest);
    assert_eq!(stored.summary, "add a build step");
    assert_eq!(stored.containerfile, proposed);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn suggest_containerfile_rejects_invalid_input_and_keeps_prior_suggestion() {
    let temp = tempfile::tempdir().unwrap();
    let suggestions_dir = temp.path().join("suggestions");
    fs::create_dir_all(&suggestions_dir).unwrap();
    let path = suggestions_dir.join(session::SUGGESTION_FILE_NAME);
    let descriptor = crate::image::sample_image_descriptor(Some(&path), session::ImageKind::Containerfile);
    let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
    let client = FakeClient::err("unused");

    let first = call_suggest(
        &client,
        &image,
        json!({"containerfile": "FROM scratch\n", "summary": "first"}),
    );
    assert_eq!(first["result"]["isError"], false);
    let before = fs::read_to_string(&path).unwrap();

    let cases = [
        json!({"containerfile": "", "summary": "empty"}),
        json!({"containerfile": "  \n", "summary": "blank"}),
        json!({"containerfile": "FROM scratch\n", "summary": ""}),
        json!({"containerfile": "FROM scratch\n", "summary": "x".repeat(session::MAX_SUMMARY_BYTES + 1)}),
        json!({"containerfile": "x".repeat(session::MAX_CONTAINERFILE_BYTES + 1), "summary": "big"}),
        json!({"containerfile": "FROM scratch\n"}),
        json!({"summary": "missing file"}),
        json!({"containerfile": "FROM scratch\n", "summary": "ok", "extra": true}),
    ];
    for arguments in cases {
        let response = call_suggest(&client, &image, arguments);
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "invalid input must leave the prior suggestion intact"
        );
    }
    assert!(client.seen().is_none());
}

#[test]
fn suggest_containerfile_requires_a_known_session_and_safe_path() {
    let temp = tempfile::tempdir().unwrap();
    let client = FakeClient::err("unused");

    let no_session =
        crate::image::sample_image_descriptor(None, session::ImageKind::Containerfile);
    let image = ImageSource::from_descriptor(session::format_image_descriptor(&no_session));
    let response = call_suggest(
        &client,
        &image,
        json!({"containerfile": "FROM scratch\n", "summary": "no session"}),
    );
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no known skybox session"),
        "{response}"
    );

    // Symlinked suggestion directory is refused.
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let link = temp.path().join("suggestions");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let path = link.join(session::SUGGESTION_FILE_NAME);
    let descriptor = crate::image::sample_image_descriptor(Some(&path), session::ImageKind::Containerfile);
    let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
    let response = call_suggest(
        &client,
        &image,
        json!({"containerfile": "FROM scratch\n", "summary": "escape"}),
    );
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("symlink"),
        "{response}"
    );
    assert!(!elsewhere.join(session::SUGGESTION_FILE_NAME).exists());

    // A missing/invalid launcher descriptor is a tool error, not a write.
    let missing = call_suggest(
        &client,
        &ImageSource::from_descriptor(""),
        json!({"containerfile": "FROM scratch\n", "summary": "x"}),
    );
    assert_eq!(missing["result"]["isError"], true);
    assert!(missing["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains(session::IMAGE_ENV));
}
