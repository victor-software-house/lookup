# Converts the vendored Exa description (OpenAPI 3.1, as JSON) to the
# OpenAPI 3.0 subset that progenitor reads.
#
# It keeps the operations `lookup` calls and the components they reach, drops
# the event-stream responses the client does not read, narrows each 402 body
# to `ErrorResponse` (below), and rewrites each 3.1-only schema keyword the
# description uses:
#
# - a `{type: "null"}` member of `anyOf` or `oneOf` becomes `nullable: true`;
#   a lone remaining member is merged into its parent, or wrapped in `allOf`
#   when it is a `$ref`;
# - `const: v` becomes `enum: [v]`;
# - a numeric `exclusiveMinimum: n` becomes `minimum: n` with
#   `exclusiveMinimum: true`;
# - `propertyNames`, which 3.0 lacks, is removed.
#
# Three rules shape the generated client rather than the dialect:
#
# - Exa's `x-exa-*` extensions are removed: progenitor ignores them, and
#   typify maps a `date-time` or `date` string to a `jiff` type only when the
#   schema carries no extension (`crates/codegen`);
# - `additionalProperties: false` is removed, so a response field Exa adds
#   later is ignored instead of failing deserialization;
# - a `oneOf` whose members only list `required` fields (`ContentsRequest`
#   takes `ids` or `urls`) is removed: the server enforces it, and keeping it
#   would turn one request type into two enum variants without builders;
# - an open string enum (`anyOf` of single-value string enums plus a
#   `{type: "string", title: "Other values"}` catch-all, such as
#   `SearchRequest.type`) is folded into a plain string `enum`, because typify
#   otherwise emits `#[serde(flatten)]` on a `String`, which serde rejects.
#
# Every property of every kept schema stays.

def kept_paths: "/search", "/contents", "/answer";

def refs: [.. | objects | .["$ref"]? // empty] | unique;

def target($doc): ltrimstr("#/") | split("/") as $p | $doc | getpath($p);

# JSON pointers of every component the input reaches, transitively.
def reachable($doc):
  {seen: [], todo: refs}
  | until(.todo == [];
      .todo[0] as $r
      | .todo |= .[1:]
      | if .seen | index([$r]) then .
        else .seen += [$r] | .todo += ($r | target($doc) | refs)
        end)
  | .seen;

# progenitor needs one error type per operation. `/search` and `/contents`
# allow an x402 payment challenge as a second 402 body, which only a client
# paying per request without a key receives; `lookup` always sends a key, and
# `/answer` already declares `ErrorResponse` alone.
def keyed_payment_error:
  if .["402"].content?["application/json"].schema.oneOf? != null then
    .["402"].content["application/json"].schema = {"$ref": "#/components/schemas/ErrorResponse"}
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

def closed_string_enum:
  if (.anyOf | type) == "array"
     and (.anyOf | any(.title? == "Other values" and .type? == "string"))
     and (.anyOf | all(.type? == "string" and ((.enum | type) == "array" or .title? == "Other values")))
  then
    .type = "string"
    | .enum = (.anyOf | map(select(.enum != null) | .enum[]))
    | del(.anyOf)
  else . end;

# Recurses through schema positions only, so a property named like a keyword
# (`OutputSchemaObject` has `properties` and `type`) is left alone.
def schema_3_0:
  if type != "object" then .
  else
    (if has("properties") then .properties |= map_values(schema_3_0) else . end)
    | (if (.additionalProperties | type) == "object" then .additionalProperties |= schema_3_0 else . end)
    | (if has("items") then .items |= schema_3_0 else . end)
    | (if has("not") then .not |= schema_3_0 else . end)
    | reduce ("anyOf", "oneOf", "allOf") as $kw (.;
        if has($kw) then .[$kw] |= map(schema_3_0) else . end)
    | (if has("const") then .enum = [.const] | del(.const) else . end)
    | (if (.exclusiveMinimum | type) == "number"
       then .minimum = .exclusiveMinimum | .exclusiveMinimum = true
       else . end)
    | del(.propertyNames)
    | with_entries(select(.key | startswith("x-exa-") | not))
    | (if .additionalProperties == false then del(.additionalProperties) else . end)
    | (if (.oneOf | type) == "array" and (.oneOf | all(keys == ["required"]))
       then del(.oneOf) else . end)
    | without_null("anyOf")
    | without_null("oneOf")
    | closed_string_enum
  end;

def media_schemas_3_0: if has("content") then .content[].schema |= schema_3_0 else . end;

.openapi = "3.0.3"
| .paths |= with_entries(select(.key | IN(kept_paths)))
| .paths[][].responses[] |= (if has("content") then .content |= del(.["text/event-stream"]) else . end)
| .paths[][].responses |= keyed_payment_error
| . as $doc
| (.paths | reachable($doc)) as $keep
| .components |= with_entries(
    .key as $kind
    | if $kind == "securitySchemes" then .
      else .value |= with_entries(select("#/components/\($kind)/\(.key)" | IN($keep[])))
      end)
| .components.schemas[] |= schema_3_0
| .components.headers[].schema |= schema_3_0
| .components.responses[] |= media_schemas_3_0
| .paths[][].requestBody |= media_schemas_3_0
| .paths[][].responses[] |= media_schemas_3_0
