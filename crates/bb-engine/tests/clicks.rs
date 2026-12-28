//! What the user's clicks do, with the mouse and with keys (HTML §6.5.2, DOM §2.9 "activation
//! behavior"): pages hear of them, and can cancel them.
use bb_engine::{new_client, FocusKind, KeyMods, Outcome, Page, PageConfig, PageKey};
use bb_url::Url;

fn page_with(html: &str, scripting: bool) -> Page {
    let url = Url::parse("https://example.test/dir/page").unwrap();
    let config = PageConfig { viewport: (800.0, 600.0), scripting, ..Default::default() };
    // Every click is noted, with what the listeners of it see.
    let script = "var told = []; addEventListener('click', e => told.push(
        e.target.id + (e.isTrusted ? '' : '(script)') + (e.target.checked ? '+' : '')), true);
        const tell = (...types) => { for (const t of types)
          document.addEventListener(t, e => told.push(t + ' ' + e.target.id), true); };";
    let style = "body { margin: 0; font: 16px/20px sans-serif } p { margin: 0 }";
    let html = format!("<!doctype html><style>{style}</style><script>{script}</script>{html}<p id=log></p>");
    Page::from_html(&new_client(Vec::new()), &html, &url, config, 200, false)
}

fn page(html: &str) -> Page {
    page_with(html, true)
}

fn run(p: &mut Page, js: &str) {
    p.with_window(|w| {
        w.run_script(js);
    });
}

fn eval(p: &mut Page, js: &str) -> String {
    run(p, &format!("document.getElementById('log').textContent = {js}"));
    p.doc.text_content(p.doc.get_element_by_id("log").unwrap())
}

/// The clicks since the last time, and whatever else was told.
fn told(p: &mut Page) -> String {
    eval(p, "told.splice(0).join(', ')")
}

fn at(p: &Page, id: &str) -> (f32, f32) {
    let (_, [x, y, w, h]) = p.element_rects_by_id().into_iter().find(|(i, _)| i == id).unwrap();
    (x + w / 2.0, y + h / 2.0)
}

fn click(p: &mut Page, id: &str) -> Outcome {
    let (x, y) = at(p, id);
    p.click(x, y)
}

fn focus(p: &mut Page, id: &str) {
    p.focus_node(p.doc.get_element_by_id(id));
}

fn focused(p: &Page) -> String {
    let n = p.focus.node;
    n.and_then(|n| p.doc.attr(n, "id")).unwrap_or("").to_string()
}

/// As the browser does it.
fn down(p: &mut Page, k: PageKey) -> Outcome {
    match p.script_key_down(k, KeyMods::default()) {
        true => p.key_down(k, KeyMods::default()),
        false => Outcome::default(),
    }
}

fn up(p: &mut Page, k: PageKey) -> Outcome {
    let go = p.script_key_up(k, KeyMods::default());
    p.key_up(k, KeyMods::default(), go)
}

fn press(p: &mut Page, k: PageKey) -> Outcome {
    let out = down(p, k);
    let after = up(p, k);
    if after.consumed {
        after
    } else {
        out
    }
}

fn submitted(o: &Outcome) -> String {
    o.submit.as_ref().map(|(s, _)| s.request.url.href()).unwrap_or_default()
}

#[test]
fn buttons_open_popovers_and_dialogs() {
    let mut p = page(
        "<button id=a popovertarget=pop>P</button><button id=b commandfor=dlg command=show-modal>D</button>
         <div id=pop popover style='inset:300px auto auto 0'>pop</div><dialog id=dlg>dialog</dialog>",
    );
    let open = |p: &mut Page| eval(p, "pop.matches(':popover-open') + ' ' + dlg.matches(':modal')");
    click(&mut p, "a");
    assert_eq!(open(&mut p), "true false");
    click(&mut p, "a");
    assert_eq!(open(&mut p), "false false");
    focus(&mut p, "a");
    press(&mut p, PageKey::Enter);
    assert_eq!(open(&mut p), "true false");
    press(&mut p, PageKey::Space);
    assert_eq!(open(&mut p), "false false");
    focus(&mut p, "b");
    press(&mut p, PageKey::Space);
    assert_eq!(open(&mut p), "false true");
    assert_eq!(told(&mut p), "a, a, a, a, b");
}

