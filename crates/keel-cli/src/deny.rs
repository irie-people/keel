//! The answer to a permission question when no one is there to ask: print
//! mode, a pipe, `keel rewind`.

use keel_core::async_trait;
use keel_core::permission::{Approval, Approver, PermissionRequest};

/// Denies every question, and tells the model what to do in its place.
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn ask(&self, _request: &PermissionRequest) -> Approval {
        Approval::Deny {
            feedback: "no one is at the terminal to allow this; do what the permission mode \
                       allows without asking, or say what you would have done"
                .to_string(),
        }
    }
}
