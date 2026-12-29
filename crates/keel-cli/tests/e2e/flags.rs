//! `--no-sandbox` does what it says.

#![cfg_attr(not(target_os = "macos"), allow(unused_imports))]

use crate::lab::Lab;
use crate::model::{call_id, tool_names, tool_result};
use serde_json::json;

/// Auto mode runs a sandboxed command unasked. Without the sandbox each one
/// needs a yes, which print mode cannot give. Only macOS has a sandbox here.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn no_sandbox_makes_each_command_need_a_yes() {
    for (flags, sandboxed) in [(&["-p"][..], true), (&["-p", "--no-sandbox"][..], false)] {
        let lab = Lab::new().await;
        lab.model.call("Bash", json!({"command": "touch made.txt"}));
        lab.model.text("Done.");
        let mut args = flags.to_vec();
        args.push("make a file");
        let run = lab.run(&args).await.ok();
        assert_eq!(lab.path("made.txt").exists(), sandboxed, "{run:#?}");

        let requests = lab.model.requests();
        let result = tool_result(&requests[1], &call_id(0, 0));
        assert_eq!(
            result.contains("no one is at the terminal"),
            !sandboxed,
            "{result}"
        );
        let bash = requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == "Bash")
            .unwrap_or_else(|| panic!("{:?}", tool_names(&requests[0])));
        let way_out = &bash["function"]["parameters"]["properties"]["unsandboxed"];
        assert_eq!(way_out.is_object(), sandboxed, "{bash}");
    }
}
