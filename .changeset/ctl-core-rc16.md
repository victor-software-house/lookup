---
"lookup": patch
---

Upgrade `ctl-core` and `ctl-fixture` to `0.9.0-rc.18` and `bok` to `0.0.3`, replacing manual `FromStr` parsing with `bok::EnumStr` (`trim`, `case_insensitive`, `parse_str`) and collapsing per-field `#[bok(nested)]` onto `Config`.
