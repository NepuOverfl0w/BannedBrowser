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
    p.scroll_at(150.0, 1030.0, 0.0, 200.0);
    assert_eq!(p.frames[0].scroll_y, 200.0);
    assert_eq!(pixel(&p, 110, 20), [0, 255, 0]);
    // Focus doesn't scroll the page to what is in view already; its ring is drawn there.
    script(&mut p, "b.focus({focusVisible: true})");
    assert_eq!(p.take_scroll(), None);
    assert_eq!(p.scroll_y(), 1000.0);
}

/// A page with a sticky heading in each of two sections, and a frame that has one.
const SECTIONS: &str = "<!doctype html><style>body,h2{margin:0} section{height:1000px} h2{position:sticky;top:10px;\
     height:40px;background:rgb(0,0,255)} #two h2{background:rgb(0,255,0)} iframe{border:0;display:block}</style>\
     <div style='height:100px'></div><section id=one><h2 id=a>A</h2></section><section id=two><h2 id=b>B</h2></section>\
     <iframe id=f width=300 height=200 srcdoc=\"<!doctype html><body style='margin:0'><p style='position:sticky;top:0;\
     margin:0;height:20px;background:rgb(255,0,0)'></p><div style='height:900px'></div>\"></iframe>\
     <div style='height:2000px'></div><p id=out></p><script>\
     a.onclick = e => { out.textContent += [e.clientY, a.getBoundingClientRect().top, a.offsetTop,\
     document.elementFromPoint(400, 20).id, one.getBoundingClientRect().top] + ';'; };</script>";

#[test]
fn what_is_sticky_stays_in_view_and_can_be_used() {
    const BLUE: [u8; 3] = [0, 0, 255];
    const GREEN: [u8; 3] = [0, 255, 0];
    const WHITE: [u8; 3] = [255; 3];
    let mut p = page("https://example.test/", SECTIONS, PageConfig::default());
    assert!(p.has_fixed(), "the shell mustn't shift an old picture of it");
    let all = p.max_scroll();
    // The first goes along with the end of its section, where the second takes its place.
    for (y, want) in
        [(0.0, [WHITE, WHITE]), (90.0, [BLUE, WHITE]), (500.0, [BLUE, WHITE]), (1070.0, [BLUE, GREEN])]
    {
        p.set_scroll_offset(0.0, y);
        assert_eq!([pixel(&p, 400, 15), pixel(&p, 400, 60)], want, "scrolled by {y}");
        assert_eq!(p.max_scroll(), all);
    }
    p.set_scroll_offset(0.0, 1090.0);
    assert_eq!([pixel(&p, 400, 5), pixel(&p, 400, 15)], [BLUE, GREEN]);
    p.set_scroll_offset(0.0, 500.0);
    assert!(p.script_click(20.0, 520.0));
    assert_eq!(text(&p, "out"), "20,10,510,a,-400;");
    // Scrolling to where it would be without that, as other browsers do.
    script(&mut p, "a.scrollIntoView()");
    assert_eq!(p.take_scroll(), Some(100.0));
    // A frame's are its own.
    p.set_scroll_offset(0.0, 2100.0);
    assert_eq!(pixel(&p, 10, 5), [255, 0, 0]);
    p.scroll_at(10.0, 2110.0, 0.0, 300.0);
    assert_eq!((p.frames[0].scroll_y, pixel(&p, 10, 5)), (300.0, [255, 0, 0]));
}

