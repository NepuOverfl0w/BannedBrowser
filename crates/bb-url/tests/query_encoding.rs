//! URL §4.4 query state and §1.3 percent-encode after encoding.
use bb_url::Url;

#[test]
fn legacy_override_applies_only_to_special_queries() {
    let url =
        Url::parse_with_base_and_encoding("https://example.test/あ?あ#あ", None, encoding_rs::SHIFT_JIS)
            .unwrap();
    assert_eq!(url.href(), "https://example.test/%E3%81%82?%82%A0#%E3%81%82");
    for scheme in ["ws", "wss", "custom"] {
        let url = Url::parse_with_base_and_encoding(
            &format!("{scheme}://example.test/?あ"),
            None,
            encoding_rs::SHIFT_JIS,
        )
        .unwrap();
        assert_eq!(url.search(), "?%E3%81%82");
    }
    let base = Url::parse("https://example.test/a").unwrap();
    let url = Url::parse_with_base_and_encoding("?あ", Some(&base), encoding_rs::SHIFT_JIS).unwrap();
    assert_eq!(url.search(), "?%82%A0");
}

#[test]
fn unencodable_scalars_are_escaped_without_altering_literal_references() {
    let mut url = Url::parse("https://example.test/").unwrap();
    url.set_search_with_encoding("💙&&#128153;", encoding_rs::WINDOWS_1252);
    assert_eq!(url.search(), "?%26%23128153%3B&&%23128153;");
    let url = Url::parse_with_base_and_encoding(
        "https://example.test/?💙&%23128153;",
        None,
        encoding_rs::WINDOWS_1252,
    )
    .unwrap();
    assert_eq!(url.search(), "?%26%23128153%3B&%23128153;");
}

#[test]
fn stateful_encodings_flush_and_utf16_uses_utf8_output() {
    let url =
        Url::parse_with_base_and_encoding("https://example.test/?あいう", None, encoding_rs::ISO_2022_JP)
            .unwrap();
    assert_eq!(url.search(), "?%1B$B$%22$$$&%1B(B");
    let url =
        Url::parse_with_base_and_encoding("https://example.test/?あ", None, encoding_rs::UTF_16LE).unwrap();
    assert_eq!(url.search(), "?%E3%81%82");
}

#[test]
fn search_setters_keep_the_js_url_default_and_allow_html_override() {
    let mut url = Url::parse("https://example.test/").unwrap();
    url.set_search_with_encoding("あ#'", encoding_rs::SHIFT_JIS);
    assert_eq!(url.search(), "?%82%A0%23%27");
    url.set_search("あ");
    assert_eq!(url.search(), "?%E3%81%82");
}
