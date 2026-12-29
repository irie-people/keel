//! What is refused before anything is sent, and what the prompt shows.

use super::super::WebFetchTool;
use super::super::address::refusal;
use super::fetch_with;
use keel_core::{Tool, ToolError};
use serde_json::json;
use std::net::IpAddr;

#[tokio::test]
async fn credentials_and_other_schemes_are_refused() {
    let tool = WebFetchTool::new(false);
    for url in [
        "http://alice:secret@example.com/",
        "https://alice@example.com/",
        "file:///etc/hosts",
        "ftp://example.com/",
        "not a url",
    ] {
        let result = fetch_with(&tool, json!({ "url": url })).await;
        assert!(
            matches!(result, Err(ToolError::InvalidInput(_))),
            "{url}: {result:?}"
        );
    }
}

#[test]
fn the_address_check() {
    let refused = [
        "0.0.0.0",
        "0.1.2.3",
        "127.0.0.1",
        "127.255.255.254",
        "10.1.2.3",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "100.127.255.255",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "168.63.129.16",
        "::ffff:168.63.129.16",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "::",
        "::1",
        "::127.0.0.1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:100.64.0.1",
        "64:ff9b::a00:1",
        "64:ff9b:1::1",
        "100::1",
        "fc00::1",
        "fd00:ec2::254",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        "2001::1",
        "2001:db8::1",
        "2002:7f00:1::1",
        "3fff::1",
        "5f00::1",
    ];
    for ip in refused {
        let parsed: IpAddr = ip.parse().expect("ip");
        assert!(refusal(parsed, false).is_some(), "{ip} was allowed");
    }
    let allowed = [
        "1.1.1.1",
        "93.184.215.14",
        "100.63.255.255",
        "100.128.0.1",
        "172.32.0.1",
        "169.253.0.1",
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
        "::ffff:93.184.215.14",
        "64:ff9b::5db8:d70e",
    ];
    for ip in allowed {
        let parsed: IpAddr = ip.parse().expect("ip");
        assert_eq!(refusal(parsed, false), None, "{ip}");
    }
    // Allowing this machine opens loopback alone.
    for ip in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
        assert_eq!(refusal(ip.parse().expect("ip"), true), None, "{ip}");
    }
    for ip in ["10.0.0.1", "169.254.169.254", "0.0.0.0", "::"] {
        assert!(refusal(ip.parse().expect("ip"), true).is_some(), "{ip}");
    }
}

#[test]
fn the_permission_prompt_shows_the_parsed_host_first_and_whole() {
    let tool = WebFetchTool::new(false);
    let host = format!("docs.example.com.{}.attacker.example", "a".repeat(60));
    let url = format!("https://{host}/{}?q=1", "b".repeat(200));
    let shown = tool.describe(&json!({ "url": url }));
    assert!(
        shown.starts_with(&format!("WebFetch {host} (https) /bbb")),
        "{shown}"
    );
    assert!(shown.ends_with("… [125 more characters]"), "{shown}");
    let shown = tool.describe(&json!({ "url": "https://docs.example.com\n.attacker.example/" }));
    assert!(
        shown.contains("docs.example.com.attacker.example") && !shown.contains('\n'),
        "{shown:?}"
    );
    let shown = tool.describe(&json!({ "url": "http://b\u{fc}cher.example:8080/" }));
    assert_eq!(shown, "WebFetch xn--bcher-kva.example:8080 (http) /");
}

#[tokio::test]
async fn a_url_with_a_control_character_is_refused() {
    let tool = WebFetchTool::new(false);
    for url in [
        "https://example.com\n.attacker.example/",
        "https://exa\tmple.com/",
        "https://example.com/\u{1b}[2K",
    ] {
        let result = fetch_with(&tool, json!({ "url": url })).await;
        assert!(
            matches!(&result, Err(ToolError::InvalidInput(m)) if m.contains("control")),
            "{url:?}: {result:?}"
        );
    }
}

#[tokio::test]
async fn a_host_no_name_can_have_is_refused_and_said_so() {
    let url = format!("https://{}example.com/", "a.".repeat(200));
    let tool = WebFetchTool::new(false);
    assert_eq!(
        tool.describe(&json!({ "url": url })),
        "WebFetch (will be refused: a host name of 411 characters)"
    );
    let result = fetch_with(&tool, json!({ "url": url })).await;
    assert!(
        matches!(&result, Err(ToolError::InvalidInput(m)) if m.contains("over 253 characters")),
        "{result:?}"
    );
}
