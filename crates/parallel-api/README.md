# lookup-parallel-api

Typed async Rust client for the [Parallel Web Systems API](https://docs.parallel.ai/) (`POST /v1/search` and `POST /v1/extract`), generated from Parallel's OpenAPI description with `progenitor`.

## Usage

```rust,no_run
use lookup_parallel_api::{ApiKey, BASE_URL, Client};

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let http = reqwest::Client::builder()
    .redirect(reqwest::redirect::Policy::none())
    .build()?;
let client = Client::new_with_client(BASE_URL, http, ApiKey::new("parallel-key")?);
let response = client
    .search()
    .body_map(|body| body.search_queries(vec!["rust async runtime".to_owned()]))
    .send()
    .await?
    .into_inner();
drop(response);
# Ok(())
# }
```
