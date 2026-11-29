//! Subresource Integrity §3.3: strongest understood metadata verifies bytes.

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Algorithm {
    Sha256,
    Sha384,
    Sha512,
}

fn expression(token: &str) -> Option<(Algorithm, &str)> {
    let expression = token.split_once('?').map_or(token, |(expression, _)| expression);
    let (algorithm, digest) = expression.split_once('-').unwrap_or((expression, ""));
    Some((
        match algorithm {
            "sha256" => Algorithm::Sha256,
            "sha384" => Algorithm::Sha384,
            "sha512" => Algorithm::Sha512,
            _ => return None,
        },
        digest,
    ))
}

fn tokens(metadata: &str) -> impl Iterator<Item = &str> {
    // Infra's ASCII whitespace, not Unicode whitespace.
    metadata.split(['\t', '\n', '\u{c}', '\r', ' '])
}

/// SRI §§3.3.2–3.3.4: ignore unknown algorithms, choose the strongest understood
/// algorithm, and accept any matching digest at that strength. An invalid
/// stronger digest must not fall back to a weaker matching one.
pub fn matches(bytes: &[u8], metadata: &str) -> bool {
    let Some(strongest) = tokens(metadata).filter_map(expression).map(|(algorithm, _)| algorithm).max()
    else {
        return true;
    };
    let actual = match strongest {
        Algorithm::Sha256 => bb_crypto::sha256(bytes).to_vec(),
        Algorithm::Sha384 => bb_crypto::sha384(bytes).to_vec(),
        Algorithm::Sha512 => bb_crypto::sha512(bytes).to_vec(),
    };
    tokens(metadata).filter_map(expression).any(|(algorithm, encoded)| {
        if algorithm != strongest || encoded.len() > 88 {
            return false;
        }
        // SRI hash expressions accept base64url and omitted padding too.
        // Split at the algorithm's first '-' only: '-' is a digest character.
        let encoded = encoded.replace('-', "+").replace('_', "/");
        let Some(expected) = crate::window::base64_decode(&encoded) else { return false };
        expected.len() == actual.len()
            && expected.iter().zip(&actual).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata() -> [String; 3] {
        [
            format!("sha256-{}", crate::window::base64_encode(&bb_crypto::sha256(b"abc"))),
            format!("sha384-{}", crate::window::base64_encode(&bb_crypto::sha384(b"abc"))),
            format!("sha512-{}", crate::window::base64_encode(&bb_crypto::sha512(b"abc"))),
        ]
    }

    #[test]
    fn strongest_supported_algorithm_controls_matching() {
        let [weak, middle, strong] = metadata();
        for expression in [&weak, &middle, &strong] {
            assert!(matches(b"abc", expression));
            assert!(!matches(b"changed", expression));
        }
        assert!(matches(b"abc", &format!("sha256-invalid {middle}")));
        assert!(!matches(b"abc", &format!("{weak} sha512-invalid")));
        assert!(matches(b"abc", &format!("sha512-invalid {strong}")));
        assert!(!matches(b"abc", &format!("{weak} sha512")));
        assert!(matches(b"abc", "unknown-anything unsupported sha999-value"));
    }

    #[test]
    fn url_alphabet_padding_options_and_ascii_whitespace_are_supported() {
        for expression in metadata() {
            let (name, digest) = expression.split_once('-').unwrap();
            let url = digest.replace('+', "-").replace('/', "_");
            assert!(matches(b"abc", &format!("{name}-{url}")));
            assert!(matches(b"abc", &format!("{name}-{}", url.trim_end_matches('='))));
            assert!(matches(b"abc", &format!("\t\n{expression}?unrecognized?option\r\u{c}")));
        }
        assert!(!matches(b"abc", &format!("{}\u{a0}ignored", metadata()[0])));
        assert!(!matches(b"abc", "sha512-$$$$"));
        assert!(!matches(b"abc", "sha512-"));
    }

    #[test]
    fn randomized_metadata_never_panics() {
        let mut seed = 719u64;
        for _ in 0..3000 {
            let mut text = "sha512-".to_string();
            for _ in 0..64 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                text.push(char::from_u32((seed % 0x110000) as u32).unwrap_or('\u{fffd}'));
            }
            let _ = matches(b"untrusted bytes", &text);
        }
    }
}
