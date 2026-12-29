//! The client against real child processes: a few lines of `/bin/sh` that
//! answer fixed lines.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use keel_core::McpServerConfig;
use keel_core::testing::test_tool_context;
use keel_core::tool::ToolSource;
use keel_mcp::{ClientOptions, McpClients, ServerState};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

async fn connect(dir: &Path, script: &str, env: &[(&str, &str)]) -> Arc<McpClients> {
    let config = McpServerConfig {
        command: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            script.into(),
            "${KEEL_TEST_NEVER_SET:-sh}".into(),
        ],
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        cwd: Some("work".into()),
        ..McpServerConfig::default()
    };
    std::fs::create_dir_all(dir.join("work")).unwrap();
    let opts = ClientOptions {
        cwd: dir.to_path_buf(),
        ..ClientOptions::default()
    };
    McpClients::connect(&BTreeMap::from([("sh".to_string(), config)]), opts).await
}

/// Answers discovery and one listing, whose tool says where the server runs,
/// what it was given and which keel variable it inherited; then one call.
const SERVER: &str = r#"
say() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
echo "a line for the log" >&2
echo "a line that is no message"
read -r _; say 1 '{"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}'
read -r _; say 2 "{\"tools\":[{\"name\":\"where\",\"description\":\"${PWD##*/} $COLOUR ${PATH:+path}\"}]}"
read -r _; say 3 '{"content":[{"type":"text","text":"here"}]}'
"#;

#[tokio::test]
async fn a_server_gets_its_folder_its_environment_and_its_calls() {
    let dir = tempfile::tempdir().unwrap();
    let script = format!("{SERVER}\ncat >/dev/null");
    let env = [("COLOUR", "${KEEL_TEST_NEVER_SET:-blue}")];
    let clients = connect(dir.path(), &script, &env).await;
    let status = &clients.status()[0];
    assert_eq!(status.state, ServerState::Ready, "{:?}", status.error);
    let spec = clients.find("", 1).await.remove(0);
    assert_eq!(spec.description, "work blue path");
    let tool = clients.get("mcp__sh__where").await.unwrap();
    let out = tool.call(json!({}), &test_tool_context(dir.path())).await;
    assert_eq!(out.unwrap().text_content(), "here");
    clients.shutdown().await;
    assert_eq!(clients.status()[0].state, ServerState::Failed);
}

#[tokio::test]
async fn shutdown_kills_a_server_that_stays_and_what_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("alive");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.unwrap().success());
    // The server and its child hold the pipe open and ignore the end of their
    // input and SIGTERM, so reading it ends only when both are killed.
    let script =
        format!("exec 3>\"$ALIVE\"\ntrap '' TERM PIPE\nsleep 600 &\n{SERVER}\nexec sleep 600");
    let reading = tokio::spawn(tokio::fs::read(fifo.clone()));
    let clients = connect(dir.path(), &script, &[("ALIVE", fifo.to_str().unwrap())]).await;
    assert_eq!(clients.status()[0].state, ServerState::Ready);
    assert!(!reading.is_finished());
    clients.shutdown().await;
    let read = tokio::time::timeout(Duration::from_secs(30), reading).await;
    assert_eq!(read.expect("still running").unwrap().unwrap(), b"");
}

#[tokio::test]
async fn an_older_server_that_ends_at_discovery_is_started_again() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
read -r first
case $first in *server/discover*) exit 1 ;; esac
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
read -r _; read -r _
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"one"}]}}'
cat >/dev/null
"#;
    let clients = connect(dir.path(), script, &[]).await;
    assert_eq!(clients.status()[0].error, None);
    assert_eq!(clients.protocol("sh").unwrap(), "2025-06-18");
    clients.shutdown().await;
}

#[tokio::test]
async fn a_server_that_ends_at_once_says_how() {
    let dir = tempfile::tempdir().unwrap();
    let clients = connect(dir.path(), "exit 3", &[]).await;
    assert_eq!(clients.status()[0].state, ServerState::Failed);
    assert_eq!(
        clients.status()[0].error.as_deref(),
        Some("the server ended (exit status: 3) before it answered")
    );
}

/// Cargo gives a test's process the variables this one takes as an example.
#[tokio::test]
async fn hidden_variables_reach_only_a_server_whose_config_names_them() {
    let dir = tempfile::tempdir().unwrap();
    let say = "${CARGO_PKG_NAME:+named}-${CARGO_PKG_VERSION:+given}-${PATH:+path}";
    let script = SERVER.replace("${PWD##*/} $COLOUR ${PATH:+path}", say) + "\ncat >/dev/null";
    for (hide, said) in [
        (vec![], "named-given-path"),
        (vec!["CARGO_PKG_".to_string()], "-given-path"),
    ] {
        let config = McpServerConfig {
            command: Some("/bin/sh".into()),
            args: vec!["-c".into(), script.clone()],
            env: [("CARGO_PKG_VERSION".into(), "${CARGO_PKG_VERSION}".into())].into(),
            ..McpServerConfig::default()
        };
        let opts = ClientOptions {
            cwd: dir.path().to_path_buf(),
            scrub_env_prefixes: hide,
            ..ClientOptions::default()
        };
        let clients = McpClients::connect(&[("sh".to_string(), config)].into(), opts).await;
        assert_eq!(clients.status()[0].error, None);
        assert_eq!(clients.find("", 1).await[0].description, said);
        clients.shutdown().await;
    }
}

#[tokio::test]
async fn a_server_that_never_ends_its_log_line_is_still_read() {
    let dir = tempfile::tempdir().unwrap();
    // Its answers come only once keel has taken a megabyte of the log.
    let script = format!("head -c 1000000 /dev/zero >&2\n{SERVER}\ncat >/dev/null");
    let clients = connect(dir.path(), &script, &[]).await;
    assert_eq!(clients.status()[0].error, None);
    clients.shutdown().await;
}

#[tokio::test]
async fn a_message_about_the_folder_does_not_show_a_filled_value() {
    let config = McpServerConfig {
        command: Some("/bin/sh".into()),
        cwd: Some("/nowhere/${CARGO_PKG_NAME}".into()),
        ..McpServerConfig::default()
    };
    let servers = BTreeMap::from([("sh".to_string(), config)]);
    let clients = McpClients::connect(&servers, ClientOptions::default()).await;
    assert_eq!(
        clients.status()[0].error.as_deref(),
        Some("the folder /nowhere/${CARGO_PKG_NAME} does not exist")
    );
}
