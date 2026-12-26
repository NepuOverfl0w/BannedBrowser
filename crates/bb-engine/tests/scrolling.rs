//! Scrolling the viewport with scripts, fragments and session history: the page and whoever
//! shows it agree on where it is.
use bb_engine::{new_client, Landing, Page, PageConfig};
use bb_url::Url;

const VIEW: (f32, f32) = (800.0, 600.0);

fn page(url: &str, html: &str, config: PageConfig) -> Page {
    let config = PageConfig { viewport: VIEW, ..config };
    Page::from_html(&new_client(Vec::new()), html, &Url::parse(url).unwrap(), config, 200, false)
}

fn text(p: &Page, id: &str) -> String {
    p.doc.text_content(p.doc.get_element_by_id(id).unwrap())
}

/// A page whose #there is 2,000 px down, 1,000 px before its end, and which logs its scroll events.
const LONG: &str = "<!doctype html><style>body{margin:0} :target{color:rgb(1,2,3)} p{margin:0}</style>\
     <p id=log style='position:absolute'></p><p id=out style='position:absolute'></p><div style='height:2000px'></div><h1 id=there style='margin:0'>There</h1>\
     <div style='height:1000px'></div><script>var log = [];\
     for (const t of ['scroll', 'scrollend']) document.addEventListener(t, () => {\
     log.push(t + scrollY); document.getElementById('log').textContent = log.join(' '); });</script>";

fn script(p: &mut Page, src: &str) {
    p.with_window(|w| {
        w.run_script(src);
        w.run_animation_frames();
    });
}

#[test]
fn a_page_lands_at_its_fragment() {
    let mut p = page("https://example.test/#there", LONG, PageConfig::default());
    assert_eq!(p.take_scroll(), Some(2000.0));
    assert_eq!(p.take_scroll(), None, "told only once");
    let n = p.doc.get_element_by_id("there").unwrap();
    assert_eq!(p.doc.target(), Some(n));
    script(&mut p, "document.getElementById('out').textContent = getComputedStyle(there).color + there.getBoundingClientRect().top");
    assert_eq!(text(&p, "out"), "rgb(1, 2, 3)0");
}

#[test]
fn a_page_returns_to_where_it_was_unless_it_sees_to_that_itself() {
    let at = |landing| {
        page("https://example.test/#there", LONG, PageConfig { landing, ..Default::default() }).take_scroll()
    };
    assert_eq!(at(Landing::Restore(120.0)), Some(120.0));
    assert_eq!(at(Landing::Stay), None);
}

#[test]
fn a_page_without_scripts_lands_too() {
    let config = PageConfig { scripting: false, ..Default::default() };
    let mut p = page("https://example.test/#there", LONG, config);
    assert_eq!(p.take_scroll(), Some(2000.0));
    let n = p.doc.get_element_by_id("there").unwrap();
    assert_eq!(p.doc.target(), Some(n));
}

#[test]
fn scripts_and_the_user_scroll_the_same_viewport() {
    let mut p = page("https://example.test/", LONG, PageConfig::default());
    assert_eq!(p.take_scroll(), None);
    script(&mut p, "scrollTo(0, 300)");
    assert_eq!(p.take_scroll(), Some(300.0));
    assert_eq!(text(&p, "log"), "scroll300 scrollend300");
    // The user goes on from there, which the page hears of.
    p.set_scroll_offset(0.0, 450.0);
    assert_eq!(p.take_scroll(), None);
    script(&mut p, "");
    assert_eq!(text(&p, "log"), "scroll300 scrollend300 scroll450");
    // No further than the page's end.
    script(&mut p, "scrollTo(0, 1e9)");
    let end = p.max_scroll();
    assert!(end > 2400.0);
    assert_eq!(p.take_scroll(), Some(end));
}

#[test]
fn a_frame_scrolls_by_itself() {
    let framed = "<!doctype html><body style='margin:0'><iframe id=f style='border:0' width=300 height=200 \
         srcdoc=\"<!doctype html><body style='margin:0'><div style='height:900px'></div><p id=low>low\"></iframe>";
    let mut p = page("https://example.test/", framed, PageConfig::default());
    script(&mut p, "f.contentWindow.scrollTo(0, 250)");
    assert_eq!(p.frames[0].scroll_y, 250.0);
    assert_eq!(p.take_scroll(), None);
}

#[test]
fn focus_in_a_frame_scrolls_the_pages_around_it() {
    let framed = "<!doctype html><body style='margin:0'><div style='height:2000px'></div>\
         <iframe id=f style='border:0' width=300 height=200 \
         srcdoc=\"<!doctype html><body style='margin:0'><div style='height:900px'></div><input id=low>\"></iframe>\
         <div style='height:2000px'></div>";
    let mut p = page("https://example.test/", framed, PageConfig::default());
    script(&mut p, "f.contentDocument.getElementById('low').focus({ preventScroll: true })");
    assert_eq!((p.frames[0].scroll_y, p.take_scroll()), (0.0, None));
    script(
        &mut p,
        "f.contentDocument.getElementById('low').blur(); f.contentDocument.getElementById('low').focus()",
    );
    assert!(p.frames[0].scroll_y > 600.0);
    let y = p.take_scroll().expect("the page scrolls to the frame");
    assert!(y > 1400.0 && y < 2200.0, "{y}");
}
