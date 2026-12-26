//! Web Animations: `element.animate()` and the interfaces around it, without a style engine
//! (bb-engine's and bb-style's tests have the styles).
use std::cell::Cell;
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

#[derive(Default)]
struct Page {
    now: Cell<f64>,
}

impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

struct Test {
    page: Rc<Page>,
    window: Window,
}

impl Test {
    fn new(html: &str) -> Test {
        let page = Rc::new(Page::default());
        let mut window = Window::new(Url::parse("https://example.test/").unwrap(), page.clone());
        window.load_html(html);
        window.settle_frames();
        Test { page, window }
    }

    fn eval(&mut self, src: &str) -> String {
        match self.window.vm.run_script(src) {
            Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
            Ok(v) => format!("{v:?}"),
            Err(e) => panic!("{}", self.window.vm.describe(&e)),
        }
    }

    /// A frame at `now`.
    fn frame(&mut self, now: f64) {
        self.page.now.set(now);
        self.window.run_animation_frames();
    }
}

#[test]
fn it_plays_from_its_first_frame_and_finishes() {
    let mut t = Test::new("<!doctype html><body><div id=d></div>");
    t.eval(
        "var log = []; var a = d.animate({opacity: [0, 1]}, 100);\
         a.ready.then(() => log.push('ready ' + a.startTime));\
         a.finished.then(() => log.push('finished'));\
         a.onfinish = e => log.push(`${e.type} ${e.currentTime} ${e.timelineTime}`);\
         a.oncancel = e => log.push(`${e.type} ${e.currentTime}`);",
    );
    assert_eq!(
        t.eval("`${a.playState} ${a.pending} ${a.currentTime} ${a.startTime}`"),
        "running true 0 null"
    );
    assert!(t.window.has_animation_frames());
    t.frame(1000.0);
    t.frame(1050.0);
    let half = "`${a.playState} ${a.pending} ${a.currentTime} ${a.effect.getComputedTiming().progress}`";
    assert_eq!(t.eval(half), "running false 50 0.5");
    assert_eq!(
        t.eval("d.getAnimations().length + ' ' + document.getAnimations()[0].effect.target.id"),
        "1 d"
    );
    t.frame(1200.0);
    assert_eq!(t.eval("`${a.playState} ${a.currentTime} ${d.getAnimations().length}`"), "finished 100 0");
    assert_eq!(t.eval("log.join()"), "ready 1000,finished,finish 100 1200");
    // Without anything to do it asks for no more frames.
    assert!(!t.window.has_animation_frames());
}

#[test]
fn finish_and_cancel_keep_their_order() {
    let mut t = Test::new("<!doctype html><body><div id=d></div>");
    t.eval("var log = []; var a = d.animate(null, 1e5); a.onfinish = a.oncancel = e => log.push(e.type);");
    t.frame(132.9385);
    t.eval("a.finish(); a.cancel(); log.push(a.playState);");
    t.frame(150.0);
    assert_eq!(t.eval("log.join()"), "idle,finish,cancel");
}

#[test]
fn frames_can_share_their_animations() {
    let frame = "srcdoc='<!doctype html><body><div id=e></div>'";
    let mut t = Test::new(&format!(
        "<!doctype html><body><iframe id=f {frame}></iframe><iframe id=g {frame}></iframe>"
    ));
    // The element's window has the objects, whoever calls; the timeline is another window's.
    let out = t.eval(
        "var [F, G] = [f.contentWindow, g.contentWindow]; var e = F.document.getElementById('e');\
         var a = Element.prototype.animate.call(e, {opacity: [0, 1]}, {duration: 100, timeline: G.document.timeline});\
         [a instanceof F.Animation, a.effect instanceof F.KeyframeEffect, a.effect.target === e,\
          a.timeline === G.document.timeline, F.document.getAnimations()[0] === a,\
          document.getAnimations().length].join()",
    );
    assert_eq!(out, "true,true,true,true,true,0");
    t.frame(10.0);
    t.frame(60.0);
    assert_eq!(
        t.eval("`${a.pending} ${a.currentTime} ${a.effect.getComputedTiming().progress}`"),
        "false 50 0.5"
    );
    // An animation whose element moves to another document goes with it.
    assert_eq!(t.eval("document.body.append(e); document.getAnimations()[0] === a"), "Bool(true)");
    // Without its timeline's window it has no time.
    t.eval("g.remove()");
    assert_eq!(t.eval("`${a.currentTime} ${document.getAnimations().length}`"), "null 0");
}

#[test]
fn frames_in_frames_have_their_documents_whichever_window_made_them() {
    let mut t = Test::new("<!doctype html><body><iframe id=f></iframe>");
    let out = t.eval(
        "var i = document.createElement('iframe'); f.contentDocument.body.append(i);\
         `${i.contentDocument !== null} ${i.contentWindow.parent === f.contentWindow}`",
    );
    assert_eq!(out, "true true");
}

#[test]
fn a_covered_animation_is_removed() {
    let mut t = Test::new("<!doctype html><body><div id=d></div>");
    t.eval(
        "var log = []; var o = {duration: 10, fill: 'forwards'};\
         var [a, b, c] = [1, 2, 3].map(() => d.animate({opacity: 1}, o)); b.persist();\
         a.onremove = b.onremove = c.onremove = e => log.push(e.type + [a, b, c].indexOf(e.target));",
    );
    t.frame(0.0);
    t.frame(20.0);
    let state = "[a, b, c].map(x => x.replaceState).join() + ' ' + d.getAnimations().length + ' ' + log";
    assert_eq!(t.eval(state), "removed,persisted,active 2 remove0");
    // A removed one can be brought back.
    assert_eq!(t.eval("a.persist(); d.getAnimations()[0] === a"), "Bool(true)");
}

#[test]
fn keyframes_and_timing_are_checked() {
    let mut t = Test::new("<!doctype html><body><div id=d></div>");
    let failing = |t: &mut Test, src: &str| {
        t.eval(&format!("(() => {{ try {{ {src} }} catch (e) {{ return e.name }} return 'fine' }})()"))
    };
    for src in [
        "d.animate({opacity: 1}, {duration: -1})",
        "d.animate({opacity: 1}, {iterations: NaN})",
        "d.animate({opacity: 1}, {easing: 'jump'})",
        "d.animate([{offset: 0.5}, {offset: 0.2}], 1)",
        "d.animate('opacity', 1)",
        "d.animate({opacity: 1}, {pseudoElement: ''}).effect.updateTiming({fill: 'x'})",
    ] {
        assert!(matches!(failing(&mut t, src).as_str(), "TypeError" | "SyntaxError"), "{src}");
    }
    assert_eq!(failing(&mut t, "d.animate(null, {pseudoElement: '::nothing'})"), "SyntaxError");
    assert_eq!(
        failing(&mut t, "d.animate(null, {iterations: 1/0, duration: 1}).finish()"),
        "InvalidStateError"
    );
    let out = t.eval(
        "JSON.stringify(d.animate({left: ['1px', '3px'], opacity: ['0', 'no', '1']}, 5).effect.getKeyframes())",
    );
    assert_eq!(
        out,
        "[{\"offset\":null,\"computedOffset\":0,\"easing\":\"linear\",\"composite\":\"auto\",\"left\":\"1px\",\"opacity\":\"0\"},\
          {\"offset\":null,\"computedOffset\":0.5,\"easing\":\"linear\",\"composite\":\"auto\"},\
          {\"offset\":null,\"computedOffset\":1,\"easing\":\"linear\",\"composite\":\"auto\",\"left\":\"3px\",\"opacity\":\"1\"}]"
    );
}
