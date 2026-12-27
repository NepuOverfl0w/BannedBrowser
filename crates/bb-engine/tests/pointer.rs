//! `:hover` and `:active`, and what makes a click.
use bb_engine::{new_client, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    let config = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    let html = format!("<!doctype html><style>body {{ margin: 0 }} div {{ height: 50px }}</style>{html}");
    Page::from_html(&new_client(Vec::new()), &html, &url, config, 200, false)
}

fn color(p: &Page, id: &str) -> String {
    let n = p.doc.get_element_by_id(id).unwrap();
    let values = bb_style::computed::css_values(p.styles.get(n).unwrap(), None);
    values.into_iter().find(|(k, _)| k == "color").unwrap().1
}

fn text(p: &Page, id: &str) -> String {
    p.doc.text_content(p.doc.get_element_by_id(id).unwrap())
}

const GREEN: &str = "rgb(0, 128, 0)";
const BLACK: &str = "rgb(0, 0, 0)";

#[test]
fn what_the_mouse_is_over_is_hovered() {
    // With scripts and (as they are off in a sandbox) without.
    for scripting in [true, false] {
        let url = Url::parse("https://example.test/").unwrap();
        let config = PageConfig { viewport: (800.0, 600.0), scripting, ..Default::default() };
        let html = "<!doctype html><style>body { margin: 0 } div { height: 50px }
             #a:hover #in, #a:hover + #b, body:has(#c:hover) #d { color: green }</style>
             <div id=a><p id=in style='margin:0;height:50px'></p></div><div id=b></div><div id=c></div><div id=d></div>";
        let mut p = Page::from_html(&new_client(Vec::new()), html, &url, config, 200, false);
        let all = |p: &Page| ["in", "b", "d"].map(|id| color(p, id) == GREEN);
        assert_eq!(all(&p), [false; 3]);
        assert!(p.hover(Some((10.0, 10.0))));
        assert_eq!(all(&p), [true, true, false]);
        assert!(!p.hover(Some((11.0, 12.0))), "nothing changes");
        assert!(p.hover(Some((10.0, 110.0))));
        assert_eq!(all(&p), [false, false, true]);
        assert!(p.hover(None));
        assert_eq!(all(&p), [false; 3]);
    }
}

#[test]
fn only_what_rules_are_about_styles_the_page_again() {
    let mut p = page(
        "<style>a:hover, .menu li:not(.off):hover { color: green }</style>
         <div id=plain>x</div><div><a id=a href=x>link</a></div>
         <ul class=menu style='margin:0'><li id=on style='height:50px'>on<li id=off class=off>off</ul>",
    );
    let before = p.styles.clone();
    assert!(!p.hover(Some((5.0, 5.0))));
    assert!(!p.hover(Some((700.0, 75.0))), "beside the link");
    assert!(std::rc::Rc::ptr_eq(&before, &p.styles), "it wasn't styled again");
    assert!(p.hover(Some((5.0, 60.0))));
    assert_eq!(color(&p, "a"), GREEN);
    assert!(p.hover(Some((100.0, 110.0))));
    assert_eq!((color(&p, "a") == GREEN, color(&p, "on").as_str()), (false, GREEN));
}

#[test]
fn a_page_that_moves_under_the_mouse_is_looked_at_again() {
    let mut p = page(
        "<style>div:hover { color: green } #gone:hover { display: none }</style>
         <div id=a></div><div id=b></div><div id=gone></div><div style='height:2000px'></div>",
    );
    p.hover(Some((10.0, 10.0)));
    assert!(!p.pointer_is_stale());
    p.set_scroll_offset(0.0, 50.0);
    assert!(p.pointer_is_stale());
    assert_eq!(p.refresh_pointer(), Some(((10.0, 60.0), true)));
    assert_eq!((color(&p, "a").as_str(), color(&p, "b").as_str()), (BLACK, GREEN));
    assert_eq!(p.refresh_pointer(), None, "it is still there");
    // What goes away when it is hovered doesn't come and go.
    p.hover(Some((10.0, 110.0)));
    assert!(!p.pointer_is_stale());
}

#[test]
fn frames_have_what_is_hovered_in_them() {
    let mut p = page(
        "<style>iframe { border: 0; display: block } #f:hover ~ #a { color: green }</style>
         <iframe id=f width=200 height=100 srcdoc='<style>body { margin: 0 } b:hover { color: green }</style>\
         <b id=b>bold</b>'></iframe><div id=a></div>",
    );
    assert!(p.hover(Some((5.0, 5.0))));
    assert_eq!((color(&p, "a").as_str(), color(&p.frames[0].page, "b").as_str()), (GREEN, GREEN));
    assert!(p.hover(Some((5.0, 80.0))));
    assert_eq!((color(&p, "a").as_str(), color(&p.frames[0].page, "b").as_str()), (GREEN, BLACK));
    assert!(p.hover(Some((5.0, 120.0))));
    assert_eq!(color(&p, "a"), BLACK);
}

