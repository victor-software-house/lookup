use openapiv3::OpenAPI;

use super::{
    document_send_errors, has_doc_link_with_quotes, has_items_after_statements, has_non_self_impl,
    remove_client_new, strip_optional_request_defaults,
};

fn detects(src: &str) -> bool {
    let file: syn::File = syn::parse_str(src).unwrap();
    has_non_self_impl(&file.items)
}

#[test]
fn strips_defaults_on_optional_request_fields_only() {
    let mut spec: OpenAPI = serde_json::from_value(serde_json::json!({
        "openapi": "3.0.3",
        "info": { "title": "demo", "version": "1.0" },
        "paths": {
            "/search": {
                "post": {
                    "requestBody": {
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/SearchRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/SearchResponse" }
                                }
                            }
                        }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "SearchRequest": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "default": "keep-required" },
                        "stream": { "type": "boolean", "default": false },
                        "formats": {
                            "type": "array",
                            "items": { "type": "string" },
                            "default": ["markdown"]
                        },
                        "contents": { "$ref": "#/components/schemas/ContentsOptions" }
                    }
                },
                "ContentsOptions": {
                    "type": "object",
                    "properties": {
                        "livecrawlTimeout": { "type": "integer", "default": 10000 },
                        "subpages": { "type": "integer", "default": 0 }
                    }
                },
                "SearchResponse": {
                    "type": "object",
                    "properties": {
                        "cached": { "type": "boolean", "default": false }
                    }
                }
            }
        }
    }))
    .unwrap();

    strip_optional_request_defaults(&mut spec);
    let value = serde_json::to_value(&spec).unwrap();
    let request_props = &value["components"]["schemas"]["SearchRequest"]["properties"];
    assert_eq!(request_props["query"]["default"], "keep-required");
    assert!(request_props["stream"].get("default").is_none());
    assert!(request_props["formats"].get("default").is_none());
    assert_eq!(request_props["formats"]["nullable"], true);
    let contents_props = &value["components"]["schemas"]["ContentsOptions"]["properties"];
    assert!(contents_props["livecrawlTimeout"].get("default").is_none());
    assert!(contents_props["subpages"].get("default").is_none());
    let response_props = &value["components"]["schemas"]["SearchResponse"]["properties"];
    assert_eq!(response_props["cached"]["default"], false);
}

#[test]
fn detects_concrete_self_and_ignores_lookalikes() {
    assert!(!detects(
        "impl Default for Foo { fn default() -> Self { Self::A } }"
    ));
    assert!(!detects(
        "impl Default for Foo { fn default() -> Self { BarFoo::A } }"
    ));
    assert!(!detects(
        "impl TryFrom<Asset> for super::Asset { fn try_from(v: Asset) -> Result<Self, ()> { Ok(Self { v }) } }"
    ));
    assert!(!detects(
        "impl<T> Foo<T> { fn f(&self) -> Foo<u8> { Foo::<u8>::n() } }"
    ));
    assert!(detects(
        "impl<T> Foo<T> { fn f(&self) -> Self { Foo::<T>::n() } }"
    ));
    assert!(detects(
        "impl Default for Foo { fn default() -> Self { Foo::A } }"
    ));
    assert!(detects(
        "impl Default for Foo { fn default() -> Self { Foo(1) } }"
    ));
    assert!(detects(
        "impl<T> Foo<T> { fn mk(&self) -> Foo<T> { todo!() } }"
    ));
}

