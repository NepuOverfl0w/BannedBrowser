//! Trusted input and layout queries in child realms, and HTML §6.6 focus navigation.
use bb_dom::Document;
use bb_engine::interact::{KeyMods, PageKey};
use bb_engine::{new_client, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    Page::from_html(
        &new_client(Vec::new()),
        html,
        &Url::parse("http://example.test/").unwrap(),
        PageConfig { viewport: (800.0, 600.0), ..Default::default() },
        200,
        false,
    )
}

fn text(p: &Page, id: &str) -> String {
    p.doc.text_content(p.doc.get_element_by_id(id).unwrap())
}

fn point(p: &Page, id: &str) -> (f32, f32) {
    let n = p.doc.get_element_by_id(id).unwrap();
    let r = bb_layout::node_rects(&p.layout, &p.doc, n)[0];
    (r.x + r.w / 2.0, r.y + r.h / 2.0)
}

fn framed(html: &str) -> Page {
    let escaped = html.replace('&', "&amp;").replace('"', "&quot;");
    page(&format!("<!doctype html><p id=log></p><iframe id=f style='width:400px;height:200px' srcdoc=\"{escaped}\"></iframe>"))
}

#[test]
fn frame_click_keys_and_form_events_reach_the_child_realm() {
    let mut p = framed(
        "<!doctype html><input id=t><input id=c type=checkbox><button id=b>B</button><p id=log></p>\
         <script>var log = []; function note(e) { log.push(e.type + ':' + e.target.id + ':' + e.isTrusted); \
         document.getElementById('log').textContent = log.join(' '); }\
         ['click','keydown','keypress','keyup','focus','blur','input','change'].forEach(function(t) {\
         document.addEventListener(t,note,true); });\
         document.getElementById('b').onclick = function(e) { parent.document.getElementById('log').textContent = \
         (e.view === window) + ':' + document.activeElement.id; e.preventDefault(); };</script>",
    );
    let f = &p.frames[0];
    let (x, y) = point(&f.page, "t");
    let (x, y) = (x + f.rect.x, y + f.rect.y);
    assert!(p.script_click(x, y));
    p.click(x, y);
    assert!(p.script_text_key("x"));
    p.insert_text("x");
    p.script_input();
    assert!(p.script_key_down(PageKey::Tab, KeyMods::default()));
    p.key(PageKey::Tab, KeyMods::default());
    p.script_key_up(PageKey::Tab, KeyMods::default());
    let child = &p.frames[0].page;
    let log = text(child, "log");
    assert!(log.contains("click:t:true"), "{log}");
    assert!(log.contains("focus:t:true"), "{log}");
    assert!(log.contains("keydown:t:true"), "{log}");
    assert!(log.contains("keypress:t:true"), "{log}");
    assert!(log.contains("input:t:true"), "{log}");
    assert!(log.contains("change:t:true"), "{log}");
    assert!(log.contains("blur:t:true"), "{log}");
    assert!(log.contains("focus:c:true"), "{log}");
    assert!(log.contains("keyup:c:true"), "{log}");
    let (x, y) = point(child, "b");
    let f = &p.frames[0];
    assert!(!p.script_click(x + f.rect.x, y + f.rect.y));
    assert_eq!(text(&p, "log"), "true:b", "the press gave it the focus");
}

#[test]
fn frame_queries_use_the_child_styles_viewport_and_live_dom() {
    let mut p = framed(
        "<!doctype html><style>body{margin:0} #box{width:50vw;height:37px;color:rgb(1,2,3)}</style>\
         <div id=box></div><p id=log></p><script>function measure() { var b=document.getElementById('box');\
         document.getElementById('log').textContent = [getComputedStyle(b).color, \
         b.getBoundingClientRect().width, b.offsetHeight, innerWidth, \
         document.elementFromPoint(5,5).id].join('|'); } measure();</script>",
    );
    let child = &p.frames[0].page;
    assert_eq!(text(child, "log"), "rgb(1, 2, 3)|200|37|400|box");
    p.with_window(|w| w.run_script("var f=document.getElementById('f'); f.style.width='500px';"));
    p.with_window(|w| {
        w.run_script(
            "var w=document.getElementById('f').contentWindow;\
         w.document.getElementById('box').style.height='61px'; w.measure();",
        )
    });
    assert_eq!(text(&p.frames[0].page, "log"), "rgb(1, 2, 3)|250|61|500|box");
}

