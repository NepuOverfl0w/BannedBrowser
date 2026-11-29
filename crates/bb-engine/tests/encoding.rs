//! HTML §2.1.6: scripts observe the byte stream's encoding, not the decoded string's.
use bb_engine::{new_client, Page, PageConfig};
use bb_url::Url;

#[test]
fn navigation_retains_the_encoding_before_parser_scripts_execute() {
    let url = Url::parse(
        "data:text/html;charset=windows-1252,%3C!doctype%20html%3E%3Cp%20id=out%3E%80%3C/p%3E%3Cscript%3Edocument.title=document.characterSet+'%20'+document.charset+'%20'+document.inputEncoding%3C/script%3E",
    ).unwrap();
    for scripting in [true, false] {
        let page = Page::load(&new_client(Vec::new()), &url, PageConfig { scripting, ..Default::default() });
        assert_eq!(page.doc.encoding, encoding_rs::WINDOWS_1252);
        assert_eq!(page.encoding, encoding_rs::WINDOWS_1252);
        let out = page.doc.get_element_by_id("out").unwrap();
        assert_eq!(page.doc.text_content(out), "€");
        if scripting {
            assert_eq!(page.title, "windows-1252 windows-1252 windows-1252");
        }
    }
}

#[test]
fn frame_decoding_sniffs_meta_and_retains_encoding_for_child_scripts() {
    let page = Page::from_html(
        &new_client(Vec::new()),
        "<!doctype html><iframe src='data:text/html,%3C!doctype%20html%3E%3Cmeta%20charset=shift_jis%3E%3Cp%20id=out%3E%82%A0%3C/p%3E%3Cscript%3Edocument.title=document.characterSet%3C/script%3E'></iframe>",
        &Url::parse("https://example.test/").unwrap(),
        PageConfig::default(), 200, true,
    );
    let frame = &page.frames[0].page;
    assert_eq!(frame.doc.encoding, encoding_rs::SHIFT_JIS);
    assert_eq!(frame.encoding, encoding_rs::SHIFT_JIS);
    assert_eq!(frame.title, "Shift_JIS");
    let out = frame.doc.get_element_by_id("out").unwrap();
    assert_eq!(frame.doc.text_content(out), "あ");
}
