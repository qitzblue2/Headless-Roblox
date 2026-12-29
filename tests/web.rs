//! Discovery, HTTP error handling and OAuth against a local mock server.

use std::time::Duration;

use rcc::auth::Secret;
use rcc::auth::oauth::{OAuthClient, SignInError};
use rcc::auth::vault::SignIn;
use rcc::discovery::{Discovery, ServerFilter};
use rcc::http::{ApiError, Http};
use serde_json::json;
use wiremock::matchers::{body_string_contains, header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn http() -> Http {
    Http::new(Duration::from_millis(500)).unwrap()
}

fn discovery(server: &MockServer) -> Discovery {
    Discovery::new(http(), &server.uri(), &server.uri())
}

#[tokio::test]
async fn lists_filters_and_pages_servers() {
    let server = MockServer::start().await;
    let route = || Mock::given(method("GET")).and(path("/v1/games/5/servers/Public"));
    // Shape taken from a real response on 2026-12-29.
    let entry = |id: &str, playing| json!({"id": id, "maxPlayers": 10, "playing": playing, "playerTokens": [], "players": [], "fps": 59.9, "ping": 40});
    route()
        .and(query_param_is_missing("cursor"))
        .and(query_param("excludeFullGames", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"previousPageCursor": null, "nextPageCursor": "n+/=", "data": [entry("a", 9), entry("b", 4)]}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    route()
        .and(query_param("cursor", "n+/="))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"nextPageCursor": null, "data": [{"id": "c", "maxPlayers": 10}, entry("d", 5)]}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let discovery = discovery(&server);
    let filter = ServerFilter { min_free: Some(5), min_players: Some(1), ..Default::default() };
    let first = discovery.servers(5, &filter, None).await.unwrap();
    assert_eq!(first.servers.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b"]);
    let second = discovery.servers(5, &filter, first.next.as_deref()).await.unwrap();
    assert_eq!(second.servers.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["d"]);
    assert!(second.next.is_none());
}

#[tokio::test]
async fn failures_are_reported_as_what_they_are() {
    let server = MockServer::start().await;
    for (place, status) in [(1, 401), (2, 403), (3, 404), (4, 429), (5, 500)] {
        Mock::given(path(format!("/universes/v1/places/{place}/universe")))
            .respond_with(ResponseTemplate::new(status).insert_header("retry-after", "0"))
            .mount(&server)
            .await;
    }
    Mock::given(path("/universes/v1/places/6/universe"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&server)
        .await;
    Mock::given(path("/universes/v1/places/7/universe"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    Mock::given(path("/universes/v1/places/8/universe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"universeId": null})))
        .mount(&server)
        .await;
    let d = discovery(&server);
    assert!(matches!(d.universe_of(1).await, Err(ApiError::Unauthorized)));
    assert!(matches!(d.universe_of(2).await, Err(ApiError::Forbidden)));
    assert!(matches!(d.universe_of(3).await, Err(ApiError::NotFound)));
    assert!(matches!(d.universe_of(4).await, Err(ApiError::RateLimited)));
    assert!(matches!(d.universe_of(5).await, Err(ApiError::Status { status: 500, .. })));
    assert!(matches!(d.universe_of(6).await, Err(ApiError::Format(_))));
    assert!(matches!(d.universe_of(7).await, Err(ApiError::Timeout)));
    assert!(matches!(d.universe_of(8).await, Err(ApiError::NotFound)));

    // Windows retries a refused connection for about two seconds before reporting it.
    let patient = Http::new(Duration::from_secs(10)).unwrap();
    let closed = Discovery::new(patient, "http://127.0.0.1:1", "http://127.0.0.1:1");
    assert!(matches!(closed.universe_of(1).await, Err(ApiError::Network(_))));
}

#[tokio::test]
async fn rate_limits_are_retried() {
    let server = MockServer::start().await;
    Mock::given(path("/universes/v1/places/1/universe"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(path("/universes/v1/places/1/universe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"universeId": 9})))
        .mount(&server)
        .await;
    assert_eq!(discovery(&server).universe_of(1).await.unwrap(), 9);
}

#[tokio::test]
async fn credentials_do_not_follow_redirects() {
    let server = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(path("/x"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", elsewhere.uri()))
        .mount(&server)
        .await;
    let http = http();
    let request = http.client().get(format!("{}/x", server.uri())).header("x-api-key", "secret");
    assert!(http.send(request, true).await.is_err());
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn oauth_sign_in_and_expiry() {
    let server = MockServer::start().await;
    Mock::given(path("/oauth/v1/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code=THECODE"))
        .and(body_string_contains("code_verifier="))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"access_token": "AT", "refresh_token": "R1"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/oauth/v1/token"))
        .and(body_string_contains("refresh_token=R1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"access_token": "AT", "refresh_token": "R2"})),
        )
        .mount(&server)
        .await;
    Mock::given(path("/oauth/v1/token"))
        .and(body_string_contains("refresh_token=OLD"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
        .mount(&server)
        .await;
    Mock::given(path("/oauth/v1/userinfo"))
        .and(header("authorization", "Bearer AT"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"sub": "156", "preferred_username": "builderman"})),
        )
        .mount(&server)
        .await;

    let oauth = OAuthClient::new(http(), &server.uri(), "CLIENT".into());
    let pending = oauth.begin(0).await.unwrap();
    let query: std::collections::HashMap<_, _> = pending.url.query_pairs().into_owned().collect();
    assert_eq!(query["code_challenge_method"], "S256");
    let browser = async {
        let get = |url: String| async move {
            reqwest::Client::builder().no_proxy().build().unwrap().get(url).send().await
        };
        let callback = query["redirect_uri"].replace("localhost", "127.0.0.1");
        // A forged redirect must neither complete nor abort the sign-in.
        let forged = get(format!("{callback}?code=EVIL&state=wrong")).await.unwrap();
        assert_eq!(forged.status(), 404);
        get(format!("{callback}?code=THECODE&state={}", query["state"])).await.unwrap();
    };
    let (sign_in, ()) = tokio::join!(oauth.finish(pending), browser);
    let sign_in = sign_in.unwrap();
    assert_eq!((sign_in.username.as_str(), sign_in.user_id.as_str()), ("builderman", "156"));

    let renewed = oauth.refresh(&sign_in).await.unwrap();
    assert_eq!(renewed.refresh_token.expose(), "R2", "the replacement token must be returned");
    let old = SignIn { refresh_token: Secret::new("OLD"), ..renewed };
    assert!(matches!(oauth.refresh(&old).await, Err(SignInError::Expired)));
}