#[test]
fn removes_client_new_and_fails_when_missing() {
    let mut with_new: syn::File = syn::parse_str(
        "impl Client { pub fn new() {} pub fn new_with_client() {} } impl Other { pub fn new() {} }",
    )
    .unwrap();
    remove_client_new(&mut with_new).unwrap();
    let method_names: Vec<Vec<String>> = with_new
        .items
        .iter()
        .filter_map(|item| {
            let syn::Item::Impl(block) = item else {
                return None;
            };
            Some(
                block
                    .items
                    .iter()
                    .filter_map(|member| {
                        let syn::ImplItem::Fn(func) = member else {
                            return None;
                        };
                        Some(func.sig.ident.to_string())
                    })
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        method_names,
        vec![vec!["new_with_client".to_owned()], vec!["new".to_owned()]]
    );

    let mut missing: syn::File =
        syn::parse_str("impl Client { pub fn new_with_client() {} }").unwrap();
    let err = remove_client_new(&mut missing).unwrap_err();
    assert_eq!(
        err.to_string(),
        "expected one generated Client::new, found 0"
    );
}

#[test]
fn detects_items_after_statements_in_blocks() {
    let clean: syn::File = syn::parse_str("fn f() { struct S; let x = 1; }").unwrap();
    assert!(!has_items_after_statements(&clean));

    let after: syn::File =
        syn::parse_str("fn f() { let x = 1; struct S; { let y = 2; } }").unwrap();
    assert!(has_items_after_statements(&after));
}

#[test]
fn detects_doc_link_with_quotes_only_in_doc_attrs() {
    let code_only: syn::File = syn::parse_str(r#"fn f() -> [&'static str; 1] { ["a"] }"#).unwrap();
    assert!(!has_doc_link_with_quotes(&code_only));

    let clean_doc: syn::File = syn::parse_str(r#"#[doc = "plain [link]"] struct A;"#).unwrap();
    assert!(!has_doc_link_with_quotes(&clean_doc));

    let single_quoted: syn::File =
        syn::parse_str(r#"#[doc = "see ['foo']"] #[doc = "second"] struct B;"#).unwrap();
    assert!(has_doc_link_with_quotes(&single_quoted));

    let double_quoted: syn::File =
        syn::parse_str(r##"#[doc = r#"see ["foo"]"#] struct C;"##).unwrap();
    assert!(has_doc_link_with_quotes(&double_quoted));

    let inline_code: syn::File =
        syn::parse_str(r##"#[doc = ""] #[doc = r#"`["a"]` and ``['b']`` here"#] struct D;"##)
            .unwrap();
    assert!(!has_doc_link_with_quotes(&inline_code));

    let before_code: syn::File =
        syn::parse_str(r#"#[doc = "see ['a'] and `ok`"] struct E;"#).unwrap();
    assert!(has_doc_link_with_quotes(&before_code));

    let unclosed_tick: syn::File = syn::parse_str(r#"#[doc = "see `['a']"] struct F;"#).unwrap();
    assert!(has_doc_link_with_quotes(&unclosed_tick));

    let fenced: syn::File = syn::parse_str(
        r##"#[doc = "```json"] #[doc = r#"["a"]"#] #[doc = "```"] #[doc = "~~~"] #[doc = "['b']"] #[doc = "~~~"] struct G;"##,
    )
    .unwrap();
    assert!(!has_doc_link_with_quotes(&fenced));

    let after_fence: syn::File = syn::parse_str(
        r#"#[doc = "```"] #[doc = "['inside']"] #[doc = "```"] #[doc = "line1"] #[doc = "['outside']"] struct H;"#,
    )
    .unwrap();
    assert!(has_doc_link_with_quotes(&after_fence));
}

#[test]
fn documents_public_async_send_methods() {
    let mut file: syn::File = syn::parse_str(
        "mod builder { impl Req { pub async fn send(&self) {} pub fn build(&self) {} } }",
    )
    .unwrap();
    document_send_errors(&mut file.items);

    let syn::Item::Mod(module) = &file.items[0] else {
        panic!("expected module");
    };
    let (_, items) = module.content.as_ref().unwrap();
    let syn::Item::Impl(block) = &items[0] else {
        panic!("expected impl");
    };
    let syn::ImplItem::Fn(send_fn) = &block.items[0] else {
        panic!("expected send fn");
    };
    let syn::ImplItem::Fn(build_fn) = &block.items[1] else {
        panic!("expected build fn");
    };
    assert_eq!(send_fn.attrs.len(), 4);
    assert_eq!(build_fn.attrs.len(), 0);
}