#[test]
fn script_focus_in_a_frame_updates_the_entire_focus_chain() {
    let mut p = framed("<!doctype html><input id=a><input id=b>");
    p.with_window(|w| {
        w.run_script(
            "document.getElementById('f').contentDocument.getElementById('a').focus();\
         document.getElementById('log').textContent = document.activeElement.id;",
        )
    });
    assert_eq!(text(&p, "log"), "f");
    assert_eq!(p.focus.frame, Some(0));
    let a = p.frames[0].page.doc.get_element_by_id("a").unwrap();
    assert_eq!(p.frames[0].page.focus.node, Some(a));
    p.insert_text("child");
    assert_eq!(p.frames[0].page.doc.control_value(a), "child");
    p.with_window(|w| {
        w.run_script("document.getElementById('f').contentDocument.getElementById('a').blur()")
    });
    assert_eq!(p.frames[0].page.focus.node, None);
}

#[test]
fn prevent_scroll_and_frame_focus_scrolling() {
    let mut p = framed("<!doctype html><div style='height:800px'></div><input id=a>");
    p.with_window(|w| {
        w.run_script(
            "document.getElementById('f').contentDocument.getElementById('a').focus({preventScroll:true})",
        )
    });
    assert_eq!(p.frames[0].scroll_y, 0.0);
    assert!(p.focus_scroll.is_none());
    p.with_window(|w| {
        w.run_script("document.getElementById('f').contentDocument.getElementById('a').focus()")
    });
    assert!(p.frames[0].scroll_y > 600.0);
    // The frame itself shows already.
    assert_eq!(p.take_scroll(), None);
}

#[test]
fn autofocus_is_once_only_and_does_not_steal_existing_focus() {
    let mut p = page("<!doctype html><input autofocus disabled><input id=a autofocus><input id=b autofocus>");
    assert_eq!(p.focus.node, p.doc.get_element_by_id("a"));
    p.with_window(|w| {
        w.run_script(
            "document.getElementById('b').focus(); var x=document.createElement('input');\
         x.autofocus=true; document.body.append(x)",
        )
    });
    assert_eq!(p.focus.node, p.doc.get_element_by_id("b"));
    let p = page("<!doctype html><input id=a><script>document.getElementById('a').focus()</script><input id=b autofocus>");
    assert_eq!(p.focus.node, p.doc.get_element_by_id("a"));
}

#[test]
fn focus_visible_distinguishes_pointer_and_keyboard_and_supports_overrides() {
    let mut p = page(
        "<!doctype html><style>button:focus-visible{color:rgb(255,0,0)}</style>\
         <button id=a>A</button><button id=b>B</button><input id=t><p id=log></p>",
    );
    let (x, y) = point(&p, "a");
    p.click(x, y);
    assert!(!p.doc.focus_visible());
    p.key(PageKey::Tab, KeyMods::default());
    assert!(p.doc.focus_visible());
    let b = p.doc.get_element_by_id("b").unwrap();
    assert_eq!(p.styles.get(b).unwrap().color, bb_css::Rgba { r: 255, g: 0, b: 0, a: 255 });
    p.with_window(|w| {
        w.run_script(
            "document.getElementById('a').focus({focusVisible:false});\
         document.getElementById('log').textContent=document.getElementById('a').matches(':focus-visible')",
        )
    });
    assert_eq!(text(&p, "log"), "false");
    let (x, y) = point(&p, "t");
    p.click(x, y);
    assert!(p.doc.focus_visible(), "text input always needs a focus indication");
}

#[test]
fn tab_order_is_scoped_to_shadow_hosts_and_slots_in_both_directions() {
    let mut p = page(
        "<!doctype html><button id=before tabindex=2>before</button>\
         <div id=host><template shadowrootmode=open>\
         <button id=inner2 tabindex=2>2</button><button id=inner1 tabindex=1>1</button>\
         <slot></slot><button id=end>end</button></template>\
         <button id=slotted tabindex=3>slot</button></div><button id=after>after</button>",
    );
    let order = ["before", "inner1", "inner2", "slotted", "end", "after"];
    for expected in order {
        p.key(PageKey::Tab, KeyMods::default());
        let n = p.focus.node.expect(expected);
        assert_eq!(p.doc.attr(n, "id"), Some(expected));
    }
    for expected in order.into_iter().rev().skip(1) {
        p.key(PageKey::Tab, KeyMods { shift: true, ..Default::default() });
        assert_eq!(p.doc.attr(p.focus.node.unwrap(), "id"), Some(expected));
    }
    assert!(p.key(PageKey::Tab, KeyMods { shift: true, ..Default::default() }).focus_exit.is_some());
    assert_eq!(p.doc.focused(), None);
    assert!(p.doc.shadow_including_descendants(Document::ROOT).len() > 10);
}

