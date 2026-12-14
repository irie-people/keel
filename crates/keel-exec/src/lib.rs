//! keel-exec: process tools for keel: bash, bashoutput, killshell, the macos sandbox and webfetch.
//! Not written yet: docs/HANDOFF.md §4, row 4.
// Process groups and the sandbox need libc calls, so this crate allows `unsafe`
// (the workspace denies `unsafe_op_in_unsafe_fn`).