#[test]
fn scripts_and_the_wheel_move_what_is_sticky_in_an_element() {
    let html = "<!doctype html><style>body,p{margin:0} #s{overflow:auto;width:200px;height:100px}\
         #k{position:sticky;top:0;height:20px;background:rgb(0,0,255)}</style><div id=s><p style='height:50px'></p>\
         <p id=k></p><p style='height:500px'></p></div><p id=out></p>";
    let mut p = page("https://example.test/", html, PageConfig::default());
    assert_eq!([pixel(&p, 10, 10), pixel(&p, 10, 60)], [[255; 3], [0, 0, 255]]);
    p.scroll_at(10.0, 10.0, 0.0, 200.0);
    assert_eq!([pixel(&p, 10, 10), pixel(&p, 10, 60)], [[0, 0, 255], [255; 3]]);
    script(
        &mut p,
        "s.scrollTop = 30; const at = () => k.getBoundingClientRect().top; const a = at();\
         s.scrollTop = 300; const b = at(); k.style.top = '15%'; out.textContent = [a, b, at(),\
         getComputedStyle(k).top, s.scrollHeight, CSS.supports('position', 'sticky')]",
    );
    assert_eq!(text(&p, "out"), "20,0,15,15px,570,true");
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

/// A page that has a box of 200x100 with lines of 20 px in it, with another one further down in it,
/// which logs their scroll events.
const BOXES: &str = "<!doctype html><style>body{margin:0;font:16px/20px sans-serif} p,h1{margin:0}\
     #s{overflow:auto;width:200px;height:100px;background:rgb(0,0,255)} #far{height:20px;background:lime}\
     #t{overflow:auto;height:50px;width:100px} #wide{width:300px;height:80px;background:red}</style>\
     <div id=s><div style='height:300px'></div><div id=t><div id=wide></div></div><div id=far>needle</div>\
     <button id=b>B</button><div style='height:300px'></div></div>\
     <div style='height:2000px'></div><p id=log></p>\
     <script>const log = []; for (const e of [s, t]) for (const n of ['scroll', 'scrollend'])\
     e.addEventListener(n, () => log.push(n + e.id + e.scrollLeft + '/' + e.scrollTop));</script>";

#[test]
fn elements_scroll_with_the_wheel_and_scripts() {
    let mut p = page("https://example.test/", BOXES, PageConfig::default());
    assert_eq!(p.wheel_rects().len(), 1, "#t doesn't show yet");
    assert_eq!(pixel(&p, 5, 50), [0, 0, 255]);
    // Beside it, only the page can scroll.
    assert_eq!(p.scroll_at(400.0, 50.0, 0.0, 30.0), (0.0, 30.0));
    assert_eq!(p.scroll_at(5.0, 5.0, 10.0, 290.0), (10.0, 0.0));
    assert_eq!(pixel(&p, 5, 50), [255, 0, 0]);
    assert_eq!(pixel(&p, 5, 70), [0, 255, 0]);
    assert_eq!(pixel(&p, 5, 105), [255, 255, 255]);
    let r = p.wheel_rects();
    assert_eq!((r.len(), r[1].y, r[1].h), (2, 10.0, 50.0));
    // The inner one goes as far as it can, then the outer one, then the page.
    assert_eq!(p.scroll_at(5.0, 20.0, 40.0, 100.0), (0.0, 0.0));
    let at = |p: &Page, id| p.doc.element_scroll(p.doc.get_element_by_id(id).unwrap());
    assert_eq!((at(&p, "t"), at(&p, "s")), ((40.0, 30.0), (0.0, 290.0)));
    p.scroll_at(5.0, 20.0, 0.0, 10.0);
    assert_eq!((at(&p, "t"), at(&p, "s")), ((40.0, 30.0), (0.0, 300.0)));
    p.scroll_at(5.0, 20.0, 0.0, 5000.0);
    assert_eq!(p.scroll_at(5.0, 20.0, 0.0, 10.0), (0.0, 10.0));
    // Scripts see and hear of that; the page shows what they do.
    std::thread::sleep(std::time::Duration::from_millis(300));
    script(&mut p, "");
    script(&mut p, "document.getElementById('log').textContent = log.join(' ') + '|'; s.scrollTo(0, 320); s.scrollTop -= 20");
    let log = text(&p, "log");
    assert!(log.starts_with("scrolls") || log.starts_with("scrollt"), "{log}");
    assert!(log.contains("scrollendt40/30"), "{log}");
    assert_eq!(pixel(&p, 105, 5), [0, 0, 255]);
    assert_eq!(pixel(&p, 5, 60), [0, 255, 0]);
    assert_eq!(p.take_scroll(), None);
}

#[test]
fn focus_and_matches_are_shown_in_the_elements_they_are_in() {
    for scripting in [true, false] {
        let config = PageConfig { scripting, ..Default::default() };
        let mut p = page("https://example.test/", BOXES, config);
        let id = |p: &Page, id| p.doc.get_element_by_id(id).unwrap();
        let s = id(&p, "s");
        assert_eq!(p.find("needle", 0.0), (1, Some(0)));
        let r = p.find_active_rect().unwrap();
        assert!(r.y > 0.0 && r.bottom() < 100.0, "{r:?}");
        assert_eq!(pixel(&p, 150, 50), [0, 255, 0]);
        p.doc.set_element_scroll(s, (0.0, 0.0));
        let b = id(&p, "b");
        p.focus_node(Some(b));
        let (_, r) = p.focused().unwrap();
        assert!(r.y >= 0.0 && r.bottom() <= 100.0, "{r:?}");
        assert_eq!(p.focus_scroll, Some(r));
    }
}

#[test]
fn a_fragment_is_shown_in_the_element_it_is_in() {
    for scripting in [true, false] {
        let config = PageConfig { scripting, ..Default::default() };
        let mut p = page("https://example.test/#far", BOXES, config);
        assert_eq!(p.doc.element_scroll(p.doc.get_element_by_id("s").unwrap()), (0.0, 350.0));
        assert!(p.take_scroll().is_none_or(|y| y == 0.0));
        assert_eq!(pixel(&p, 150, 5), [0, 255, 0]);
    }
}

#[test]
fn scripts_scroll_elements_and_wait_for_them() {
    let mut p = page("https://example.test/", BOXES, PageConfig::default());
    let out = |p: &mut Page, src: &str| {
        script(p, &format!("document.getElementById('log').textContent = {src}"));
        text(p, "log")
    };
    // What is there doesn't depend on whether the element is seen.
    assert_eq!(out(&mut p, "[s.scrollHeight, s.clientHeight, t.scrollWidth].join()"), "692,100,300");
    assert_eq!(
        out(
            &mut p,
            "(s.scrollTop = 1e6, t.scrollLeft = 50.4, [Math.round(s.scrollTop), Math.round(t.scrollLeft)].join())"
        ),
        "592,50"
    );
    // offsetTop doesn't tell of scrolling, getBoundingClientRect does.
    assert_eq!(
        out(&mut p, "(s.scrollTop = 100, [t.offsetTop, t.getBoundingClientRect().top].join())"),
        "300,200"
    );
    // Both boxes scroll for what is in the inner one, and the page, which it is in already, doesn't.
    let into = "(s.scrollTop = t.scrollTop = 0, wide.scrollIntoView({block: 'end'}), \
                [s.scrollTop, t.scrollTop, scrollY].join())";
    assert_eq!(out(&mut p, into), "250,30,0");
    let smooth = "(s.scrollTo({top: 0, behavior: 'smooth'}).then(r => document.title = [r.interrupted, s.scrollTop].join()), s.scrollTop)";
    assert_eq!(out(&mut p, smooth), "250");
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        script(&mut p, "");
        if !p.doc.title().is_empty() {
            break;
        }
    }
    assert_eq!(p.doc.title(), "false,0");
    // An element that leaves the document forgets where it was.
    assert_eq!(
        out(&mut p, "(e => (e.scrollTop = 50, e.remove(), document.body.prepend(e), e.scrollTop))(s)"),
        "0"
    );
}

