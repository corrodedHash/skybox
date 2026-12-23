use crate::session;
use crate::INSTRUCTIONS;

const DIGEST: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn local_descriptor(with_base: bool) -> session::ImageDescriptor {
    let mut containerfiles = Vec::new();
    if with_base {
        containerfiles.push(session::ImageContainerfile {
            role: session::ContainerfileRole::Base,
            profile: Some("arch-1".to_owned()),
            path: "/images/bases/arch-1/Containerfile".to_owned(),
            content: Some("FROM scratch\n".to_owned()),
            editable: false,
        });
    }
    containerfiles.push(session::ImageContainerfile {
        role: session::ContainerfileRole::Image,
        profile: None,
        path: "/images/rust/Containerfile".to_owned(),
        content: Some("# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n".to_owned()),
        editable: true,
    });
    session::ImageDescriptor {
        name: "rust".to_owned(),
        reference: "localhost/skybox/rust:1.2.3".to_owned(),
        kind: session::ImageKind::Containerfile,
        context: Some("/images/rust".to_owned()),
        containerfiles,
        digest: DIGEST.to_owned(),
        suggestion_path: Some("/data/suggestions/containerfile.json".to_owned()),
    }
}

#[test]
fn suggestions_round_trip_from_descriptor_and_reject_invalid_input() {
    let descriptor = local_descriptor(true);
    let suggestion = session::containerfile_suggestion_from_descriptor(
        &descriptor,
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN true\n",
        "add valid layer",
    )
    .unwrap();
    assert_eq!(suggestion.target.source.as_deref(), Some("/images/rust/Containerfile"));
    let text = session::format_containerfile_suggestion(&suggestion);
    assert_eq!(
        session::parse_containerfile_suggestion(&text),
        Ok(suggestion.clone())
    );
    let value = session::containerfile_suggestion_to_json(&suggestion);
    assert_eq!(value["version"], 1);
    assert_eq!(value["target"]["kind"], "containerfile");

    let prebuilt_descriptor = session::ImageDescriptor {
        name: "node".to_owned(),
        reference: "docker.io/library/node:24".to_owned(),
        kind: session::ImageKind::Prebuilt,
        context: None,
        containerfiles: Vec::new(),
        digest: DIGEST.to_owned(),
        suggestion_path: None,
    };
    let prebuilt = session::containerfile_suggestion_from_descriptor(
        &prebuilt_descriptor,
        "FROM node:24\n",
        "pin extra tool",
    )
    .unwrap();
    assert_eq!(prebuilt.target.source, None);
    assert!(prebuilt.target.kind == session::ImageKind::Prebuilt);

    let mut invalid = session::containerfile_suggestion_to_json(&suggestion);
    invalid["version"] = serde_json::json!(2);
    assert!(session::parse_containerfile_suggestion(&invalid.to_string())
        .unwrap_err()
        .contains("version"));

    let mut unknown = session::containerfile_suggestion_to_json(&suggestion);
    unknown["extra"] = serde_json::json!(true);
    assert!(session::parse_containerfile_suggestion(&unknown.to_string())
        .unwrap_err()
        .contains("unknown field"));

    let mut missing = session::containerfile_suggestion_to_json(&suggestion);
    missing.as_object_mut().unwrap().remove("summary");
    assert!(session::parse_containerfile_suggestion(&missing.to_string()).is_err());

    for bad in ["", "  \n\t"] {
        let mut value = session::containerfile_suggestion_to_json(&suggestion);
        value["containerfile"] = serde_json::json!(bad);
        let error = session::parse_containerfile_suggestion(&value.to_string()).unwrap_err();
        assert!(error.contains("must not be empty"), "{error}");
    }

    let mut oversized = session::containerfile_suggestion_to_json(&suggestion);
    oversized["containerfile"] =
        serde_json::json!("x".repeat(session::MAX_CONTAINERFILE_BYTES + 1));
    assert!(session::parse_containerfile_suggestion(&oversized.to_string())
        .unwrap_err()
        .contains("exceeds"));

    let mut summary = session::containerfile_suggestion_to_json(&suggestion);
    summary["summary"] = serde_json::json!("x".repeat(session::MAX_SUMMARY_BYTES + 1));
    assert!(session::parse_containerfile_suggestion(&summary.to_string())
        .unwrap_err()
        .contains("exceeds"));

    let mut bad_digest = session::containerfile_suggestion_to_json(&suggestion);
    bad_digest["digest"] = serde_json::json!("not-a-digest");
    assert!(session::parse_containerfile_suggestion(&bad_digest.to_string())
        .unwrap_err()
        .contains("digest"));

    let mut prebuilt_target = session::containerfile_suggestion_to_json(&prebuilt);
    prebuilt_target["target"]["source"] = serde_json::json!("/images/node/Containerfile");
    assert!(session::parse_containerfile_suggestion(&prebuilt_target.to_string())
        .unwrap_err()
        .contains("null `source`"));

    let mut local_target = session::containerfile_suggestion_to_json(&suggestion);
    local_target["target"]["source"] = serde_json::Value::Null;
    assert!(session::parse_containerfile_suggestion(&local_target.to_string())
        .unwrap_err()
        .contains("`source`"));

    assert!(session::parse_containerfile_suggestion("not json").is_err());
}

#[test]
fn suggest_containerfile_tool_schema_is_closed_and_local() {
    let tool = session::suggest_containerfile_tool_json();
    assert_eq!(tool["name"], session::SUGGEST_CONTAINERFILE_TOOL);
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(tool["inputSchema"]["required"], serde_json::json!(["containerfile", "summary"]));
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    assert!(tool["description"].as_str().unwrap().contains("human"));
    assert!(INSTRUCTIONS.contains("skybox://containerfile"));
    assert!(INSTRUCTIONS.contains("suggest_containerfile"));
}
