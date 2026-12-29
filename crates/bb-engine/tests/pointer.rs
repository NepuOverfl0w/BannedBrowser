//! `:hover` and `:active`, and what makes a click.
use bb_engine::{new_client, Mouse, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    let config = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    let html = format!("<!doctype html><style>body {{ margin: 0 }} div {{ height: 50px }}</style>{html}");
    Page::from_html(&new_client(Vec::new()), &html, &url, config, 200, false)
}

fn color(p: &Page, id: &str) -> String {
    let n = p.doc.get_element_by_id(id).unwrap();
    let values = bb_style::computed::css_values(p.styles.get(n).unwrap(), &Default::default());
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
    p.press(10.0, 10.0, &Mouse::default());
    assert_eq!(color(&p, "b"), GREEN);
    assert!(p.release(10.0, 10.0, &Mouse::default(), true));
    assert_eq!(color(&p, "b"), BLACK);
    assert_eq!(text(&p, "log"), "pointerdown b!,mousedown b!,pointerup b,mouseup b,click b,");
    // A label presses its control.
    p.press(10.0, 60.0, &Mouse::default());
    assert_eq!((color(&p, "l").as_str(), color(&p, "b").as_str()), (GREEN, GREEN));
    p.release(10.0, 60.0, &Mouse::default(), true);
    assert_eq!(color(&p, "b"), BLACK);
}

#[test]
fn a_click_needs_both_ends_on_the_same_thing() {
    let mut p = page(
        "<div id=box><button id=a>one</button></div><div id=other>two</div><p id=log></p><script>
         document.addEventListener('click', e => { log.textContent += e.target.id || e.target.localName; });
         </script>",
    );
    p.press(10.0, 10.0, &Mouse::default());
    assert!(!p.release(10.0, 70.0, &Mouse::default(), true), "the button isn't clicked");
    assert_eq!(text(&p, "log"), "body", "what is around both is");
    p.press(10.0, 10.0, &Mouse::default());
    assert!(!p.release(10.0, 10.0, &Mouse::default(), false));
    assert_eq!(text(&p, "log"), "body", "let go of outside of the page");
    assert!(!p.release(10.0, 10.0, &Mouse::default(), true), "nothing was pressed");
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

/// A page whose `#log` tells of its events.
fn telling(types: &str, body: &str, script: &str) -> Page {
    page(&format!(
        "<style>body {{ margin: 0 }} div {{ height: 50px }}</style>{body}<p id=log></p><script>
         const name = n => n.id || n.localName || 'document', tell = e => {{
           log.textContent += e.type + ' ' + name(e.target) + ' '; }};
         for (const type of '{types}'.split(' ')) document.addEventListener(type, tell, true);
         {script}</script>"
    ))
}

/// What it told since.
fn told(p: &mut Page) -> String {
    let log = text(p, "log");
    p.with_window(|w| {
        w.run_script("log.textContent = ''");
    });
    log.trim_end().to_string()
}

fn moves(p: &mut Page, x: f32, y: f32) {
    p.mouse_moved(Some((x, y)), true, &Mouse::default());
}

#[test]
fn scripts_hear_where_the_mouse_goes() {
    let types = "mousemove mouseover mouseout mouseenter mouseleave";
    let mut p = telling(types, "<div id=a><i id=i>i</i></div><div id=b></div>", "");
    moves(&mut p, 2.0, 10.0);
    assert_eq!(
        told(&mut p),
        "mouseover i mouseenter html mouseenter body mouseenter a mouseenter i mousemove i"
    );
    moves(&mut p, 3.0, 10.0);
    assert_eq!(told(&mut p), "mousemove i");
    moves(&mut p, 3.0, 60.0);
    assert_eq!(told(&mut p), "mouseout i mouseleave i mouseleave a mouseover b mouseenter b mousemove b");
    // What comes under the mouse without a move of it is told too, but not as one.
    p.with_window(|w| {
        w.run_script("b.before(document.createElement('div'))");
    });
    p.refresh_pointer();
    assert_eq!(told(&mut p), "mouseout b mouseleave b mouseover div mouseenter div");
    p.mouse_moved(Some((3.0, 60.0)), false, &Mouse::default());
    assert_eq!(told(&mut p), "mouseout div mouseleave div mouseleave body mouseleave html");
}

#[test]
fn a_move_tells_where_and_with_what() {
    let mut p = telling(
        "",
        "<div id=a></div>",
        "a.onpointermove = e => { log.textContent = [e.clientX, e.clientY, e.screenX, e.screenY, e.movementX,
           e.movementY, e.offsetX, e.button, e.buttons, e.ctrlKey, e.shiftKey, e.pressure, e.isTrusted]; };",
    );
    let at = |x: f64, y: f64| Mouse { screen: (x + 100.0, y + 200.0), ..Mouse::default() };
    p.mouse_moved(Some((5.0, 6.0)), true, &at(5.0, 6.0));
    assert_eq!(text(&p, "log"), "5,6,105,206,0,0,5,-1,0,false,false,0,true");
    p.press(5.0, 6.0, &at(5.0, 6.0));
    let keys = bb_engine::Keys { ctrl: true, ..Default::default() };
    p.mouse_moved(Some((9.0, 4.0)), true, &Mouse { keys, ..at(9.0, 4.0) });
    assert_eq!(text(&p, "log"), "9,4,109,204,4,-2,9,-1,1,true,false,0.5,true");
}

