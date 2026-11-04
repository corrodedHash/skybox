pub const DOMAIN_XML: &str = include_str!("../templates/domain.xml.in");
pub const USER_DATA: &str = include_str!("../templates/user-data.in");
pub const META_DATA: &str = include_str!("../templates/meta-data.in");

/// Substitute `@NAME@` placeholders. Templates are embedded in the binary, so
/// the program does not need to find its source tree at runtime.
pub fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (key, value) in vars {
        out = out.replace(&format!("@{key}@"), value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_every_placeholder() {
        let rendered = render(
            "@ID@ / @ID@ / @PUBKEY@",
            &[("ID", "run-1"), ("PUBKEY", "ssh-ed25519 AAAA")],
        );
        assert_eq!(rendered, "run-1 / run-1 / ssh-ed25519 AAAA");
    }

    #[test]
    fn embedded_templates_have_their_placeholders() {
        assert!(DOMAIN_XML.contains("@DOMAIN@"));
        assert!(USER_DATA.contains("@PUBKEY@"));
        assert!(META_DATA.contains("@ID@"));
    }
}
