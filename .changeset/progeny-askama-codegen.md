---
"lookup": patch!
---

Migrate all five OpenAPI provider clients from `progenitor` to an excluded `progeny 0.3.0` + `askama` code generator (`codegen/`) sharing a single `lookup-api-auth::support` runtime, retiring `to-3.0.jq`, `progenitor`, `regress`, and 41 transitive crates.
