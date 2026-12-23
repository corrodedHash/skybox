use super::*;
use crate::images::plan_image;
use crate::paths::Paths;
use skybox_types::session::format_image_descriptor;

#[test]
fn image_descriptor_covers_builtin_chain_user_standalone_and_prebuilt() {
    let temp = tempfile::tempdir().unwrap();
    let images = temp.path().join("installed-images");
    let base_dir = images.join("bases/arch-1");
    let default_dir = images.join("default");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(&default_dir).unwrap();
    let base_text = "FROM scratch\n";
    let default_text = "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN true\n";
    fs::write(base_dir.join("Containerfile"), base_text).unwrap();
    fs::write(default_dir.join("Containerfile"), default_text).unwrap();

    let suggestion = temp.path().join("data/suggestions/containerfile.json");
    let config = Config::default();
    let plan = plan_image(&config, "default", &images, "1.0.0").unwrap();
    let descriptor = describe_image(&config, "default", &plan, Some(&suggestion)).unwrap();
    assert_eq!(descriptor.kind, ImageKind::Builtin);
    assert_eq!(descriptor.name, "default");
    assert_eq!(descriptor.reference, "localhost/skybox/default:1.0.0");
    assert_eq!(
        descriptor.context.as_deref(),
        Some(default_dir.to_str().unwrap())
    );
    assert_eq!(descriptor.containerfiles.len(), 2);
    assert_eq!(descriptor.containerfiles[0].role, ContainerfileRole::Base);
    assert_eq!(descriptor.containerfiles[0].profile.as_deref(), Some("arch-1"));
    assert_eq!(descriptor.containerfiles[0].content.as_deref(), Some(base_text));
    assert!(!descriptor.containerfiles[0].editable);
    assert_eq!(descriptor.containerfiles[1].role, ContainerfileRole::Image);
    assert_eq!(descriptor.containerfiles[1].content.as_deref(), Some(default_text));
    assert!(descriptor.containerfiles[1].editable);
    assert_eq!(
        descriptor.editable_path(),
        Some(default_dir.join("Containerfile").to_str().unwrap())
    );
    assert_eq!(descriptor.digest, sha256_hex(default_text.as_bytes()));
    assert_eq!(
        descriptor.suggestion_path.as_deref(),
        Some(suggestion.to_str().unwrap())
    );

    let standalone_context = temp.path().join("user/rust");
    fs::create_dir_all(&standalone_context).unwrap();
    let standalone_file = standalone_context.join("Containerfile");
    fs::write(&standalone_file, "FROM scratch\nRUN true\n").unwrap();
    let text = format!(
        r#"{{"images":{{"rust":{{"containerfile":"{}","context":"{}"}},"node":"docker.io/library/node:24"}}}}"#,
        standalone_file.display(),
        standalone_context.display()
    );
    let config = Config::parse(&text).unwrap();
    let plan = plan_image(&config, "rust", &images, "1.0.0").unwrap();
    let descriptor = describe_image(&config, "rust", &plan, None).unwrap();
    assert_eq!(descriptor.kind, ImageKind::Containerfile);
    assert_eq!(descriptor.containerfiles.len(), 1);
    assert_eq!(descriptor.containerfiles[0].role, ContainerfileRole::Image);
    assert!(descriptor.containerfiles[0].editable);
    assert_eq!(
        descriptor.containerfiles[0].content.as_deref(),
        Some("FROM scratch\nRUN true\n")
    );
    assert_eq!(
        descriptor.context.as_deref(),
        Some(standalone_context.to_str().unwrap())
    );
    assert_eq!(descriptor.suggestion_path, None);

    // Discovered user image under $XDG_CONFIG_HOME/skybox/images.
    let discovered_temp = tempfile::tempdir().unwrap();
    let paths = Paths::from_lookup(
        |name| match name {
            "HOME" => Some(discovered_temp.path().join("home").into_os_string()),
            "XDG_CONFIG_HOME" => Some(discovered_temp.path().join("cfg").into_os_string()),
            _ => None,
        },
        1000,
        discovered_temp.path(),
        None,
    )
    .unwrap();
    let discovered_dir = paths.user_images_dir().join("go");
    fs::create_dir_all(&discovered_dir).unwrap();
    let discovered_text = "FROM scratch\nRUN go version\n";
    fs::write(discovered_dir.join("Containerfile"), discovered_text).unwrap();
    let discovered_config = Config::load(&paths).unwrap();
    let plan = plan_image(&discovered_config, "go", &images, "1.0.0").unwrap();
    let descriptor = describe_image(&discovered_config, "go", &plan, None).unwrap();
    assert_eq!(descriptor.kind, ImageKind::Containerfile);
    assert_eq!(descriptor.name, "go");
    assert_eq!(
        descriptor.context.as_deref(),
        Some(discovered_dir.to_str().unwrap())
    );
    assert_eq!(
        descriptor.containerfiles[0].content.as_deref(),
        Some(discovered_text)
    );

    let plan = plan_image(&config, "node", &images, "1.0.0").unwrap();
    let descriptor = describe_image(&config, "node", &plan, None).unwrap();
    assert_eq!(descriptor.kind, ImageKind::Prebuilt);
    assert_eq!(descriptor.reference, "docker.io/library/node:24");
    assert_eq!(descriptor.context, None);
    assert!(descriptor.containerfiles.is_empty());
    assert_eq!(descriptor.digest, sha256_hex(b"docker.io/library/node:24"));
    assert!(descriptor.editable_path().is_none());

    // Oversized content is omitted while the digest covers the full file.
    let oversized = format!("FROM scratch\n#{}", "x".repeat(MAX_CONTAINERFILE_BYTES));
    fs::write(&standalone_file, &oversized).unwrap();
    let plan = plan_image(&config, "rust", &images, "1.0.0").unwrap();
    let descriptor = describe_image(&config, "rust", &plan, None).unwrap();
    assert_eq!(descriptor.containerfiles[0].content, None);
    assert_eq!(descriptor.digest, sha256_hex(oversized.as_bytes()));
}

