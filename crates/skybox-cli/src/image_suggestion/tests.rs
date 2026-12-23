use super::*;
use crate::images::BaseProfile;
use std::os::unix::fs::PermissionsExt;

#[test]
fn proposed_containerfile_validation_checks_base_profile_resolution() {
    let temp = tempfile::tempdir().unwrap();
    let images = temp.path().join("installed-images");
    let base_dir = images.join("bases/arch-1");
    fs::create_dir_all(&base_dir).unwrap();
    fs::write(base_dir.join("Containerfile"), "FROM scratch\n").unwrap();

    assert_eq!(
        validate_containerfile_proposal("FROM scratch\n", &images).unwrap(),
        None
    );
    assert_eq!(
        validate_containerfile_proposal(
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
            &images
        )
        .unwrap(),
        Some(BaseProfile::Arch1)
    );
    assert!(validate_containerfile_proposal("  \n", &images)
        .unwrap_err()
        .contains("must not be empty"));
    assert!(validate_containerfile_proposal("# skybox-base: nope\nFROM x\n", &images)
        .unwrap_err()
        .contains("unknown base profile"));
    fs::remove_file(base_dir.join("Containerfile")).unwrap();
    assert!(validate_containerfile_proposal(
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        &images
    )
    .unwrap_err()
    .contains("base profile `arch-1`"));
}

#[test]
fn user_containerfile_replacement_is_atomic_and_refuses_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Containerfile");
    fs::write(&path, "FROM scratch\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    replace_user_containerfile(&path, "FROM scratch\nRUN true\n").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "FROM scratch\nRUN true\n"
    );
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);

    let target = temp.path().join("target");
    fs::write(&target, "FROM scratch\n").unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let error = replace_user_containerfile(&link, "FROM scratch\n").unwrap_err();
    assert!(error.contains("symlink"), "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "FROM scratch\n");
}

#[test]
fn materializing_a_user_image_creates_only_a_new_directory() {
    let temp = tempfile::tempdir().unwrap();
    let images_dir = temp.path().join("config/skybox/images");
    fs::create_dir_all(images_dir.join("existing")).unwrap();
    let config = Config::default();
    assert!(validate_new_user_image_name(&config, &images_dir, "default")
        .unwrap_err()
        .contains("reserved"));
    assert!(validate_new_user_image_name(&config, &images_dir, "existing")
        .unwrap_err()
        .contains("already exists"));
    assert!(validate_new_user_image_name(&config, &images_dir, "Bad")
        .unwrap_err()
        .contains("invalid image name"));
    validate_new_user_image_name(&config, &images_dir, "rust-custom").unwrap();

    let path = materialize_user_image(&images_dir, "rust-custom", "FROM scratch\n").unwrap();
    assert_eq!(path, images_dir.join("rust-custom/Containerfile"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "FROM scratch\n");
    assert!(fs::metadata(images_dir.join("rust-custom"))
        .unwrap()
        .is_dir());
    assert!(materialize_user_image(&images_dir, "rust-custom", "FROM scratch\n")
        .unwrap_err()
        .contains("already exists"));
}
