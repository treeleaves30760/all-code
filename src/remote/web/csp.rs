//! The page's content-security policy, and the hashes that let a mod's
//! script run under it.

use base64::Engine;
use sha2::{Digest, Sha256};

/// `'sha256-…'`, the CSP source expression for an inline script.
pub(crate) fn csp_hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// The page's content-security policy, with the given extra script sources.
pub(crate) fn content_security_policy(script_hashes: &[String]) -> String {
    let mut script = String::from("'self'");
    if !script_hashes.is_empty() {
        // The first characters of a refused inline script reach the page's
        // violation event, which is how it says which mod was blocked.
        script.push_str(" 'report-sample'");
    }
    for hash in script_hashes {
        script.push(' ');
        script.push_str(hash);
    }
    format!(
        "default-src 'self'; script-src {script}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; \
         base-uri 'none'; form-action 'none'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_lists_each_hash() {
        assert!(content_security_policy(&[]).contains("font-src 'self' data:;"));
        let policy = content_security_policy(&[csp_hash("a")]);
        assert!(policy.contains("script-src 'self' 'report-sample' 'sha256-"));
        assert!(!content_security_policy(&[]).contains("report-sample"));
        assert!(policy.contains("frame-ancestors 'none'"));
    }
}
