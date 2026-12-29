//! Scrolling a window's viewport (CSSOM View §4, §6 and §13.2): methods, events, promises, the
//! user's part in it, and session history.
use std::cell::Cell;
use std::rc::Rc;

use bb_dom::{Document, NodeId};
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{BoxInfo, Embedder, Window};

/// A document that is 1,000 x 3,000 px, in which each element with an id `yN` sits N px down.
#[derive(Default)]
struct Tall {
    now: Cell<f64>,
}

impl Embedder for Tall {
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn viewport(&self) -> (f64, f64) {
        (800.0, 600.0)
    }
    fn scroll_size(&self, _: &Document) -> Option<(f64, f64)> {
        Some((1000.0, 3000.0))
    }
    fn box_info(&self, doc: &Document, node: NodeId, _: (f64, f64)) -> Option<BoxInfo> {
        let y: f64 = doc.attr(node, "id")?.strip_prefix('y')?.parse().ok()?;
        Some(BoxInfo {
            border: [0.0, y, 100.0, 50.0],
            plain: [0.0, y, 100.0, 50.0],
            to_padding: None,
            client: [0.0, 0.0, 100.0, 50.0],
            scroll: (100.0, 50.0),
            contains_fixed: false,
            range: (doc.attr(node, "class") == Some("tall")).then_some([(0.0, 0.0), (0.0, 450.0)]),
            scrolled: (0.0, 0.0),
            user_scrolls: (false, false),
            fixed: doc.attr(node, "class") == Some("fixed"),
            stuck: (0.0, 0.0),
        })
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

fn window(url: &str) -> (Window, Rc<Tall>) {
    let e = Rc::new(Tall::default());
    let mut w = Window::new(Url::parse(url).unwrap(), e.clone());
    w.load_html(
        "<!doctype html><body><p id=y1000><p id=y2900><script>var log = [];\
         for (const t of ['scroll', 'scrollend']) document.addEventListener(t, () => log.push(t + scrollY));\
         </script>",
    );
    w.fire_load();
    (w, e)
}

fn eval(w: &mut Window, src: &str) -> String {
    let r = w.vm.run_script(&format!("String({src})"));
    w.vm.run_jobs();
    match r {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

/// Rendering updates, 50 ms apart.
fn frames(w: &mut Window, e: &Tall, n: usize) {
    for _ in 0..n {
        e.now.set(e.now.get() + 50.0);
        w.run_tasks();
        w.run_animation_frames();
    }
}

#[test]
fn positions_stay_within_the_document() {
    let (mut w, _) = window("https://example.test/");
    assert_eq!(eval(&mut w, "(scrollTo(50, 700), [scrollX, scrollY, pageYOffset])"), "50,700,700");
    assert_eq!(eval(&mut w, "(scrollTo(1e9, 1e9), [scrollX, scrollY])"), "200,2400");
    assert_eq!(eval(&mut w, "(scrollBy({ top: -400 }), [scrollX, scrollY])"), "200,2000");
    assert_eq!(eval(&mut w, "(scrollTo(NaN, -5), [scrollX, scrollY])"), "0,0");
    let root = "(document.scrollingElement.scrollTop = 120, [scrollY, document.body.scrollTop])";
    assert_eq!(eval(&mut w, root), "120,0");
    assert_eq!(eval(&mut w, "document.getElementById('y1000').getBoundingClientRect().top"), "880");
}

#[test]
fn events_come_with_the_next_frame() {
    let (mut w, e) = window("https://example.test/");
    assert_eq!(eval(&mut w, "(scrollTo(0, 100), scrollTo(0, 200), log)"), "");
    frames(&mut w, &e, 1);
    assert_eq!(eval(&mut w, "log"), "scroll200,scrollend200");
    // Nothing moves: nothing fires.
    assert_eq!(eval(&mut w, "(log = [], scrollTo(0, 200), log)"), "");
    frames(&mut w, &e, 3);
    assert_eq!(eval(&mut w, "log"), "");
}

#[test]
fn a_smooth_scroll_takes_time_and_settles_its_promise() {
    let (mut w, e) = window("https://example.test/");
    eval(&mut w, "scrollTo({ top: 1000, behavior: 'smooth' }).then(r => log.push('done' + r.interrupted))");
    frames(&mut w, &e, 1);
    let y: f64 = eval(&mut w, "scrollY").parse().unwrap();
    assert!(y > 0.0 && y < 1000.0, "{y}");
    frames(&mut w, &e, 6);
    assert_eq!(eval(&mut w, "[scrollY, log.slice(-2)]"), "1000,scrollend1000,donefalse");
    // The user takes over.
    eval(&mut w, "(log = [], scrollTo({ top: 0, behavior: 'smooth' }))");
    bb_webapi::scroll::scrolled_by_user(&w.host, 0.0, 1200.0);
    frames(&mut w, &e, 6);
    assert_eq!(eval(&mut w, "[scrollY, log]"), "1200,scroll1200,scrollend1200");
}

#[test]
fn elements_scroll_into_view() {
    let (mut w, _) = window("https://example.test/");
    let into = |w: &mut Window, arg: &str| {
        eval(w, &format!("(document.getElementById('y1000').scrollIntoView({arg}), scrollY)"))
    };
    assert_eq!(into(&mut w, ""), "1000");
    assert_eq!(into(&mut w, "false"), "450");
    assert_eq!(into(&mut w, "{ block: 'center' }"), "725");
    // It shows already.
    assert_eq!(into(&mut w, "{ block: 'nearest' }"), "725");
}

#[test]
fn fragments_have_a_target_and_history_a_position() {
    let (mut w, e) = window("https://example.test/#y1000");
    let state = "[scrollY, document.querySelector(':target')?.id]";
    assert_eq!(eval(&mut w, state), "1000,y1000");
    assert_eq!(eval(&mut w, &format!("(location.hash = 'y2900', {state})")), "2400,y2900");
    eval(&mut w, "(scrollTo(0, 1500), history.back())");
    frames(&mut w, &e, 3);
    assert_eq!(eval(&mut w, state), "1000,y1000");
    eval(&mut w, "history.forward()");
    frames(&mut w, &e, 3);
    assert_eq!(eval(&mut w, state), "1500,y2900");
    // The page sees to it itself, for the entry that says so.
    eval(&mut w, "(history.scrollRestoration = 'manual', scrollTo(0, 70), history.back())");
    frames(&mut w, &e, 3);
    assert_eq!(eval(&mut w, state), "1000,y1000");
    eval(&mut w, "history.forward()");
    frames(&mut w, &e, 3);
    assert_eq!(eval(&mut w, state), "1000,y2900");
    assert_eq!(eval(&mut w, &format!("(location.hash = '', {state})")), "0,");
}

/// `position: fixed`: scrolling the viewport doesn't move the element in it, so there is nothing
/// to scroll to either; its offsets are measured from the viewport.
#[test]
fn what_is_fixed_stays_in_the_viewport() {
    let (mut w, _) = window("https://example.test/");
    let at = "[f.getBoundingClientRect().top, f.offsetTop, scrollY].join()";
    eval(
        &mut w,
        "(f = document.body.appendChild(document.createElement('p')), f.id = 'y40', f.className = 'fixed')",
    );
    assert_eq!(eval(&mut w, at), "40,40,0");
    eval(&mut w, "scrollTo(0, 700)");
    assert_eq!(eval(&mut w, at), "40,40,700");
    eval(&mut w, "f.scrollIntoView()");
    assert_eq!(eval(&mut w, at), "40,40,700");
}

/// A frame that comes so late that a smooth scroll is over at once has both events in it: an
/// element that the first one's listener removes doesn't get the second.
#[test]
fn no_scrollend_at_a_removed_element() {
    for (remove, heard) in [(true, "scroll"), (false, "scroll,scrollend")] {
        let (mut w, e) = window("https://a.test/");
        eval(
            &mut w,
            &format!(
                "(() => {{ const p = document.querySelector('p'); p.className = 'tall'; log = [];\
                 p.onscroll = () => {{ log.push('scroll'); if ({remove}) p.remove(); }};\
                 p.onscrollend = () => log.push('scrollend');\
                 p.scrollTo({{top: 200, behavior: 'smooth'}}); }})()"
            ),
        );
        e.now.set(60_000.0);
        w.run_animation_frames();
        assert_eq!(eval(&mut w, "log"), heard);
    }
}
