---
lookup: patch!
---

Retry Perplexity HTTP 429 responses in `lookup answer` using `Retry-After` up to configurable `[answer]` count (`retry_429_max_retries`, default `2`) and total wait (`retry_429_max_wait`, default `5s`) bounds, all within the request timeout, before falling back to the next provider.
