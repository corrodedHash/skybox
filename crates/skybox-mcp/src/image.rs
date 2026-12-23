//! Read-only image definition descriptor resource (`skybox://containerfile`).

use serde_json::{json, Value};
use skybox_types::session::{self, ImageDescriptor};

use crate::RESOURCE_MIME;

pub const CONTAINERFILE_URI: &str = "skybox://containerfile";

pub fn containerfile_resource() -> Value {
    json!({
        "uri": CONTAINERFILE_URI,
        "name": "containerfile",
        "title": "Session image definition",
        "description": "Read-only snapshot of the effective sandbox image definition: image name, reference, kind, build context, ordered base-profile and top-level Containerfiles, snapshot digest, and optional session suggestion location. Prebuilt images have no local Containerfile.",
        "mimeType": RESOURCE_MIME,
    })
}

/// Read-only view of the session's effective image definition.
///
/// The launcher passes the descriptor through `SKYBOX_IMAGE`; the shim never
/// asks a bridge and never reads host image files.
pub struct ImageSource {
    descriptor: Option<String>,
}

impl ImageSource {
    pub fn from_env() -> Self {
        match std::env::var(session::IMAGE_ENV) {
            Ok(value) if !value.is_empty() => Self::from_descriptor(value),
            _ => Self { descriptor: None },
        }
    }

    pub fn from_descriptor(text: impl Into<String>) -> Self {
        Self {
            descriptor: Some(text.into()),
        }
    }

    pub(crate) fn descriptor(&self) -> Result<ImageDescriptor, String> {
        match self.descriptor.as_deref() {
            None | Some("") => Err(format!(
                "missing {} image descriptor from the launcher",
                session::IMAGE_ENV
            )),
            Some(text) => session::parse_image_descriptor(text)
                .map_err(|err| format!("invalid {} image descriptor: {err}", session::IMAGE_ENV)),
        }
    }

    pub(crate) fn payload(&self) -> Result<Value, String> {
        let descriptor = self.descriptor()?;
        Ok(session::image_descriptor_to_json(&descriptor))
    }
}

#[cfg(test)]
pub(crate) fn sample_image_descriptor(
    suggestion_path: Option<&std::path::Path>,
    kind: session::ImageKind,
) -> ImageDescriptor {
    let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned();
    match kind {
        session::ImageKind::Prebuilt => ImageDescriptor {
            name: "node".to_owned(),
            reference: "docker.io/library/node:24".to_owned(),
            kind,
            context: None,
            containerfiles: Vec::new(),
            digest,
            suggestion_path: suggestion_path.map(|path| path.display().to_string()),
        },
        _ => ImageDescriptor {
            name: "rust".to_owned(),
            reference: "localhost/skybox/rust:1.2.3".to_owned(),
            kind,
            context: Some("/config/skybox/images/rust".to_owned()),
            containerfiles: vec![
                session::ImageContainerfile {
                    role: session::ContainerfileRole::Base,
                    profile: Some("arch-1".to_owned()),
                    path: "/usr/share/skybox/images/bases/arch-1/Containerfile".to_owned(),
                    content: Some("FROM scratch\n".to_owned()),
                    editable: false,
                },
                session::ImageContainerfile {
                    role: session::ContainerfileRole::Image,
                    profile: None,
                    path: "/config/skybox/images/rust/Containerfile".to_owned(),
                    content: Some(
                        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n".to_owned(),
                    ),
                    editable: true,
                },
            ],
            digest,
            suggestion_path: suggestion_path.map(|path| path.display().to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::FakeClient;
    use crate::{handle_request_with_image, ExportSource};
    use serde_json::json;

    fn empty_exports() -> ExportSource {
        ExportSource::from_descriptor(r#"{"exports":[]}"#)
    }

    fn read_containerfile(client: &dyn crate::BridgeClient, image: &ImageSource) -> Value {
        handle_request_with_image(
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "resources/read",
                "params": {"uri": CONTAINERFILE_URI},
            }),
            client,
            &empty_exports(),
            image,
        )
        .unwrap()
    }

    #[test]
    fn containerfile_resource_reads_local_chain_and_prebuilt_without_a_bridge() {
        let client = FakeClient::err("resources/read must not call the bridge");
        let descriptor = sample_image_descriptor(None, session::ImageKind::Containerfile);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
        let response = read_containerfile(&client, &image);
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["contents"][0]["uri"], CONTAINERFILE_URI);
        assert_eq!(
            response["result"]["contents"][0]["mimeType"],
            RESOURCE_MIME
        );
        let payload: Value =
            serde_json::from_str(response["result"]["contents"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["name"], "rust");
        assert_eq!(payload["reference"], "localhost/skybox/rust:1.2.3");
        assert_eq!(payload["kind"], "containerfile");
        assert_eq!(payload["context"], "/config/skybox/images/rust");
        assert_eq!(payload["containerfiles"].as_array().unwrap().len(), 2);
        assert_eq!(payload["containerfiles"][0]["role"], "base");
        assert_eq!(payload["containerfiles"][0]["profile"], "arch-1");
        assert_eq!(payload["containerfiles"][1]["role"], "image");
        assert_eq!(payload["containerfiles"][1]["editable"], true);
        assert!(payload["suggestion_path"].is_null());
        assert!(client.seen().is_none());

        let prebuilt = sample_image_descriptor(None, session::ImageKind::Prebuilt);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&prebuilt));
        let response = read_containerfile(&client, &image);
        let payload: Value =
            serde_json::from_str(response["result"]["contents"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["kind"], "prebuilt");
        assert_eq!(payload["reference"], "docker.io/library/node:24");
        assert_eq!(payload["containerfiles"], json!([]));
        assert!(payload["context"].is_null());
        assert!(client.seen().is_none());
    }

    #[test]
    fn containerfile_resource_reports_missing_or_invalid_descriptor() {
        let client = FakeClient::err("must not call the bridge");
        let missing = read_containerfile(&client, &ImageSource::from_descriptor(""));
        assert_eq!(missing["error"]["code"], -32603);
        let message = missing["error"]["message"].as_str().unwrap();
        assert!(message.contains(session::IMAGE_ENV), "{message}");
        assert!(message.contains("missing"), "{message}");

        for bad in ["not json", "{}", r#"{"version":1}"#] {
            let invalid = read_containerfile(&client, &ImageSource::from_descriptor(bad));
            assert_eq!(invalid["error"]["code"], -32603, "{bad}");
            let message = invalid["error"]["message"].as_str().unwrap();
            assert!(message.contains(session::IMAGE_ENV), "{message}");
            assert!(message.contains("descriptor"), "{message}");
        }
        assert!(client.seen().is_none());
    }
}
