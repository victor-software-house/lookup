# lookup-parallel-api

Typed async Rust client for the [Parallel Web Systems API](https://docs.parallel.ai/) (`POST /v1/search` and `POST /v1/extract`), generated from Parallel's OpenAPI description with `progeny`.

## Usage

```rust,no_run
use lookup_parallel_api::client::V1SearchV1SearchPostParams;
use lookup_parallel_api::types::V1SearchRequest;
use lookup_parallel_api::{ApiKey, BASE_URL, Client};

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let http = reqwest::Client::builder()
    .redirect(reqwest::redirect::Policy::none())
    .build()?;
let client = Client::new_with_client(BASE_URL, http, ApiKey::new("parallel-key")?);
let response = client
    .v1_search_v1_search_post(V1SearchV1SearchPostParams {
        body: V1SearchRequest {
            search_queries: vec!["rust async runtime".to_owned()],
            ..V1SearchRequest::default()
        },
    })
    .send()
    .await?
    .into_value();
drop(response);
# Ok(())
# }
```
