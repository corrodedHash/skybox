use super::*;

#[test]
fn exports_descriptor_round_trips_and_validates() {
    let entries = vec![ExportEntry {
        name: "project".to_owned(),
        path: "/work/project".to_owned(),
        source: "/work/project".to_owned(),
    }];
    let descriptor = exports_descriptor(&entries).to_string();
    assert_eq!(parse_exports_descriptor(&descriptor), Ok(entries));

    assert!(parse_exports_descriptor("[]").is_err());
    assert!(parse_exports_descriptor(r#"{"exports":{}}"#).is_err());
    assert!(parse_exports_descriptor(r#"{"exports":[{"name":"x"}]}"#).is_err());
    assert_eq!(
        parse_exports_descriptor(r#"{"exports":[]}"#),
        Ok(Vec::new())
    );
}
