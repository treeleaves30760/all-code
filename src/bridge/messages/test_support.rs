//! Fixtures the `messages` submodules' tests share.

use super::MessagesRequest;
use crate::bridge::fixtures::Case;

/// The captured turn's client request, as a [`MessagesRequest`].
pub(super) fn captured_request(case: &str) -> MessagesRequest {
    serde_json::from_value(Case::load(case).client_request()).expect("the capture parses")
}
