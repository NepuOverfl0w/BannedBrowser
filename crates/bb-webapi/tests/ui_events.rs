//! UI event interfaces (Pointer Events §4.1, UI Events §5.5) and timer nesting (HTML §8.6).
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

/// A clock the test moves.
#[derive(Default)]
struct Clock {
    now: Cell<f64>,
}

impl Embedder for Clock {
    fn now_ms(&self) -> f64 {
        self.now.get()
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no external scripts".into())
    }
}

fn window_with(clock: Rc<Clock>) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/page.html").unwrap(), clock);
    w.load_html("<!doctype html><body>");
    w
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn pointer_and_input_events_have_their_interfaces() {
    let mut w = window_with(Rc::new(Clock::default()));
    let out = eval(
        &mut w,
        "var p = new PointerEvent('pointerdown', {pointerType: 'mouse', pressure: 0.1, isPrimary: true, button: 2});\
         var i = new InputEvent('input', {data: 'x', inputType: 'insertText'});\
         var r; try { new PointerEvent('x', {pressure: NaN}); r = 'accepted'; } catch (e) { r = e.name; }\
         [p instanceof MouseEvent, p.pointerType, p.pressure === Math.fround(0.1), p.width, p.isPrimary, p.button,\
          p.altitudeAngle === Math.PI / 2, p.getCoalescedEvents().length, i instanceof UIEvent, i.data, i.inputType,\
          new InputEvent('input').data, r].join(' ')",
    );
    assert_eq!(out, "true mouse true 1 true 2 true 0 true x insertText  TypeError");
}

#[test]
fn nested_timers_wait_at_least_4ms_after_five_levels() {
    // HTML §8.6: the virtual clock here only moves to the next timer, so the times seen
    // are the timeouts the timers got.
    let clock = Rc::new(Clock::default());
    let mut w = window_with(clock.clone());
    eval(
        &mut w,
        "var result, times = [], start = performance.now();\
         function step() {\
           times.push(Math.round(performance.now() - start));\
           if (times.length < 8) setTimeout(step, 0); else result = times.join(' ');\
         }\
         setTimeout(step, 0);",
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.run_tasks();
        if let Ok(Value::String(s)) = w.vm.run_script("result") {
            assert_eq!(bb_js::vm::to_rust(&s), "0 0 0 0 0 0 4 8");
            break;
        }
        // Move the clock to the next timer.
        if let Some(due) = w.next_timer_due() {
            clock.now.set(clock.now.get().max(due));
        }
        assert!(Instant::now() < deadline, "timed out");
    }
}
