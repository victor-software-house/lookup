# Converts the vendored TypeSafe OpenAPI 3.1 description
# (https://api.typesafe.ai/openapi.json, retrieved 2026-12-04) to the
# OpenAPI 3.0.3 subset that progenitor reads for `GET /v1/models` and
# `POST /v1/systemone`.
#
# Rules:
# - Strips sibling keywords from `$ref` objects (OpenAPI 3.1 allows them; 3.0 does not).
# - Rewrites OpenAPI 3.1 `const` to single-element `enum`.
# - Rewrites OpenAPI 3.1 `type: [T, "null"]` and `anyOf`/`oneOf` with `{type: "null"}`
#   into `nullable: true`.
# - Replaces `examples` arrays with nothing (`openapiv3` only supports singular `example`).
# - Maps freeform JSON payloads (`string | object | array`) cleanly via `JsonValue`
#   where appropriate, appends a `JsonValue` catch-all variant to `Answer` so an
#   unknown future answer type never fails deserialization of an entire batch,
#   and unifies 400/422 error responses onto `TypeSafeErrorResponse` so progenitor
#   emits one typed error body per operation.
# - Drops `x-*` vendor extensions and `additionalProperties: false` for forward
#   compatibility.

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

def is_json_union:
  (.anyOf? | type) == "array"
  and ((.anyOf | map(.type?)) | sort == ["array", "object", "string"]);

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
    | (if is_json_union then
         if .nullable == true then
           {"allOf": [{"$ref": "#/components/schemas/JsonValue"}], "nullable": true}
         else
           {"$ref": "#/components/schemas/JsonValue"}
         end
       else . end)
    | (if .nullable == true and (has("oneOf") or has("anyOf")) then del(.title) else . end)
  end;

def media_schemas_3_0:
  if has("content") then
    .content |= del(.["multipart/form-data"])
    | .content[].schema |= schema_3_0
  else . end;

def unify_errors:
  with_entries(
    if .key == "200" then .
    else
      .value.content["application/json"].schema = {"$ref": "#/components/schemas/TypeSafeErrorResponse"}
    end
  );

.openapi = "3.0.3"
| .paths["/v1/models"].get.responses |= unify_errors
| .paths["/v1/systemone"].post.responses |= unify_errors
| .components.schemas.JsonValue = {}
| .components.schemas.Answer |= (
    del(.discriminator)
    | .oneOf += [{"$ref": "#/components/schemas/JsonValue"}]
  )
| .components.schemas.TypeSafeErrorResponse = {
    "type": "object",
    "required": ["detail"],
    "properties": {
      "detail": {"$ref": "#/components/schemas/JsonValue"}
    }
  }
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
