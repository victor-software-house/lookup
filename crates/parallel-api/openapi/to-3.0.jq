# Converts the vendored Parallel OpenAPI 3.1 description
# (https://docs.parallel.ai/public-openapi.json, retrieved 2026-12-04) to the
# OpenAPI 3.0.3 subset that progenitor reads for `POST /v1/search` and
# `POST /v1/extract`.
#
# Rules:
# - Keeps only `/v1/search` and `/v1/extract` with concise operation IDs
#   (`search`, `extract`) and prunes unreachable component schemas.
# - Strips sibling keywords from `$ref` objects (OpenAPI 3.1 allows them; 3.0 does not).
# - Rewrites OpenAPI 3.1 `const` to single-element `enum`.
# - Rewrites OpenAPI 3.1 `type: [T, "null"]` and `anyOf`/`oneOf` with
#   `{type: "null"}` into `nullable: true`.
# - Removes `examples` arrays (`openapiv3` only supports singular `example`)
#   and `x-*` vendor extensions.
# - Drops `additionalProperties: false` and `Warning.type` closed enum values
#   for forward compatibility (Parallel documents new warning types as
#   backward-compatible additions).
# - Unifies non-200 error responses onto `ParallelErrorResponse` so progenitor
#   emits one typed error body per operation covering both `{code, message}`
#   (401) and `{type, error}` (422) payloads.

def kept_paths: "/v1/search", "/v1/extract";

def refs: [.. | objects | .["$ref"]? // empty] | unique;

def target($doc): ltrimstr("#/") | split("/") as $p | $doc | getpath($p);

def reachable($doc):
  {seen: [], todo: refs}
  | until(.todo == [];
      .todo[0] as $r
      | .todo |= .[1:]
      | if .seen | index([$r]) then .
        else .seen += [$r] | .todo += ($r | target($doc) | refs)
        end)
  | .seen;

def without_null_array_type:
  if (.type | type) == "array" then
    (.type | map(select(. != "null"))) as $rest
    | if ($rest | length) == 1 then
        .type = $rest[0] | .nullable = true
      else
        del(.type) | .oneOf = ($rest | map({type: .})) | .nullable = true
      end
  else . end;

def without_null($kw):
  if has($kw) and (.[$kw] | any(.type? == "null")) then
    (.[$kw] | map(select(.type? != "null"))) as $rest
    | del(.[$kw])
    | if ($rest | length) != 1 then .[$kw] = $rest
      elif $rest[0] | has("$ref") then .allOf = $rest
      else $rest[0] + .
      end
    | .nullable = true
  else . end;

def schema_3_0:
  if type != "object" then .
  elif has("$ref") then {"$ref": .["$ref"]}
  else
    del(.examples)
    | (if has("properties") then .properties |= map_values(schema_3_0) else . end)
    | (if (.additionalProperties | type) == "object" then .additionalProperties |= schema_3_0 else . end)
    | (if has("items") then .items |= schema_3_0 else . end)
    | (if has("not") then .not |= schema_3_0 else . end)
    | reduce ("anyOf", "oneOf", "allOf") as $kw (.;
        if has($kw) then .[$kw] |= map(schema_3_0) else . end)
    | (if has("const") then .enum = [.const] | del(.const, .title) else . end)
    | (if (.exclusiveMinimum | type) == "number"
       then .minimum = .exclusiveMinimum | .exclusiveMinimum = true
       else . end)
    | (if (.exclusiveMaximum | type) == "number"
       then .maximum = .exclusiveMaximum | .exclusiveMaximum = true
       else . end)
    | del(.propertyNames)
    | with_entries(select(.key | startswith("x-") | not))
    | (if .additionalProperties == false then del(.additionalProperties) else . end)
    | without_null_array_type
    | without_null("anyOf")
    | without_null("oneOf")
    | (if .nullable == true and (has("oneOf") or has("anyOf")) then del(.title) else . end)
  end;

def media_schemas_3_0:
  if has("content") then
    .content[].schema |= schema_3_0
  else . end;

def unify_errors:
  with_entries(
    if .key == "200" then .
    else
      .value.content["application/json"].schema = {"$ref": "#/components/schemas/ParallelErrorResponse"}
    end
  );

.openapi = "3.0.3"
| .paths |= with_entries(select(.key | IN(kept_paths)))
| .paths["/v1/search"].post |= (
    .operationId = "search"
    | del(.["x-code-samples"])
    | .responses |= unify_errors
  )
| .paths["/v1/extract"].post |= (
    .operationId = "extract"
    | del(.["x-code-samples"])
    | .responses |= unify_errors
  )
| .components.schemas.ParallelErrorResponse = {
    "type": "object",
    "description": "Error body returned on non-200 Parallel API responses.",
    "properties": {
      "type": {"type": "string", "nullable": true},
      "error": {"allOf": [{"$ref": "#/components/schemas/Error"}], "nullable": true},
      "code": {"type": "integer", "nullable": true},
      "message": {"type": "string", "nullable": true}
    }
  }
| .components.schemas.Warning.properties.type |= del(.enum)
| .components.schemas[] |= (schema_3_0 | del(.nullable))
| .paths[][].requestBody |= (if . != null then media_schemas_3_0 else . end)
| .paths[][].responses[] |= media_schemas_3_0
| .paths[][].parameters[]? |= (if has("schema") then .schema |= schema_3_0 else . end)
| . as $doc
| (.paths | reachable($doc)) as $keep
| .components |= with_entries(
    .key as $kind
    | if $kind == "securitySchemes" then .
      else .value |= with_entries(select("#/components/\($kind)/\(.key)" | IN($keep[])))
      end)
