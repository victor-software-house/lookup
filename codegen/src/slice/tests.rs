use serde_json::json;

use super::slice_openapi;

#[test]
fn slice_prunes_unreachable_components_and_unused_media_types() {
    let raw = json!({
        "openapi": "3.1.0",
        "paths": {
            "/keep": {
                "post": {
                    "requestBody": {
                        "content": {
                            "application/json": { "schema": { "$ref": "#/components/schemas/Used" } },
                            "multipart/form-data": { "schema": { "type": "string" } }
                        }
                    },
                    "responses": {
                        "200": {
                            "headers": {
                                "x-request-id": { "$ref": "#/components/headers/ReqId" }
                            },
                            "content": {
                                "application/json": { "schema": { "$ref": "#/components/schemas/Used" } },
                                "text/event-stream": { "schema": { "type": "string" } }
                            }
                        },
                        "502": { "$ref": "#/components/responses/BadGateway" }
                    }
                }
            },
            "/drop": {
                "get": {
                    "responses": {
                        "200": {
                            "content": {
                                "application/json": { "schema": { "$ref": "#/components/schemas/Unused" } }
                            }
                        }
                    }
                }
            }
        },
        "components": {
            "securitySchemes": { "apiKey": { "type": "apiKey", "in": "header", "name": "x-api-key" } },
            "headers": {
                "ReqId": { "schema": { "type": "string" } }
            },
            "responses": {
                "BadGateway": { "description": "Empty 502" }
            },
            "schemas": {
                "Used": { "type": "object", "additionalProperties": false },
                "Unused": { "type": "object" }
            }
        }
    });

    let sliced = slice_openapi(&raw, &["/keep".to_owned()], "demo").expect("slice succeeds");
    assert!(sliced["paths"].get("/keep").is_some());
    assert!(sliced["paths"].get("/drop").is_none());
    assert!(
        sliced["paths"]["/keep"]["post"]["requestBody"]["content"]
            .get("multipart/form-data")
            .is_none()
    );
    assert!(
        sliced["paths"]["/keep"]["post"]["responses"]["200"]
            .get("headers")
            .is_none()
    );
    assert!(
        sliced["paths"]["/keep"]["post"]["responses"]["200"]["content"]
            .get("text/event-stream")
            .is_none()
    );
    assert!(sliced["components"]["headers"].get("ReqId").is_none());
    assert!(
        sliced["components"]["responses"]["BadGateway"]["content"]
            .get("application/octet-stream")
            .is_some()
    );
    assert!(sliced["components"]["schemas"].get("Used").is_some());
    assert!(sliced["components"]["schemas"].get("Unused").is_none());
    assert!(
        sliced["components"]["schemas"]["Used"]
            .get("additionalProperties")
            .is_none()
    );
    assert!(
        sliced["components"]["securitySchemes"]
            .get("apiKey")
            .is_some()
    );
}

#[test]
fn slice_fails_when_required_path_is_missing() {
    let raw = json!({ "openapi": "3.1.0", "paths": {} });
    let err = slice_openapi(&raw, &["/missing".to_owned()], "demo").unwrap_err();
    assert_eq!(
        err.to_string(),
        "invalid OpenAPI structure: demo: required path `/missing` missing from spec"
    );
}
