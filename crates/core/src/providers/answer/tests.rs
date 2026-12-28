use std::time::Duration;

use lookup_perplexity_api::client::CreateAgentParams;
use lookup_perplexity_api::types::{Input, ResponsesRequest};
use lookup_perplexity_api::{ApiKey as PerplexityKey, Client as PerplexityClient};
use reqwest::Client;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::perplexity_429_delay;

fn minimal_agent_params() -> CreateAgentParams {
    CreateAgentParams {
        body: ResponsesRequest {
            input: Input::Text(Box::new("test".to_owned())),
            effort: None,
            profile: None,
            background: None,
            include: None,
            instructions: None,
            language_preference: None,
            max_output_tokens: None,
            max_steps: None,
            metadata: None,
            model: None,
            models: None,
            multi_agent: None,
            previous_response_id: None,
            prompt_cache_key: None,
            prompt_cache_options: None,
            reasoning: None,
            response_format: None,
            safety_identifier: None,
            skills: None,
            store: None,
            stream: None,
            temperature: None,
            tool_choice: None,
            tools: None,
            top_p: None,
            truncation: None,
            user: None,
        },
    }
}

#[tokio::test]
async fn perplexity_429_delay_extracts_retry_after_on_unexpected_429_and_ignores_500() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/agent"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "3")
                .set_body_string("rate limited"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/agent"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server error"))
        .mount(&server)
        .await;

    let key = PerplexityKey::new("pplx-test-key").unwrap();
    let client = PerplexityClient::new_with_client(server.uri(), Client::new(), key);

    let err_429 = client
        .create_agent(minimal_agent_params())
        .send()
        .await
        .unwrap_err();
    assert_eq!(perplexity_429_delay(&err_429), Some(Duration::from_secs(3)));

    let err_500 = client
        .create_agent(minimal_agent_params())
        .send()
        .await
        .unwrap_err();
    assert_eq!(perplexity_429_delay(&err_500), None);
}