#[test]
fn nested_frames_dispatch_to_the_innermost_window_and_can_cancel_keys() {
    let inner = "<!doctype html><input id=t><p id=log></p><script>\
        document.getElementById('t').onkeydown=function(e){\
        document.getElementById('log').textContent=(e.view===window)+':'+e.key;\
        e.preventDefault(); };</script>";
    let middle = format!(
        "<!doctype html><iframe srcdoc=\"{}\"></iframe>",
        inner.replace('&', "&amp;").replace('"', "&quot;")
    );
    let mut p = framed(&middle);
    let f = &p.frames[0];
    let g = &f.page.frames[0];
    let (x, y) = point(&g.page, "t");
    let (x, y) = (x + f.rect.x + g.rect.x, y + f.rect.y + g.rect.y);
    assert!(p.script_click(x, y));
    p.click(x, y);
    assert!(!p.script_text_key("q"));
    assert_eq!(text(&p.frames[0].page.frames[0].page, "log"), "true:q");
    assert_eq!(p.focus.frame, Some(0));
    assert_eq!(p.frames[0].page.focus.frame, Some(0));
}

#[test]
fn leaving_a_frame_blurs_its_focused_control() {
    let mut p = framed(
        "<!doctype html><input id=t onblur=\"parent.document.getElementById('log').textContent='blurred'\">",
    );
    p.with_window(|w| {
        w.run_script(
        "var b=document.createElement('button'); b.id='outside'; b.textContent='B'; document.body.append(b);\
         document.getElementById('f').contentDocument.getElementById('t').focus();"
    )
    });
    let (x, y) = point(&p, "outside");
    p.click(x, y);
    assert_eq!(text(&p, "log"), "blurred");
    assert_eq!(p.frames[0].page.doc.focused(), None);
    assert_eq!(p.frames[0].page.focus.node, None);
}

#[test]
fn a_frame_can_remove_itself_during_a_click_listener() {
    let mut p = framed(
        "<!doctype html><button id=b onclick=\"parent.document.getElementById('f').remove()\">B</button>",
    );
    let f = &p.frames[0];
    let (x, y) = point(&f.page, "b");
    let (x, y) = (x + f.rect.x, y + f.rect.y);
    p.script_click(x, y);
    assert!(p.frames.is_empty());
    p.click(x, y);
    p.key(PageKey::Tab, KeyMods::default());
}

#[test]
fn scrolled_frame_geometry_hit_testing_and_mouse_coordinates_are_viewport_relative() {
    let mut p = framed(
        "<!doctype html><style>body{margin:0}</style><div style='height:500px'></div>\
         <button id=b onclick=\"document.getElementById('log').textContent=event.clientY\">B</button>\
         <p id=log></p><div style='height:1000px'></div>",
    );
    let r = p.frames[0].rect;
    assert_eq!(p.scroll_at(r.x + 10.0, r.y + 10.0, 0.0, 450.0), (0.0, 0.0));
    p.with_window(|w| {
        w.run_script(
            "var w=document.getElementById('f').contentWindow, b=w.document.getElementById('b');\
         document.getElementById('log').textContent=[w.scrollY,b.getBoundingClientRect().top,\
         b.offsetTop,w.document.elementFromPoint(5,55).id].join('|');",
        )
    });
    let measured = text(&p, "log");
    let values: Vec<_> = measured.split('|').collect();
    assert_eq!(values.len(), 4);
    assert_eq!(values[0], "450");
    assert!((values[1].parse::<f64>().unwrap() - 50.0).abs() < 0.001);
    assert_eq!(values[2..], ["500", "b"]);
    let r = p.frames[0].rect;
    let (x, y) = point(&p.frames[0].page, "b");
    p.script_click(r.x + x, r.y + y - 450.0);
    let client_y: f32 = text(&p.frames[0].page, "log").parse().unwrap();
    assert_eq!(client_y, (y - 450.0).floor(), "clicks tell whole pixels");
}

#[test]
fn frame_viewport_queries_flush_parent_layout_within_the_same_task() {
    let mut p = framed("<!doctype html><div id=b style='width:50vw;height:10px'></div>");
    p.with_window(|w| {
        w.run_script(
            "var f=document.getElementById('f'); f.style.width='520px';\
         document.getElementById('log').textContent=f.contentWindow.innerWidth + ':' + \
         f.contentDocument.getElementById('b').getBoundingClientRect().width;",
        )
    });
    assert_eq!(text(&p, "log"), "520:260");
}

