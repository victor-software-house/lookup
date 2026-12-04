use openapiv3::OpenAPI;

use super::{has_non_self_impl, strip_optional_request_defaults};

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
