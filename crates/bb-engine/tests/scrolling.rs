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

/// A page with a fixed bar (with a button and a frame) at its top.
const BAR: &str = "<!doctype html><style>body{margin:0} #bar{position:fixed;top:0;left:0;width:800px;\
     height:100px;background:rgb(0,0,255)} button{position:absolute;left:0;top:0;width:50px;height:50px}\
     iframe{position:absolute;left:100px;top:10px;width:100px;height:50px;border:0}</style>\
     <div id=bar><button id=b>B</button><iframe srcdoc=\"<!doctype html><style>body{margin:0;background:rgb(255,0,0);\
     height:500px} p{position:fixed;top:0;left:0;width:20px;height:20px;margin:0;background:rgb(0,255,0)}</style><p>\">\
     </iframe></div><div style='height:3000px'></div><p id=out></p>\
     <script>b.onclick = e => { out.textContent += [e.clientY, e.pageY, b.getBoundingClientRect().top,\
     document.elementFromPoint(20, 20).id, document.elementFromPoint(20, 200) == b] + ';'; };</script>";

fn pixel(p: &Page, x: u32, y: u32) -> [u8; 3] {
    let c = p.render(p.scroll_y(), 1.0, VIEW.0 as u32, VIEW.1 as u32);
    let i = ((y * c.w + x) * 4) as usize;
    [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
}

#[test]
fn what_is_fixed_stays_in_view_and_can_be_used() {
    let mut p = page("https://example.test/", BAR, PageConfig::default());
    assert!(p.has_fixed());
    for y in [0.0, 1000.0] {
        p.set_scroll_offset(0.0, y);
        assert_eq!(pixel(&p, 400, 50), [0, 0, 255], "the bar, scrolled by {y}");
        assert_eq!(pixel(&p, 400, 150), [255, 255, 255]);
        assert_eq!(pixel(&p, 150, 50), [255, 0, 0], "the frame in it");
        assert_eq!(pixel(&p, 110, 20), [0, 255, 0], "what is fixed in the frame");
        assert_eq!(p.frame_rects()[0].y, 10.0 + y);
        assert!(p.script_click(20.0, 20.0 + y));
    }
    assert_eq!(text(&p, "out"), "20,20,0,b,false;20,1020,0,b,false;");
    // The frame scrolls under what is fixed in it.
    p.scroll_frame_at(150.0, 1030.0, 200.0);
    assert_eq!(p.frames[0].scroll_y, 200.0);
    assert_eq!(pixel(&p, 110, 20), [0, 255, 0]);
    // Focus doesn't scroll the page to what is in view already; its ring is drawn there.
    script(&mut p, "b.focus({focusVisible: true})");
    assert_eq!(p.take_scroll(), None);
    assert_eq!(p.scroll_y(), 1000.0);
}

#[test]
fn a_fragment_in_a_fixed_box_does_not_scroll_the_page() {
    let html = "<!doctype html><style>#f{position:fixed;top:300px}</style><div style='height:3000px'></div><p id=f>F</p>";
    for scripting in [true, false] {
        let config = PageConfig { scripting, ..Default::default() };
        let mut p = page("https://example.test/#f", html, config);
        assert_eq!(p.take_scroll(), None);
        assert_eq!(p.doc.target(), p.doc.get_element_by_id("f"));
    }
}
