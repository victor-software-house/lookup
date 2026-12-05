---
"lookup-core": patch
"lookup-mcp": patch
"lookup-cli": patch
---

Upgrade `lookup-mcp` to full MCP `2026-07-28` compliance (`Implementation` metadata, tool `title`/`ToolAnnotations`/typed `outputSchema`, `list_resource_templates`, `Resource` `Annotations`, unified `lookup://pages/{id}` and bounded `lookup://artifacts/{id}` resources, and `notifications/progress` on batch `fetch` and `crawl`) and bubble real upstream cost, avoided cost, cache status, and latency telemetry from `lookup-core` into CLI and MCP outputs.