#[test]
fn inline_boundary_fits_descriptor_budget_even_with_maximum_json_escaping() {
    let temp = tempfile::tempdir().unwrap();
    let images = temp.path().join("installed-images");
    let base_dir = images.join("bases/arch-1");
    let default_dir = images.join("default");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(&default_dir).unwrap();

    // U+0001 is one UTF-8 byte and expands to six JSON bytes (`\u0001`).
    let prefix = "# skybox-base: arch-1\n";
    let base_text = "\u{1}".repeat(MAX_CONTAINERFILE_BYTES);
    let top_text = format!(
        "{prefix}{}",
        "\u{1}".repeat(MAX_CONTAINERFILE_BYTES - prefix.len())
    );
    assert_eq!(base_text.len(), MAX_CONTAINERFILE_BYTES);
    assert_eq!(top_text.len(), MAX_CONTAINERFILE_BYTES);
    fs::write(base_dir.join("Containerfile"), &base_text).unwrap();
    fs::write(default_dir.join("Containerfile"), &top_text).unwrap();

    let config = Config::default();
    let plan = plan_image(&config, "default", &images, "1.0.0").unwrap();
    let descriptor = describe_image(&config, "default", &plan, None).unwrap();
    assert_eq!(descriptor.containerfiles.len(), 2);
    assert_eq!(descriptor.containerfiles[0].content.as_deref(), Some(base_text.as_str()));
    assert_eq!(descriptor.containerfiles[1].content.as_deref(), Some(top_text.as_str()));
    let serialized = format_image_descriptor(&descriptor);
    assert!(
        serialized.len() <= MAX_IMAGE_DESCRIPTOR_BYTES,
        "serialized descriptor length {} exceeds budget {MAX_IMAGE_DESCRIPTOR_BYTES}",
        serialized.len()
    );
    // Safe below Linux's 128 KiB MAX_ARG_STRLEN for the `--env SKYBOX_IMAGE=...` argv string.
    assert!(serialized.len() + "SKYBOX_IMAGE=".len() < 128 * 1024);

    // One byte over the inline bound drops content but keeps the full-file digest.
    let too_large = format!("{top_text}x");
    fs::write(default_dir.join("Containerfile"), &too_large).unwrap();
    let descriptor = describe_image(&config, "default", &plan, None).unwrap();
    assert_eq!(descriptor.containerfiles[1].content, None);
    assert_eq!(descriptor.digest, sha256_hex(too_large.as_bytes()));
    assert!(format_image_descriptor(&descriptor).len() <= MAX_IMAGE_DESCRIPTOR_BYTES);
}
