//! Fetch §2.9 "Port blocking", shared by network and Web API request paths.

/// Whether Fetch must block an HTTP(S) URL before contacting a server.
pub fn is_bad_port(url: &crate::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    matches!(
        url.port(),
        Some(
            0 | 1
                | 7
                | 9
                | 11
                | 13
                | 15
                | 17
                | 19
                | 20
                | 21
                | 22
                | 23
                | 25
                | 37
                | 42
                | 43
                | 53
                | 69
                | 77
                | 79
                | 87
                | 95
                | 101
                | 102
                | 103
                | 104
                | 109
                | 110
                | 111
                | 113
                | 115
                | 117
                | 119
                | 123
                | 135
                | 137
                | 139
                | 143
                | 161
                | 179
                | 389
                | 427
                | 465
                | 512
                | 513
                | 514
                | 515
                | 526
                | 530
                | 531
                | 532
                | 540
                | 548
                | 554
                | 556
                | 563
                | 587
                | 601
                | 636
                | 989
                | 990
                | 993
                | 995
                | 1719
                | 1720
                | 1723
                | 2049
                | 3659
                | 4045
                | 4190
                | 5060
                | 5061
                | 6000
                | 6566
                | 6665
                | 6666
                | 6667
                | 6668
                | 6669
                | 6679
                | 6697
                | 10080
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_is_scheme_and_effective_port_sensitive() {
        for scheme in ["http", "https"] {
            for port in [0, 21, 25, 6667, 10080] {
                assert!(is_bad_port(
                    &crate::Url::parse(&format!("{scheme}://example.test:{port}/")).unwrap()
                ));
            }
            for port in [80, 443, 8000, 65535] {
                assert!(!is_bad_port(
                    &crate::Url::parse(&format!("{scheme}://example.test:{port}/")).unwrap()
                ));
            }
        }
        assert!(!is_bad_port(&crate::Url::parse("ftp://example.test:21/").unwrap()));
    }
}