#[test]
fn keyboard_input_restyles_focus_visible_without_moving_focus() {
    let mut p = page("<!doctype html><button id=b>B</button><p id=log></p>");
    let (x, y) = point(&p, "b");
    p.click(x, y);
    assert!(!p.doc.focus_visible());
    p.script_key_down(PageKey::Left, KeyMods::default());
    assert!(p.doc.focus_visible());
    p.with_window(|w| {
        w.run_script(
        "document.getElementById('log').textContent=document.getElementById('b').matches(':focus-visible')"
    )
    });
    assert_eq!(text(&p, "log"), "true");
}

#[test]
fn autofocus_handles_dynamic_candidates_shadow_roots_and_frames() {
    let mut p = page("<!doctype html><p id=log></p>");
    p.with_window(|w| {
        w.run_script(
            "var host=document.createElement('div');document.body.append(host);\
         host.attachShadow({mode:'closed'}).innerHTML='<input id=auto autofocus>';",
        )
    });
    assert_eq!(p.doc.attr(p.focus.node.unwrap(), "id"), Some("auto"));
    let p = framed("<!doctype html><input id=a autofocus>");
    assert_eq!(p.focus.frame, Some(0));
    let child = &p.frames[0].page;
    assert_eq!(child.focus.node, child.doc.get_element_by_id("a"));
}

#[test]
fn autofocus_skips_non_rendered_and_inert_candidates_and_respects_fragments() {
    let p = page(
        "<!doctype html><input autofocus hidden><div inert><input autofocus></div>\
         <input id=a autofocus>",
    );
    assert_eq!(p.focus.node, p.doc.get_element_by_id("a"));
    let p = Page::from_html(
        &new_client(Vec::new()),
        "<!doctype html><div id=target>target</div><input autofocus>",
        &Url::parse("http://example.test/#target").unwrap(),
        PageConfig::default(),
        200,
        false,
    );
    assert_eq!(p.focus.node, None);
}

#[test]
fn tab_skips_negative_shadow_scopes_and_non_rendered_or_inert_descendants() {
    let mut p = page(
        "<!doctype html><div tabindex=-1><template shadowrootmode=open><input></template></div>\
         <div inert><template shadowrootmode=closed><input></template></div>\
         <div style='display:none'><template shadowrootmode=open><input></template></div>\
         <div><template shadowrootmode=closed shadowrootdelegatesfocus>\
         <button id=inner>inner</button></template></div><div id=custom tabindex='1junk'>custom</div>",
    );
    p.key(PageKey::Tab, KeyMods::default());
    assert_eq!(p.doc.attr(p.focus.node.unwrap(), "id"), Some("custom"));
    p.key(PageKey::Tab, KeyMods::default());
    assert_eq!(p.doc.attr(p.focus.node.unwrap(), "id"), Some("inner"));
    assert!(p.key(PageKey::Tab, KeyMods::default()).focus_exit.is_some());
}

#[test]
fn focus_options_are_converted_in_dictionary_order_and_propagate_exceptions() {
    let mut p = page("<!doctype html><button id=b>B</button><p id=log></p>");
    p.with_window(|w| {
        w.run_script(
            "var log=[], b=document.getElementById('b');\
         b.focus({get focusVisible(){log.push('visible');return true},\
         get preventScroll(){log.push('scroll');return true}});\
         log.push(b.matches(':focus-visible'));\
         try{b.focus({get preventScroll(){throw new Error('options')}})}catch(e){log.push(e.message)}\
         document.getElementById('log').textContent=log.join(' ');",
        )
    });
    assert_eq!(text(&p, "log"), "visible scroll true options");
    assert!(p.focus_scroll.is_none());
}

#[test]
fn edited_frame_control_commits_change_when_focus_moves_to_parent() {
    let mut p = framed(
        "<!doctype html><input id=t onchange=\"parent.document.getElementById('log').textContent='committed'\">"
    );
    p.with_window(|w| {
        w.run_script(
        "var b=document.createElement('button'); b.id='outside'; b.textContent='B';document.body.append(b);\
         document.getElementById('f').contentDocument.getElementById('t').focus();"
    )
    });
    p.insert_text("edited");
    let (x, y) = point(&p, "outside");
    p.click(x, y);
    assert_eq!(text(&p, "log"), "committed");
}
