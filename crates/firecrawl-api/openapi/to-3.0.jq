# Narrows the vendored Firecrawl v2 OpenAPI 3.0 description
# (https://docs.firecrawl.dev/api-reference/v2-openapi.json, retrieved
# 2026-12-03) to `POST /scrape`, `POST /map`, and their reachable schemas.
#
# Rules:
# - Keeps only `/scrape`, `/map`, and components they reach transitively.
# - Unifies non-200 error response bodies onto a single `ScrapeErrorResponse`
#   schema because progenitor requires one error type per operation.
# - Drops `additionalProperties: false` and `x-*` extensions for forward
#   compatibility and clean `jiff` date-time conversion.

def kept_paths: "/scrape", "/map";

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

def anyof_to_oneof:
  if (.anyOf | type) == "array" then
    (.anyOf | any(.nullable? == true)) as $is_null
    | .oneOf = (.anyOf | map(del(.nullable)))
    | del(.anyOf)
    | if $is_null then .nullable = true else . end
  else . end;

def schema_clean:
  if type != "object" then .
  else
    (if has("properties") then .properties |= map_values(schema_clean) else . end)
    | (if (.additionalProperties | type) == "object" then .additionalProperties |= schema_clean else . end)
    | (if has("items") then .items |= schema_clean else . end)
    | (if has("not") then .not |= schema_clean else . end)
    | reduce ("anyOf", "oneOf", "allOf") as $kw (.;
        if has($kw) then .[$kw] |= map(schema_clean) else . end)
    | with_entries(select(.key | startswith("x-") | not))
    | (if .additionalProperties == false then del(.additionalProperties) else . end)
    | anyof_to_oneof
  end;

def media_schemas_clean: if has("content") then .content[].schema |= schema_clean else . end;

def unify_errors:
  with_entries(
    if .key == "200" then .
    else
      .value.content["application/json"].schema = {"$ref": "#/components/schemas/ScrapeErrorResponse"}
    end
  );

.paths |= with_entries(select(.key | IN(kept_paths)))
| .paths["/scrape"].post.responses |= unify_errors
| .paths["/map"].post.responses |= unify_errors
| .components.schemas.ScrapeErrorResponse = {
    "type": "object",
    "properties": {
      "success": {"type": "boolean"},
      "error": {"type": "string"},
      "code": {"type": "string"},
      "chargeId": {"type": "string"},
      "jobId": {"type": "string"}
    }
  }
| . as $doc
| (.paths | reachable($doc)) as $keep
| .components |= with_entries(
    .key as $kind
    | if $kind == "securitySchemes" then .
      else .value |= with_entries(select("#/components/\($kind)/\(.key)" | IN($keep[])))
      end)
| .components.schemas[] |= schema_clean
| .paths[][].requestBody |= media_schemas_clean
| .paths[][].responses[] |= media_schemas_clean
