//! The dialog element (HTML §4.11.4): show and showModal (focus, `:modal`, inertness),
//! close with a return value and the close event, requestClose and cancel, closedBy,
//! method=dialog form submission and dialog commands.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn run(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn modal_dialogs_focus_close_and_events() {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    w.load_html(
        "<!doctype html><body><button id=outside>o</button><dialog id=d><input id=i><button id=x autofocus>x</button>\
         <form method=dialog><button id=s value=ok>s</button></form></dialog><dialog id=e></dialog>",
    );
    let got = run(
        &mut w,
        "var log = []; const out = []; const d = document.getElementById('d'), e = document.getElementById('e'); \
         d.addEventListener('close', () => log.push('close ' + d.returnValue)); \
         d.addEventListener('cancel', ev => { log.push('cancel ' + ev.cancelable); ev.preventDefault(); }); \
         document.getElementById('outside').focus(); \
         out.push(d.closedBy); d.showModal(); \
         out.push(document.activeElement.id, d.matches(':modal'), d.open, d.closedBy); \
         document.getElementById('outside').focus(); out.push(document.activeElement.id); \
         try { d.show(); } catch (err) { out.push(err.name); } \
         d.requestClose('no'); out.push(d.open); \
         document.getElementById('s').click(); out.push(d.open, d.returnValue, document.activeElement.id); \
         e.show(); out.push(document.activeElement.id, e.matches(':modal')); e.close(); \
         out.join('|')",
    );
    assert_eq!(got, "none|x|true|true|closerequest|x|InvalidStateError|true|false|ok|outside|e|false");
    w.run_tasks();
    assert_eq!(run(&mut w, "log.join(',')"), "cancel true,close ok");
}
