//! Hearing that a server's tools changed.

use super::super::server::RELIST_GAP;
use super::*;

/// Wait for the server to offer `count` tools.
async fn offers(server: &Server, count: usize) {
    let mut state = server.state.subscribe();
    state.wait_for(|s| s.tools.len() == count).await.unwrap();
}

#[tokio::test]
async fn changed_tools_are_listed_again() {
    // An older server just says so.
    let mut lists = 0;
    let config = McpServerConfig::default();
    let (server, far, _heard) =
        start(
            config,
            ClientOptions::default(),
            move |method, _| match method {
                "initialize" => initialized(LATEST),
                "tools/list" => {
                    lists += 1;
                    let tools: Vec<Value> =
                        (0..lists).map(|n| tool(&format!("t{n}"), "")).collect();
                    Reply::Result(json!({"tools": tools}))
                }
                _ => unknown(),
            },
        )
        .await;
    assert_eq!(server.status().tools, 1);
    far.notify("notifications/tools/list_changed", Value::Null)
        .unwrap();
    offers(&server, 2).await;
}

#[tokio::test]
async fn a_modern_server_is_asked_for_its_notices() {
    let mut lists = 0;
    let config = McpServerConfig::default();
    let (server, far, mut heard) =
        start(
            config,
            ClientOptions::default(),
            move |method, _| match method {
                "server/discover" => discovered(true),
                "subscriptions/listen" => Reply::Silence,
                "tools/list" => {
                    lists += 1;
                    let tools: Vec<Value> =
                        (0..lists).map(|n| tool(&format!("t{n}"), "")).collect();
                    Reply::Result(json!({"tools": tools}))
                }
                _ => unknown(),
            },
        )
        .await;
    let asked = loop {
        let (method, params) = heard.recv().await.unwrap();
        if method == "subscriptions/listen" {
            break params;
        }
    };
    assert_eq!(asked["notifications"], json!({"toolsListChanged": true}));
    far.notify("notifications/tools/list_changed", json!({}))
        .unwrap();
    offers(&server, 2).await;
}

#[tokio::test(start_paused = true)]
async fn a_server_that_always_says_its_tools_changed_is_asked_with_pauses() {
    let config = McpServerConfig::default();
    let (server, far, mut heard) =
        start(config, ClientOptions::default(), |method, _| match method {
            "initialize" => initialized(LATEST),
            "tools/list" => Reply::Result(json!({"tools": []})),
            _ => unknown(),
        })
        .await;
    let mut listed = Vec::new();
    while listed.len() < 4 {
        if heard.recv().await.unwrap().0 == "tools/list" {
            listed.push(tokio::time::Instant::now());
            far.notify("notifications/tools/list_changed", Value::Null)
                .unwrap();
        }
    }
    assert_eq!(server.status().state, ServerState::Ready);
    // The first change is read at once, and the rest wait their turn.
    let gaps: Vec<Duration> = listed.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(gaps, [Duration::ZERO, RELIST_GAP, RELIST_GAP]);
}