#[test]
fn a_click_on_a_label_is_one_on_its_control() {
    let mut p = page(
        "<label id=l>label <input type=checkbox id=c></label><label id=m for=t>text</label><input id=t>
         <label id=n for=s>select</label><select id=s><option>1<option>2</select>
         <script>tell('input', 'change')</script>",
    );
    let c = |p: &mut Page| eval(p, "c.checked");
    let (x, y) = (3.0, at(&p, "l").1);
    p.click(x, y);
    // (Checkedness changes before the listeners run.)
    assert_eq!(told(&mut p), "l, c+, input c, change c");
    assert_eq!((c(&mut p), focused(&p)), ("true".into(), "c".into()));
    click(&mut p, "c");
    assert_eq!(told(&mut p), "c, input c, change c");
    run(&mut p, "c.onclick = e => e.preventDefault()");
    p.click(x, y);
    assert_eq!(told(&mut p), "l, c+");
    assert_eq!(c(&mut p), "false");
    click(&mut p, "m");
    assert_eq!((told(&mut p), focused(&p)), ("m, t".into(), "t".into()));
    assert!(click(&mut p, "n").popup.is_some());
    assert_eq!((told(&mut p), focused(&p)), ("n, s".into(), "s".into()));
    run(&mut p, "s.onclick = e => e.preventDefault()");
    assert!(click(&mut p, "n").popup.is_none());
    run(&mut p, "s.onclick = null; told = []");
    assert_eq!(click(&mut p, "s").popup.expect("its list").items.len(), 2);
    assert!(press(&mut p, PageKey::Space).popup.is_some());
}

#[test]
fn space_clicks_when_it_is_let_go_of() {
    let mut p = page("<button id=a>A</button><input type=checkbox id=c><input id=t>");
    let active = |p: &mut Page| eval(p, "[...document.querySelectorAll(':active')].map(e => e.id).join()");
    focus(&mut p, "a");
    down(&mut p, PageKey::Space);
    down(&mut p, PageKey::Space); // (It is held.)
    assert_eq!((told(&mut p), active(&mut p)), (String::new(), "a".into()));
    up(&mut p, PageKey::Space);
    assert_eq!((told(&mut p), active(&mut p)), ("a".into(), String::new()));
    // Not if the focus goes elsewhere meanwhile, or the window has it no longer.
    down(&mut p, PageKey::Space);
    run(&mut p, "c.focus()");
    assert_eq!(active(&mut p), "");
    up(&mut p, PageKey::Space);
    p.set_window_focus(true);
    down(&mut p, PageKey::Space);
    p.set_window_focus(false);
    assert_eq!(active(&mut p), "");
    up(&mut p, PageKey::Space);
    assert_eq!((told(&mut p), eval(&mut p, "c.checked")), (String::new(), "false".into()));
    press(&mut p, PageKey::Space);
    assert_eq!((told(&mut p), eval(&mut p, "c.checked")), ("c+".into(), "true".into()));
}

#[test]
fn pages_cancel_keys() {
    let mut p = page(
        "<button id=a>A</button><script>tell('keydown', 'keypress', 'keyup');
         let stop = ''; for (const t of ['keydown', 'keypress', 'keyup'])
           a.addEventListener(t, e => { if (stop === t) e.preventDefault(); });</script>",
    );
    focus(&mut p, "a");
    let mut with = |stop: &str, k: PageKey| {
        run(&mut p, &format!("stop = '{stop}'"));
        press(&mut p, k);
        told(&mut p)
            .replace("down a", "down")
            .replace("press a", "press")
            .replace("up a", "up")
            .replace("key", "")
    };
    assert_eq!(with("", PageKey::Enter), "down, press, a, up");
    assert_eq!(with("", PageKey::Space), "down, press, up, a");
    assert_eq!(with("keydown", PageKey::Enter), "down, up");
    assert_eq!(with("keydown", PageKey::Space), "down, up");
    assert_eq!(with("keypress", PageKey::Enter), "down, press, up");
    assert_eq!(with("keypress", PageKey::Space), "down, press, up, a");
    assert_eq!(with("keyup", PageKey::Space), "down, press, up");
}

#[test]
fn a_click_by_key_is_of_no_pointer() {
    let mut p = page(
        "<button id=a>A</button><script>var of = e => [e.constructor.name, e.pointerId, e.pointerType,
           e.detail, e.button, e.shiftKey, e.isTrusted, navigator.userActivation.isActive].join();
         a.onclick = e => told = [of(e)]; a.onkeypress = e => told = [e.key, e.charCode, e.keyCode, e.repeat];
         </script>",
    );
    focus(&mut p, "a");
    let m = KeyMods { shift: true, repeat: true, ..Default::default() };
    assert!(p.script_key_down(PageKey::Enter, m));
    assert_eq!(eval(&mut p, "told.join()"), "Enter,13,13,true");
    p.key_down(PageKey::Enter, m);
    assert_eq!(eval(&mut p, "told.join()"), "PointerEvent,-1,,0,0,true,true,true");
}

