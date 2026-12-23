use crate::session;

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
fn image_descriptor_round_trips_local_chain_standalone_and_prebuilt() {
    for descriptor in [local_descriptor(true), local_descriptor(false)] {
        let text = session::format_image_descriptor(&descriptor);
        assert_eq!(session::parse_image_descriptor(&text), Ok(descriptor.clone()));
        let value = session::image_descriptor_to_json(&descriptor);
        assert_eq!(value["version"], 1);
        assert_eq!(value["kind"], "containerfile");
        assert_eq!(value["containerfiles"].as_array().unwrap().len(), descriptor.containerfiles.len());
    }

    let prebuilt = session::ImageDescriptor {
        name: "node".to_owned(),
        reference: "docker.io/library/node:24".to_owned(),
        kind: session::ImageKind::Prebuilt,
        context: None,
        containerfiles: Vec::new(),
        digest: DIGEST.to_owned(),
        suggestion_path: None,
    };
    let value = session::image_descriptor_to_json(&prebuilt);
    assert_eq!(value["kind"], "prebuilt");
    assert!(value["context"].is_null());
    assert_eq!(value["containerfiles"], serde_json::json!([]));
    assert!(value["suggestion_path"].is_null());
    assert_eq!(
        session::parse_image_descriptor(&session::format_image_descriptor(&prebuilt)),
        Ok(prebuilt)
    );
}

#[test]
fn image_descriptor_rejects_missing_unknown_and_oversized_fields() {
    let base = session::image_descriptor_to_json(&local_descriptor(true));

    let mut missing = base.clone();
    missing.as_object_mut().unwrap().remove("digest");
    let error = session::parse_image_descriptor(&missing.to_string()).unwrap_err();
    assert!(error.contains("digest") || error.contains("missing"), "{error}");

    let mut unknown = base.clone();
    unknown["extra"] = serde_json::json!(1);
    let error = session::parse_image_descriptor(&unknown.to_string()).unwrap_err();
    assert!(error.contains("unknown field `extra`"), "{error}");

    let mut version = base.clone();
    version["version"] = serde_json::json!(2);
    assert!(session::parse_image_descriptor(&version.to_string())
        .unwrap_err()
        .contains("version"));

    let mut kind = base.clone();
    kind["kind"] = serde_json::json!("vm");
    assert!(session::parse_image_descriptor(&kind.to_string())
        .unwrap_err()
        .contains("unknown image kind"));

    let mut digest = base.clone();
    digest["digest"] = serde_json::json!("abc");
    assert!(session::parse_image_descriptor(&digest.to_string())
        .unwrap_err()
        .contains("digest"));

    let mut oversized = base.clone();
    oversized["containerfiles"][1]["content"] =
        serde_json::json!("x".repeat(session::MAX_CONTAINERFILE_BYTES + 1));
    let error = session::parse_image_descriptor(&oversized.to_string()).unwrap_err();
    assert!(error.contains("exceeds"), "{error}");

    let mut bad_editable = base.clone();
    bad_editable["containerfiles"][0]["editable"] = serde_json::json!(true);
    assert!(session::parse_image_descriptor(&bad_editable.to_string())
        .unwrap_err()
        .contains("editable"));

    let mut prebuilt = base;
    prebuilt["kind"] = serde_json::json!("prebuilt");
    prebuilt["context"] = serde_json::Value::Null;
    assert!(session::parse_image_descriptor(&prebuilt.to_string()).is_err());
}

#[test]
fn image_descriptor_rejects_oversized_serialized_payload() {
    let descriptor = local_descriptor(true);
    let text = session::format_image_descriptor(&descriptor);
    let oversized = format!("{}{}", " ".repeat(session::MAX_IMAGE_DESCRIPTOR_BYTES), text);
    let error = session::parse_image_descriptor(&oversized).unwrap_err();
    assert!(error.contains("exceeds"), "{error}");
}
