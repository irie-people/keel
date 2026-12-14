//! The `keel` binary: the composition root that wires the crates together.
//! Not wired yet: docs/HANDOFF.md §4, the "lead" row.
#![forbid(unsafe_code)]

fn main() {
    println!("keel {} (not wired yet)", keel_core::VERSION);
}