#[test]
fn arrows_click_radio_buttons() {
    let mut p = page(
        "<input type=radio name=r id=a checked><input type=radio name=r id=b><input type=radio name=r id=c>
         <script>tell('change')</script>",
    );
    focus(&mut p, "a");
    press(&mut p, PageKey::Right);
    assert_eq!((told(&mut p), focused(&p)), ("b+, change b".into(), "b".into()));
    press(&mut p, PageKey::Space);
    assert_eq!(told(&mut p), "b+");
    run(&mut p, "c.onclick = e => e.preventDefault()");
    press(&mut p, PageKey::Down);
    assert_eq!((told(&mut p), eval(&mut p, "b.checked")), ("c+".into(), "true".into()));
}

#[test]
fn enter_in_a_field_clicks_the_default_button() {
    let mut p = page(
        "<form action=/go id=f><input id=t name=t><input type=checkbox id=c name=c>
           <button type=button>no</button><button id=s name=s value=1>go</button></form>
         <form action=/two id=g><input id=u name=u></form>
         <form id=h><input id=v><button disabled id=d>go</button></form>
         <script>tell('change', 'submit')</script>",
    );
    focus(&mut p, "t");
    p.insert_text("x");
    let out = press(&mut p, PageKey::Enter);
    assert_eq!(submitted(&out), "https://example.test/go?t=x&s=1");
    assert_eq!(told(&mut p), "change t, s, submit f");
    // The change has been told of.
    press(&mut p, PageKey::Enter);
    assert_eq!(told(&mut p), "s, submit f");
    focus(&mut p, "c");
    assert_eq!(submitted(&press(&mut p, PageKey::Enter)), "https://example.test/go?t=x&s=1");
    run(&mut p, "s.onclick = e => e.preventDefault(); told = []");
    assert_eq!(submitted(&press(&mut p, PageKey::Enter)), "");
    assert_eq!(told(&mut p), "s");
    focus(&mut p, "u");
    assert_eq!(submitted(&press(&mut p, PageKey::Enter)), "https://example.test/two?u=");
    assert_eq!(told(&mut p), "submit g");
    focus(&mut p, "v");
    assert_eq!(submitted(&press(&mut p, PageKey::Enter)), "");
    assert_eq!(told(&mut p), "");
}

#[test]
fn forms_are_submitted_as_scripts_see_it() {
    let mut p = page(
        "<form id=g action=/i><input type=image id=i name=i alt=x style='display:block;padding:5px 0 0 10px;width:50px;height:30px'></form>
         <dialog id=dlg open style='position:static'><form method=dialog><button id=a value=yes>OK</button></form></dialog>
         <form id=f action=/go target=there><input type=hidden name=h value=1><button id=b>go</button></form>
         <form id=r><input id=t value=1><button type=reset id=x>reset</button></form>
         <script>f.onformdata = e => e.formData.append('added', '2')</script>",
    );
    assert!(click(&mut p, "a").submit.is_none());
    assert_eq!(eval(&mut p, "dlg.open + dlg.returnValue"), "falseyes");
    let out = click(&mut p, "b");
    assert_eq!(submitted(&out), "https://example.test/go?h=1&added=2");
    assert_eq!(out.submit.unwrap().0.target, "there");
    let (_, [x, y, ..]) = p.element_rects_by_id().into_iter().find(|(i, _)| i == "i").unwrap();
    assert_eq!(submitted(&p.click(x + 17.0, y + 9.0)), "https://example.test/i?i.x=7&i.y=4");
    focus(&mut p, "i");
    assert_eq!(submitted(&press(&mut p, PageKey::Space)), "https://example.test/i?i.x=0&i.y=0");
    run(&mut p, "t.value = 2");
    click(&mut p, "x");
    assert_eq!(eval(&mut p, "t.value"), "1");
}