#[test]
fn what_is_pressed_is_active_until_it_is_let_go_of() {
    let mut p = page(
        "<style>button:active, #l:active { color: green }</style><div id=a><button id=b>button</button></div>
         <div><label id=l for=b>label</label></div><p id=log></p><script>
         for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click'])
           document.addEventListener(type, e => { log.textContent += type + ' ' + (e.target.id || e.target.localName)
             + (b.matches(':active') ? '!' : '') + ','; });</script>",
    );
    p.press(10.0, 10.0);
    assert_eq!(color(&p, "b"), GREEN);
    assert!(p.release(10.0, 10.0, true));
    assert_eq!(color(&p, "b"), BLACK);
    assert_eq!(text(&p, "log"), "pointerdown b!,mousedown b!,pointerup b,mouseup b,click b,");
    // A label presses its control.
    p.press(10.0, 60.0);
    assert_eq!((color(&p, "l").as_str(), color(&p, "b").as_str()), (GREEN, GREEN));
    p.release(10.0, 60.0, true);
    assert_eq!(color(&p, "b"), BLACK);
}

#[test]
fn a_click_needs_both_ends_on_the_same_thing() {
    let mut p = page(
        "<div id=box><button id=a>one</button></div><div id=other>two</div><p id=log></p><script>
         document.addEventListener('click', e => { log.textContent += e.target.id || e.target.localName; });
         </script>",
    );
    p.press(10.0, 10.0);
    assert!(!p.release(10.0, 70.0, true), "the button isn't clicked");
    assert_eq!(text(&p, "log"), "body", "what is around both is");
    p.press(10.0, 10.0);
    assert!(!p.release(10.0, 10.0, false));
    assert_eq!(text(&p, "log"), "body", "let go of outside of the page");
    assert!(!p.release(10.0, 10.0, true), "nothing was pressed");
}

/// The page as it is and as it would be if it were laid out anew.
fn shot(p: &Page) -> Vec<u8> {
    p.render(0.0, 1.0, 800, 600).pixels
}

#[test]
fn what_only_looks_different_stays_where_it_is() {
    // Everything that has styles of its own making: anonymous blocks, list markers, pseudo-elements,
    // tables without rows, inline flex containers, a default summary.
    let body = "<div id=all class=C><p>in a block <b>bold</b> <div>block</div> after it</p>\
        <ul><li>disc<li style='list-style:decimal inside'>one</ul><span style='display:table-cell'>cell</span>\
        <span style='display:inline-flex;margin:3px'>flex <i>items</i></span><details open>more</details>\
        <input value=text><button>button</button><u>underlined <a href=x>link</a></u></div>";
    let css = |hovered: &str| {
        format!(
            "<style>div {{ height: auto }} #all::before {{ content: 'before' }} ul {{ margin: 0 }}
             {hovered} {{ color: #06c; background-color: #ffd; border-radius: 9px; box-shadow: 0 0 5px red;
             opacity: .8; outline: 2px solid green; --x: 1 }} {hovered} i {{ background: linear-gradient(red, blue) }}
             </style>"
        )
    };
    let mut p = page(&format!("{}{body}", css("#all:hover")));
    let width = p.layout.boxes[p.layout.node_box[&p.doc.get_element_by_id("all").unwrap()]].w;
    assert!(width > 100.0);
    let plain = shot(&p);
    let boxes = p.layout.boxes.as_ptr();
    assert!(p.hover(Some((20.0, 20.0))));
    assert_eq!(boxes, p.layout.boxes.as_ptr(), "it wasn't laid out again");
    let hovered = shot(&p);
    assert!(hovered != plain);
    assert!(hovered == shot(&page(&format!("{}{body}", css(".C")))), "as if it had always been so");
    assert!(p.hover(None));
    assert_eq!(boxes, p.layout.boxes.as_ptr());
    assert!(shot(&p) == plain, "and back");
}

#[test]
fn what_takes_other_room_is_laid_out() {
    for (rule, moved) in [("padding-top: 10px", true), ("font-weight: bold", false), ("display: none", true)]
    {
        let mut p = page(&format!("<style>#a:hover {{ {rule} }}</style><div id=a>a</div><div id=b>b</div>"));
        let y = |p: &Page| p.layout.boxes[p.layout.node_box[&p.doc.get_element_by_id("b").unwrap()]].y;
        let (before, boxes) = (y(&p), p.layout.boxes.as_ptr());
        assert!(p.hover(Some((5.0, 5.0))));
        assert_ne!(boxes, p.layout.boxes.as_ptr(), "{rule}");
        assert_eq!(y(&p) != before, moved, "{rule}");
    }
}