/// The wheel at (x, y) at `time` ms, turned down by 50 px.
fn wheel(p: &mut Page, x: f32, y: f32, time: f64) -> (f32, f32) {
    p.wheel(x, y, &bb_engine::Wheel { delta: (0.0, 50.0), time, ..Default::default() }, true)
}

const WHEEL: &str = "<!doctype html><style>body{margin:0} #box,iframe{display:block;border:0;width:200px;height:100px;overflow:auto}</style>\
     <div id=box><div id=in style='height:500px'></div></div>\
     <iframe srcdoc=\"<style>body{margin:0}</style><div id=f style='height:900px'></div><script>\
     f.addEventListener('wheel', e => { parent.log.push('frame', e.clientX, e.clientY); if (parent.stop) e.preventDefault(); });</script>\"></iframe>\
     <div style='height:2000px'></div><p id=out></p>\
     <script>var log = [], stop = false; const say = src => { document.getElementById('out').textContent = log.join(' '); log = []; };</script>";

#[test]
fn a_page_can_keep_the_wheel() {
    let mut p = page("https://example.test/", WHEEL, PageConfig::default());
    assert_eq!(p.hears_wheel(), bb_engine::Hears::MayCancel, "the frame's listener");
    script(
        &mut p,
        "addEventListener('wheel', e => { log.push(e.target.id, e.clientY); if (stop) e.preventDefault(); }, { passive: false })",
    );
    assert_eq!(wheel(&mut p, 20.0, 30.0, 0.0), (0.0, 0.0));
    script(&mut p, "log.push(box.scrollTop); say(); stop = true");
    assert_eq!(text(&p, "out"), "in 30 50");
    assert_eq!(wheel(&mut p, 20.0, 30.0, 0.0), (0.0, 0.0));
    // Nothing scrolls there, but the page hears of it.
    assert_eq!(wheel(&mut p, 20.0, 400.0, 0.0), (0.0, 0.0));
    script(&mut p, "log.push(box.scrollTop); say(); stop = false");
    assert_eq!(text(&p, "out"), "in 30  400 50");
    assert_eq!(wheel(&mut p, 20.0, 400.0, 0.0), (0.0, 50.0));
    // Told of it only.
    let turn = bb_engine::Wheel { delta: (0.0, 50.0), time: 1e4, ..Default::default() };
    assert_eq!(p.wheel(20.0, 30.0, &turn, false), (0.0, 0.0));
    script(&mut p, "log.push(box.scrollTop); say()");
    assert_eq!(text(&p, "out"), " 400 in 30 50");
}

