//! The broker's HTTP agents never pick a proxy up from the environment:
//! the caller decides (the app's own `HTTPS_PROXY`, for https only, read
//! where [`broker::http::proxy_for`] says), so a plain-http request, its
//! token in the clear, goes straight to its host. Its own test binary, as
//! it sets the process's proxy variables.

use std::time::Duration;

use broker::http::{agent_for, run, Waits};

#[test]
fn an_agent_never_goes_through_a_proxy_named_in_the_environment() {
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
    let target = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = url::Url::parse(&format!(
        "http://{}/api/v1/user",
        target.server_addr().to_ip().unwrap()
    ))
    .unwrap();
    let served = std::thread::spawn(move || match target.recv_timeout(Duration::from_secs(10)) {
        Ok(Some(r)) => r
            .respond(tiny_http::Response::from_string("direct"))
            .is_ok(),
        _ => false,
    });
    let agent = agent_for(
        &url,
        None,
        "credential-broker",
        Waits {
            total: Some(Duration::from_secs(5)),
            ..Waits::default()
        },
    );
    let reply = run(
        &agent,
        "GET",
        url.as_str(),
        &[("Authorization", "Bearer tok-env-proxy-0123456789")],
        None,
    );
    assert!(served.join().unwrap(), "the host was not reached directly");
    assert!(
        proxy.try_recv().unwrap().is_none(),
        "the request went through the environment's proxy"
    );
    assert_eq!(reply.unwrap().status().as_u16(), 200);
}