#[test]
fn what_is_wrong_is_shown_at_the_first_invalid_control() {
    let mut p = page(
        "<form id=f><input id=a required><input id=b required><button id=s>go</button></form>
         <script>a.oninvalid = e => e.preventDefault(); tell('submit')</script>",
    );
    assert!(click(&mut p, "s").submit.is_none());
    assert_eq!((told(&mut p), focused(&p)), ("s".into(), "b".into()));
    assert_eq!(p.validation_report.take().unwrap().1, "Please fill out this field.");
    // (Those of scripts show nothing yet.)
    run(&mut p, "a.focus(); s.click()");
    assert!(p.validation_report.is_none());
}

#[test]
fn links_are_followed_by_the_browser() {
    let mut p = page(
        "<a href=one id=a>one</a> <a href=two id=b target=x><button id=c type=button>button</button> <i id=i>two</i></a>
         <details id=d><summary id=s>sum</summary><p>text</p><summary id=z>not</summary></details>",
    );
    let href = |o: &Outcome| o.follow.as_ref().map(|h| h.url.href()).unwrap_or_default();
    assert_eq!(href(&click(&mut p, "a")), "https://example.test/dir/one");
    focus(&mut p, "b");
    let out = press(&mut p, PageKey::Enter);
    assert_eq!((href(&out), out.follow.unwrap().target), ("https://example.test/dir/two".into(), "x".into()));
    assert_eq!(href(&click(&mut p, "i")), "https://example.test/dir/two");
    // The button is what is clicked.
    assert_eq!(href(&click(&mut p, "c")), "");
    run(&mut p, "a.onclick = e => e.preventDefault()");
    assert_eq!(href(&click(&mut p, "a")), "");
    focus(&mut p, "a");
    assert_eq!(href(&press(&mut p, PageKey::Enter)), "");
    click(&mut p, "s");
    assert_eq!(eval(&mut p, "d.open"), "true");
    click(&mut p, "z");
    assert_eq!(eval(&mut p, "d.open"), "true");
    focus(&mut p, "s");
    press(&mut p, PageKey::Enter);
    assert_eq!(eval(&mut p, "d.open"), "false");
}

#[test]
fn clicks_in_frames_say_which() {
    let mut p = page(
        "<iframe style='border:0;display:block;width:300px;height:100px' srcdoc=\"<style>body{margin:0}</style>
           <form action=/go><button id=b style='display:block;width:50px;height:20px'>go</button></form>
           <a href=/link id=a style='display:block;height:20px'>link</a>\"></iframe>",
    );
    assert_eq!(p.click(20.0, 10.0).submit.expect("a submission").1, [0]);
    let hit = p.click(10.0, 30.0 + 16.0).follow.or_else(|| p.click(10.0, 30.0).follow).expect("a link");
    assert_eq!(hit.url.href(), "https://example.test/link");
    assert_eq!(hit.frame_path, [0]);
    let child = &mut p.frames[0].page;
    let a = child.doc.get_element_by_id("a");
    child.focus_node(a);
    p.focus.frame = Some(0);
    assert_eq!(press(&mut p, PageKey::Enter).follow.expect("a link").frame_path, [0]);
}

#[test]
fn without_scripts_they_do_the_same() {
    let mut p = page_with(
        "<form action=/go><input type=checkbox id=c name=c><label id=l for=c>label</label><input id=t name=t>
           <button id=b>go</button></form><a id=a href=one>one</a>
         <details id=d><summary id=s>sum</summary>text</details>",
        false,
    );
    let on = |p: &Page| p.doc.checkedness(p.doc.get_element_by_id("c").unwrap());
    click(&mut p, "l");
    assert!(on(&p));
    assert_eq!(p.focused().unwrap().0, FocusKind::Checkbox);
    down(&mut p, PageKey::Space);
    assert!(on(&p));
    up(&mut p, PageKey::Space);
    assert!(!on(&p));
    assert_eq!(submitted(&click(&mut p, "b")), "https://example.test/go?t=");
    focus(&mut p, "t");
    assert_eq!(submitted(&press(&mut p, PageKey::Enter)), "https://example.test/go?t=");
    assert_eq!(click(&mut p, "a").follow.unwrap().url.href(), "https://example.test/dir/one");
    focus(&mut p, "a");
    assert_eq!(press(&mut p, PageKey::Enter).follow.unwrap().url.href(), "https://example.test/dir/one");
    let details = p.doc.get_element_by_id("d").unwrap();
    click(&mut p, "s");
    assert!(p.doc.attr(details, "open").is_some());
    press(&mut p, PageKey::Space);
    assert!(p.doc.attr(details, "open").is_none());
}
