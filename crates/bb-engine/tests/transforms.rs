//! Transformed boxes: what is clicked, found and asked for in them is where they are seen.
use bb_engine::{new_client, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    let config = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    Page::from_html(&new_client(Vec::new()), html, &url, config, 200, false)
}

fn text(p: &Page, id: &str) -> String {
    p.doc.text_content(p.doc.get_element_by_id(id).unwrap())
}

#[test]
fn events_tell_where_in_a_turned_box_they_are() {
    let mut p = page(
        "<!doctype html><style>body{margin:0}</style><p id=log></p>\
         <button id=b style='position:absolute;left:100px;top:100px;width:100px;height:40px;border:0;\
         transform:rotate(90deg)'></button><script>\
         b.onclick = e => { const r = b.getBoundingClientRect(); log.textContent = [e.offsetX, e.offsetY,\
         b.offsetLeft, b.offsetTop, b.offsetWidth, Math.round(r.x), Math.round(r.y), r.width].join(); };</script>",
    );
    p.script_click(105.0, 120.0);
    assert_eq!(text(&p, "log"), "", "it isn't there any more");
    // It is 40 wide and 100 high around (150, 120), and begins at the top right.
    p.script_click(160.0, 80.0);
    assert_eq!(text(&p, "log"), "10,10,100,100,100,130,70,40");
}

#[test]
fn clicks_reach_the_page_of_a_turned_frame() {
    let mut p = page(
        "<!doctype html><style>body{margin:0}</style><p id=log></p>\
         <iframe style='position:absolute;left:100px;top:100px;width:200px;height:100px;border:0;\
         transform:rotate(180deg) scale(2)' srcdoc=\"<style>body{margin:0}</style>\
         <button id=b style='position:absolute;left:0;top:0;width:50px;height:20px'></button>\
         <script>b.onclick = e => { parent.log.textContent = [e.clientX, e.clientY].join(); };</script>\"></iframe>",
    );
    // It is 400×200 around (200, 150); its corner is at (400, 250).
    p.script_click(10.0, 60.0);
    assert_eq!(text(&p, "log"), "");
    p.script_click(380.0, 240.0);
    assert_eq!(text(&p, "log"), "10,5");
}

#[test]
fn text_is_found_where_it_is_seen() {
    let html = |style: &str| {
        format!(
            "<body style='margin:0;font:20px sans-serif'><div style='position:absolute;left:100px;top:100px;\
             width:200px;height:100px;transform-origin:0 0;{style}'>needle</div>"
        )
    };
    let find = |style: &str| {
        let mut p = page(&html(style));
        assert_eq!(p.find("needle", 0.0), (1, Some(0)));
        p.find_active_rect().unwrap()
    };
    let (plain, large, turned) = (find(""), find("transform:scale(2)"), find("transform:rotate(90deg)"));
    let near = |a: f32, b: f32| assert!((a - b).abs() < 0.01, "{a} {b}");
    near(large.w, plain.w * 2.0);
    near(large.y - 100.0, (plain.y - 100.0) * 2.0);
    near(turned.h, plain.w);
    near(turned.right(), 100.0 - (plain.y - 100.0));
}