#[test]
fn what_is_pressed_keeps_the_mouse() {
    let mut p = telling("pointermove lostpointercapture click", "<div id=a></div><div id=b></div>", "");
    p.press(5.0, 5.0, &Mouse::default());
    // Outside of the page there is nothing, but it still hears of the mouse until that is let go of.
    p.mouse_moved(Some((-20.0, 5.0)), false, &Mouse::default());
    assert_eq!(told(&mut p), "pointermove html");
    assert!(!p.release(-20.0, 5.0, &Mouse::default(), false));
    p.mouse_moved(Some((-20.0, 5.0)), false, &Mouse::default());
    assert_eq!(told(&mut p), "");
    // With pointer capture an element does, and is hovered.
    p.with_window(|w| {
        w.run_script("a.onpointerdown = e => a.setPointerCapture(e.pointerId)");
    });
    p.press(5.0, 5.0, &Mouse::default());
    moves(&mut p, 5.0, 60.0);
    assert_eq!(told(&mut p), "pointermove a");
    let matches = |p: &Page, id: &str| p.doc.is_hovered(p.doc.get_element_by_id(id).unwrap());
    assert!(matches(&p, "a") && !matches(&p, "b"));
    p.release(5.0, 60.0, &Mouse::default(), true);
    assert_eq!(told(&mut p), "lostpointercapture a click a");
    assert!(!matches(&p, "a") && matches(&p, "b"));
}

#[test]
fn a_press_moves_the_focus_unless_it_is_canceled() {
    let mut p = telling(
        "focus blur mousedown click",
        "<div><input id=a></div><div><input id=b></div><div id=c>c</div><div><label id=l>l <input id=d></label></div>",
        "",
    );
    let focused = |p: &Page| p.focus.node.and_then(|n| p.doc.attr(n, "id").map(str::to_string));
    p.press(5.0, 10.0, &Mouse::default());
    assert_eq!(told(&mut p), "mousedown a focus a");
    assert!(p.release(5.0, 10.0, &Mouse::default(), true));
    p.activate_at(5.0, 10.0);
    assert_eq!(told(&mut p), "click a");
    p.with_window(|w| {
        w.run_script("b.onmousedown = e => e.preventDefault(); c.onclick = () => a.focus()");
    });
    p.press(5.0, 60.0, &Mouse::default());
    assert_eq!((told(&mut p), focused(&p)), ("mousedown b".to_string(), Some("a".to_string())));
    p.release(5.0, 60.0, &Mouse::default(), true);
    // What the listeners of the click focus stays so.
    p.press(5.0, 110.0, &Mouse::default());
    assert_eq!(focused(&p), None);
    assert!(p.release(5.0, 110.0, &Mouse::default(), true));
    p.activate_at(5.0, 110.0);
    assert_eq!(focused(&p).as_deref(), Some("a"));
    // A label gives its control the focus when it is clicked.
    p.press(2.0, 160.0, &Mouse::default());
    assert_eq!(focused(&p), None);
    assert!(p.release(2.0, 160.0, &Mouse::default(), true));
    assert_eq!(focused(&p).as_deref(), Some("d"));
}

