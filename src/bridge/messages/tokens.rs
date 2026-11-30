//! The local input-token estimate `message_start` and `count_tokens` carry.

use crate::bridge::upstream::{ContentPart, FunctionCallOutput, InputItem, UpstreamRequest};

// ---------------------------------------------------------------------------
// Token estimate
// ---------------------------------------------------------------------------

/// What one image costs, as a flat number.
///
/// Anthropic bills an image by its pixel dimensions and Codex by its own
/// tiling, neither of which is knowable from a base64 blob without decoding
/// it. A fixed figure in the right order of magnitude beats decoding a
/// megabyte of PNG to answer a question nobody is billed for.
const IMAGE_TOKENS: u64 = 2_000;

/// Framing charged per input item — role, type and delimiters.
const ITEM_OVERHEAD: u64 = 4;

/// Estimates the input tokens of a translated request.
///
/// Counted over the *translated* body, not the Anthropic one, because that is
/// what upstream will actually charge for: the tool schemas as JSON, the
/// system prompt as a developer message, the tool results as their rendered
/// text.
///
/// No tokeniser. A real BPE table would add a multi-megabyte dependency to
/// answer a question whose two consumers are a progress meter and a
/// compact-now decision; four bytes per token is within a few percent of
/// `o200k` on English prose and code, and it is measured against the capture
/// in this file's tests.
pub(crate) fn estimate_input_tokens(request: &UpstreamRequest) -> u64 {
    let mut total = approximate_tokens(&request.model);
    if let Some(instructions) = &request.instructions {
        total += approximate_tokens(instructions);
    }
    for item in &request.input {
        total += ITEM_OVERHEAD;
        total += match item {
            InputItem::AdditionalTools { tools, .. } => tools
                .iter()
                .map(|tool| approximate_tokens(&serde_json::to_string(tool).unwrap_or_default()))
                .sum(),
            InputItem::Message { content, .. } => content.iter().map(part_tokens).sum(),
            InputItem::FunctionCall {
                name, arguments, ..
            } => approximate_tokens(name) + approximate_tokens(arguments),
            InputItem::FunctionCallOutput { output, .. } => match output {
                FunctionCallOutput::Text(text) => approximate_tokens(text),
                FunctionCallOutput::Parts(parts) => parts.iter().map(part_tokens).sum(),
            },
            // Encrypted reasoning is base64 of a payload the model expands
            // again; four bytes of base64 per three of content, and the
            // envelope is fixed overhead worth subtracting.
            InputItem::Reasoning {
                encrypted_content, ..
            } => (encrypted_content.len() as u64 * 3 / 4).saturating_sub(650) / 4,
        };
    }
    total.max(1)
}

fn part_tokens(part: &ContentPart) -> u64 {
    match part {
        ContentPart::InputText { text } | ContentPart::OutputText { text } => {
            approximate_tokens(text)
        }
        ContentPart::InputImage { .. } => IMAGE_TOKENS,
    }
}

/// Bytes, not characters, divided by four.
///
/// Bytes because it degrades in the right direction outside English: a CJK
/// character is three UTF-8 bytes and close to one token, so bytes/4
/// under-counts it by a quarter where characters/4 would under-count it
/// fourfold.
fn approximate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::captured_request;
    use super::super::to_upstream;
    use super::*;

    #[test]
    fn the_local_estimate_lands_near_the_figure_the_working_bridge_sent() {
        let built = to_upstream(&captured_request("messages-tool-call-streaming"), None).unwrap();
        let estimate = estimate_input_tokens(&built);
        // The capture's bridge tokenised with o200k and got 73. This one counts
        // bytes; the test exists to catch an estimator that has drifted into
        // uselessness, not to pin a number no client reads as exact.
        assert!(
            (60..=90).contains(&estimate),
            "estimated {estimate} against the captured 73"
        );
    }

    #[test]
    fn count_tokens_answers_from_the_body_alone() {
        let built = to_upstream(&captured_request("messages-count-tokens"), None).unwrap();
        let estimate = estimate_input_tokens(&built);
        assert!(estimate >= 1);
        // "hello" plus the model name plus one item's framing: small, but a
        // count of zero would tell Claude Code the context is empty.
        assert!(estimate < 20, "estimated {estimate} for a five-byte turn");
    }
}
