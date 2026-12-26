use indoc::indoc;

use super::{harden_client_constructors, parse_rust};

#[test]
fn harden_removes_new_and_default_and_hides_raw_auth_methods() {
    let source = indoc! {r#"
        pub struct Client;
        impl Client {
            pub fn new(base_url: &str) -> Self { Self }
            pub fn with_client(base_url: &str) -> Self { Self }
            pub fn with_api_key(self) -> Self { self }
            pub fn search(&self) {}
        }
        impl Default for Client {
            fn default() -> Self { Self::new("https://example.test") }
        }
    "#};
    let mut ast = parse_rust("client.rs", source).expect("valid rust");
    harden_client_constructors(&mut ast, "demo", "with_api_key").expect("hardens cleanly");
    let expected = indoc! {"
        pub struct Client;
        impl Client {
            fn with_client(base_url: &str) -> Self {
                Self
            }
            fn with_api_key(self) -> Self {
                self
            }
            pub fn search(&self) {}
        }
    "};
    assert_eq!(prettyplease::unparse(&ast), expected);
}

#[test]
fn harden_rejects_missing_auth_method() {
    let source = "pub struct Client; impl Client { pub fn new(base_url: &str) -> Self { Self } }";
    let mut ast = parse_rust("client.rs", source).expect("valid rust");
    let err = harden_client_constructors(&mut ast, "demo", "with_missing").unwrap_err();
    assert_eq!(
        err.to_string(),
        "transform generated output: demo: configured auth_method `with_missing` not found on generated Client"
    );
}
