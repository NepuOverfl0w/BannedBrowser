//! What is in a `<button>` is laid out (HTML §15.5.14) and can be pointed at.
use bb_engine::{new_client, Mouse, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    let config = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    let style = "body { margin: 0; font: 16px/20px sans-serif }
                 button, input { font: inherit; margin: 0; padding: 0; border: 0 }";
    let html = format!("<!doctype html><style>{style}</style>{html}<p id=log></p>");
    Page::from_html(&new_client(Vec::new()), &html, &url, config, 200, false)
}

/// What the script expression comes to, as text.
fn eval(p: &mut Page, js: &str) -> String {
    p.with_window(|w| {
        w.run_script(&format!(
            "{{ const box = id => {{ const r = document.getElementById(id).getBoundingClientRect();
                 return [r.x, r.y, r.width, r.height].map(Math.round).join(); }};
             log.textContent = {js}; }}"
        ));
    });
    p.doc.text_content(p.doc.get_element_by_id("log").unwrap())
}

#[test]
fn contents_have_boxes_in_the_middle() {
    let mut p = page(
        "<button id=a style='display:block;width:100px;height:60px'>
           <span id=i style='display:inline-block;width:20px;height:20px;vertical-align:top'></span></button>
         <button id=b style='display:block'><div id=d style='width:70px;height:30px'></div></button>",
    );
    let boxes = eval(&mut p, "['a', 'i', 'b', 'd'].map(box).join(' ')");
    assert_eq!(boxes, "0,0,100,60 40,20,20,20 0,60,70,30 0,60,70,30");
}

#[test]
fn contents_too_high_for_the_button_start_at_its_top() {
    let mut p = page(
        "<button id=a style='display:block;height:20px'><div id=d style='width:70px;height:50px'></div></button>",
    );
    assert_eq!(eval(&mut p, "box('a') + ' ' + box('d')"), "0,0,70,20 0,0,70,50");
}

#[test]
fn a_button_is_only_as_wide_as_it_needs_to_be() {
    let mut p = page(
        "<style>i { display: block; width: 50px; height: 10px }</style>
         <button id=a style='display:block'><i></i></button>
         <button id=b style='display:block;min-width:80px'><i></i></button>
         <button id=c style='display:block;max-width:30px'><i></i></button>
         <div style='position:relative;height:100px'>
           <button id=d style='position:absolute;left:0;right:0;top:0;bottom:0'><i></i></button></div>",
    );
    let boxes = eval(&mut p, "['a', 'b', 'c', 'd'].map(box).join(' ')");
    assert_eq!(boxes, "0,0,50,10 0,10,80,10 0,20,30,10 0,30,50,10");
}

#[test]
fn a_flex_button_and_one_stretched_in_a_flex_container() {
    let mut p = page(
        "<button id=a style='display:flex;width:100px;height:40px;justify-content:space-between'>
           <i id=i style='width:10px'></i><i id=j style='width:10px'></i></button>
         <div style='display:flex;height:60px'>
           <button id=b><i id=k style='display:block;width:10px;height:10px'></i></button></div>",
    );
    let boxes = eval(&mut p, "['a', 'i', 'j', 'b', 'k'].map(box).join(' ')");
    assert_eq!(boxes, "0,0,100,40 0,0,10,40 90,0,10,40 0,40,10,60 0,65,10,10");
}

#[test]
fn what_is_positioned_in_a_button_isnt_centered() {
    let mut p = page(
        "<style>button { position: relative; width: 100px } i { display: block; width: 10px; height: 10px }
           .p { position: absolute; top: 0; left: 0 } .q { position: absolute; bottom: 0; right: 0 }</style>
         <button id=a style='display:block;height:60px'><i id=i></i><i id=j class=p></i><i id=k class=q></i></button>
         <div style='display:flex;height:60px'>
           <button id=b><i id=l></i><i id=m class=p></i><i id=n class=q></i></button></div>",
    );
    let boxes = eval(&mut p, "['i', 'j', 'k', 'l', 'm', 'n'].map(box).join(' ')");
    assert_eq!(boxes, "0,25,10,10 0,0,10,10 90,50,10,10 0,85,10,10 0,60,10,10 90,110,10,10");
}

#[test]
fn what_is_in_a_button_is_clicked_and_presses_it() {
    let mut p = page(
        "<button id=a style='display:block;width:100px;height:40px'>
           <i id=i style='display:block;width:100px;height:20px'></i></button>
         <script>let told = '';
           for (const type of ['mousedown', 'click'])
             a.addEventListener(type, e => { told += type + ' ' + e.target.id + a.matches(':active') + ' '; });
         </script>",
    );
    p.press(50.0, 20.0, &Mouse::default());
    assert!(p.release(50.0, 20.0, &Mouse::default(), true));
    p.press(50.0, 3.0, &Mouse::default());
    p.release(50.0, 3.0, &Mouse::default(), true);
    assert_eq!(eval(&mut p, "told").trim(), "mousedown itrue click ifalse mousedown atrue click afalse");
    assert_eq!(eval(&mut p, "document.activeElement.id"), "a");
}

#[test]
fn a_button_in_a_form_submits_it_by_what_is_in_it() {
    let mut p = page(
        "<form id=f onsubmit='told = event.submitter.id; return false'>
           <button id=a style='display:block'><i id=i style='display:block;width:40px;height:20px'></i></button>
         </form><script>var told = '';</script>",
    );
    p.press(20.0, 10.0, &Mouse::default());
    p.release(20.0, 10.0, &Mouse::default(), true);
    p.click(20.0, 10.0);
    assert_eq!(eval(&mut p, "told"), "a");
}

#[test]
fn controls_without_a_box_of_their_own_show_nothing() {
    let mut p = page(
        "<style>.c { display: contents }</style><input id=a class=c type=button value=x>
         <button id=b class=c><i id=i style='display:block;width:40px;height:20px'></i></button>",
    );
    let js = "getComputedStyle(a).display + ' ' + getComputedStyle(b).display + ' ' + box('i')";
    assert_eq!(eval(&mut p, js), "none contents 0,0,40,20");
}
