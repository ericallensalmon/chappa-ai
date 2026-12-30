//! The review request never goes through a proxy named in the environment:
//! the diff goes straight to the address the person approved. Its own test
//! binary, as it sets the process's proxy variables.

mod common;

use std::time::Duration;

use common::{completion, input, mock, NONCE};
use reviewer::endpoint::{ChatEndpoint, Endpoint};
use reviewer::policy::DEFAULT_POLICY;
use reviewer::prompt::Limits;
use reviewer::review_with;

const CLEAN: &str = r#"{"summary": "Safe. No issues.", "concerns": [], "overall": "no-concerns"}"#;

#[test]
fn a_review_never_goes_through_a_proxy_named_in_the_environment() {
    let proxy = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.server_addr().to_ip().unwrap());
    for name in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        std::env::set_var(name, &proxy_url);
    }
    for name in ["NO_PROXY", "no_proxy"] {
        std::env::remove_var(name);
    }
    let m = mock(vec![(Some(200), completion(CLEAN))]);
    let mut endpoint = Endpoint::new(&m.base, "local-model");
    endpoint.timeout = Duration::from_secs(5);
    let out = review_with(
        &input(),
        DEFAULT_POLICY,
        &ChatEndpoint {
            endpoint,
            api_key: None,
        },
        &Limits::default(),
        NONCE,
    );
    assert!(
        proxy.try_recv().unwrap().is_none(),
        "the request went through the environment's proxy"
    );
    assert!(out.is_reviewed(), "{out:?}");
    assert_eq!(m.seen.lock().unwrap().len(), 1);
}