#[test]
fn other_buttons_and_double_clicks() {
    let types = "mousedown mouseup click auxclick dblclick contextmenu";
    let mut p = telling(types, "<div id=a></div>", "");
    let with = |button, time| Mouse { button, time, ..Mouse::default() };
    assert!(p.press(5.0, 5.0, &with(2, 0.0)), "the menu is to be shown");
    assert_eq!(told(&mut p), "mousedown a contextmenu a");
    p.release(5.0, 5.0, &with(2, 10.0), true);
    assert_eq!(told(&mut p), "mouseup a auxclick a");
    assert!(!p.press(5.0, 5.0, &with(1, 20.0)));
    assert!(p.release(5.0, 5.0, &with(1, 30.0), true));
    assert_eq!(told(&mut p), "mousedown a mouseup a auxclick a");
    for time in [1000.0, 1100.0, 3000.0] {
        p.press(5.0, 5.0, &with(0, time));
        p.release(5.0, 5.0, &with(0, time), true);
    }
    let click = "mousedown a mouseup a click a";
    assert_eq!(told(&mut p), format!("{click} {click} dblclick a {click}"));
    assert!(p.hears_mouse().menu);
    p.with_window(|w| {
        w.run_script("a.oncontextmenu = a.onauxclick = () => false");
    });
    assert!(!p.press(5.0, 5.0, &with(2, 9000.0)));
    p.release(5.0, 5.0, &with(2, 9000.0), true);
    p.press(5.0, 5.0, &with(1, 9100.0));
    assert!(!p.release(5.0, 5.0, &with(1, 9100.0), true), "no link is to be opened");
}

#[test]
fn frames_hear_of_the_mouse_too() {
    let mut p = telling(
        "mouseover mouseout",
        "<div id=a></div><iframe id=f style='border:0;width:200px;height:100px' srcdoc=\"<style>body { margin: 0 }
         </style><p id=b style='margin:0;height:50px'></p><script>for (const t of ['mousemove', 'mouseleave'])
         document.documentElement.addEventListener(t, e => parent.log.textContent += t + e.clientX + ',' + e.clientY + ' ')
         </script>\"></iframe>",
        "",
    );
    moves(&mut p, 5.0, 5.0);
    moves(&mut p, 7.0, 60.0);
    assert_eq!(told(&mut p), "mouseover a mouseout a mouseover f mousemove7,10");
    // It keeps the mouse that was pressed in it.
    p.press(7.0, 60.0, &Mouse::default());
    moves(&mut p, 7.0, 5.0);
    assert_eq!(told(&mut p), "mousemove7,-45");
    p.release(7.0, 5.0, &Mouse::default(), true);
    assert_eq!(told(&mut p), "mouseleave7,-45 mouseout f mouseover a");
}

#[test]
fn image_maps_have_areas_under_the_mouse() {
    let mut p = telling(
        "mouseover click",
        "<img id=i usemap=#m width=100 height=50 src='data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA='
         style='display:block'><map name=m><area id=x shape=circle coords=20,20,10 href=x>
         <area id=y shape=poly coords='50,0 90,0 90,40' href=y></map>",
        "",
    );
    moves(&mut p, 25.0, 20.0);
    moves(&mut p, 45.0, 45.0);
    moves(&mut p, 80.0, 20.0);
    assert_eq!(told(&mut p), "mouseover x mouseover i mouseover y");
    assert!(p.link_at(80.0, 20.0).unwrap().href().ends_with("/y"));
    assert!(p.link_at(45.0, 45.0).is_none());
    p.script_click(25.0, 20.0);
    assert_eq!(told(&mut p), "mouseover x click x");
}