#[test]
fn the_wheel_over_a_frame_is_its_page_s() {
    let mut p = page("https://example.test/", WHEEL, PageConfig::default());
    assert_eq!(wheel(&mut p, 20.0, 130.0, 0.0), (0.0, 0.0));
    assert_eq!(p.frames[0].scroll_y, 50.0);
    script(&mut p, "stop = true");
    assert_eq!(wheel(&mut p, 20.0, 130.0, 10.0), (0.0, 0.0));
    assert_eq!(p.frames[0].scroll_y, 50.0);
    script(&mut p, "say()");
    assert_eq!(text(&p, "out"), "frame 20 30 frame 20 30");
}

#[test]
fn the_wheel_stays_with_what_it_began_at() {
    let mut p = page("https://example.test/", WHEEL, PageConfig::default());
    // The page goes on when the box comes under the pointer.
    p.set_scroll_offset(0.0, 300.0);
    assert_eq!(wheel(&mut p, 20.0, 320.0, 0.0), (0.0, 50.0));
    p.set_scroll_offset(0.0, 0.0);
    assert_eq!(wheel(&mut p, 20.0, 20.0, 100.0), (0.0, 50.0));
    // After a pause the wheel is the box's.
    assert_eq!(wheel(&mut p, 20.0, 20.0, 700.0), (0.0, 0.0));
}

/// CSSOM §9: the used values of insets, by all of their names, and the four sides of others at once.
#[test]
fn computed_insets_and_sides() {
    let p = page(
        "http://a.test/",
        "<!doctype html><div style='position:relative;width:200px;height:100px'>\
         <div id=k style='position:absolute;top:10%;left:5px;width:20px;height:10px;margin:0 1px;\
         padding:1px 2px 3px'></div></div><p id=s style='top:10%;margin:4px'></p><p id=out></p><script>\
         const c = getComputedStyle(k), n = getComputedStyle(s);\
         out.textContent = [c.top, c.right, c.bottom, c.left, c.inset, c.insetInline, c.insetBlockEnd,\
         c.getPropertyValue('inset-inline-start'), c.margin, c.padding, c.paddingBlock, n.margin, n.inset]\
         .join('; ')</script>",
        PageConfig::default(),
    );
    let want = "10px; 169px; 76px; 5px; 10px 169px 76px 5px; 5px 169px; 76px; 5px; 0px 1px; 1px 2px 3px; \
         1px 3px; 4px; 10% auto auto";
    assert_eq!(text(&p, "out"), want);
}

/// CSS Sizing 4 §5.1: `aspect-ratio` for scripts, and what comes of it when it changes.
#[test]
fn aspect_ratio_and_scripts() {
    let p = page(
        "http://a.test/",
        "<!doctype html><div id=k style='width:100px;aspect-ratio:16/8'></div><p id=out></p>\
         <canvas id=c width=40 height=20 style='width:20px'></canvas><script>\
         const c = getComputedStyle(k), all = [];\
         const add = () => all.push(c.aspectRatio, c.height, k.offsetHeight);\
         add();\
         k.style.aspectRatio = 'auto 4'; add();\
         k.style.setProperty('aspect-ratio', '1 / 0'); add();\
         k.style.aspectRatio = '-1'; all.push(k.style.aspectRatio);\
         k.style.aspectRatio = ''; add();\
         all.push(CSS.supports('aspect-ratio', '1/2'), CSS.supports('aspect-ratio: 1px'));\
         all.push(getComputedStyle(window.c).aspectRatio, window.c.offsetHeight);\
         out.textContent = all.join('; ')</script>",
        PageConfig::default(),
    );
    let want = "16 / 8; 50px; 50; auto 4 / 1; 25px; 25; 1 / 0; 0px; 0; 1 / 0; auto; 0px; 0; true; false; \
         auto 40 / 20; 10";
    assert_eq!(text(&p, "out"), want);
}
