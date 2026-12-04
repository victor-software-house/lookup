# Converts the vendored Perplexity OpenAPI 3.1 description
# (https://docs.perplexity.ai/openapi.json, retrieved 2026-12-03) to the
# OpenAPI 3.0 subset that progenitor reads for `/search`, `/v1/context`,
# `/v1/agent`, and `/v1/decisions`.
#
# Rules:
# - Keeps only `/search`, `/v1/context`, `/v1/agent`, and `/v1/decisions` and
#   the components they reach transitively.
# - Drops `text/event-stream` media types (`lookup` reads non-streaming JSON).
# - Rewrites OpenAPI 3.1 `type: [T, "null"]` arrays to `type: T, nullable: true`.
# - Rewrites `{type: "null"}` members of `anyOf`/`oneOf` to `nullable: true`.
# - Removes `additionalProperties: false` so forward-compatible fields added by
#   Perplexity are ignored instead of failing deserialization.
# - Drops `x-*` vendor extensions so typify's `date-time` / `date` conversions
#   map cleanly to `jiff`.

def kept_paths: "/search", "/v1/context", "/v1/agent", "/v1/decisions";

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
  else
    (if has("properties") then .properties |= map_values(schema_3_0) else . end)
    | (if (.additionalProperties | type) == "object" then .additionalProperties |= schema_3_0 else . end)
    | (if has("items") then .items |= schema_3_0 else . end)
    | (if has("not") then .not |= schema_3_0 else . end)
    | reduce ("anyOf", "oneOf", "allOf") as $kw (.;
        if has($kw) then .[$kw] |= map(schema_3_0) else . end)
    | (if has("const") then .enum = [.const] | del(.const, .title) else . end)
    | (if (.enum? | type) == "array" and (.enum | length == 1) and .title? == "Type" then del(.title) else . end)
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

def media_schemas_3_0: if has("content") then .content[].schema |= schema_3_0 else . end;

def fill_empty_error_response:
  if (has("content") | not) or (.content | length == 0) then
    .content = {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorResponse"}}}
  else . end;

.openapi = "3.0.3"
| .paths |= with_entries(select(.key | IN(kept_paths)))
| .paths[][].responses[] |= (if has("content") then .content |= del(.["text/event-stream"]) else . end)
| (if .components.responses? then .components.responses[] |= fill_empty_error_response else . end)
| . as $doc
| (.paths | reachable($doc)) as $keep
| .components |= with_entries(
    .key as $kind
    | if $kind == "securitySchemes" then .
      else .value |= with_entries(select("#/components/\($kind)/\(.key)" | IN($keep[])))
      end)
| .components.schemas[] |= (schema_3_0 | del(.nullable))
| (if .components.responses? then .components.responses[] |= media_schemas_3_0 else . end)
| .paths[][].requestBody |= media_schemas_3_0
| .paths[][].responses[] |= media_schemas_3_0
