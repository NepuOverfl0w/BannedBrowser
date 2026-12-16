//! The popover attribute (HTML §6.12): showing and hiding, beforetoggle and (coalesced)
//! toggle events, the auto stack, popovertarget invokers, removal and attribute changes.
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

fn window(html: &str) -> Window {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    w.load_html(html);
    w
}

fn run(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

#[test]
fn show_hide_toggle_and_events() {
    let mut w = window("<!doctype html><body><div popover id=a>a<div popover id=b>b</div></div><div popover=manual id=m></div>");
    let got = run(
        &mut w,
        "var log = []; const a = document.getElementById('a'), b = document.getElementById('b'), m = document.getElementById('m'); \
         for (const p of [a, b, m]) { p.onbeforetoggle = e => log.push('bt ' + p.id + ' ' + e.newState); \
           p.addEventListener('toggle', e => log.push('t ' + p.id + ' ' + e.oldState + '>' + e.newState)); } \
         const out = [a.popover, m.popover, String(document.createElement('div').popover)]; \
         a.showPopover(); b.showPopover(); m.showPopover(); \
         out.push(a.matches(':popover-open'), b.matches(':popover-open'), m.matches(':popover-open')); \
         a.hidePopover(); out.push(b.matches(':popover-open'), m.matches(':popover-open')); \
         out.push(m.togglePopover(), m.togglePopover(true)); \
         try { document.createElement('div').showPopover(); } catch (e) { out.push(e.name); } \
         const d = document.createElement('div'); d.popover = 'auto'; \
         try { d.showPopover(); } catch (e) { out.push(e.name); } d.hidePopover(); \
         out.join('|')",
    );
    assert_eq!(
        got,
        "auto|manual|null|true|true|true|false|true|false|true|NotSupportedError|InvalidStateError"
    );
    w.run_tasks();
    let log = run(&mut w, "log.join(',')");
    // Hiding a hides b first (the stack above it); each popover's toggle tasks coalesce into
    // one event keeping the first old state, queued where its last task was.
    assert_eq!(
        log,
        "bt a open,bt b open,bt m open,bt b closed,bt a closed,bt m closed,bt m open,\
         t b closed>closed,t a closed>closed,t m closed>open"
    );
}

#[test]
fn invokers_removal_and_attribute_changes() {
    let mut w = window(
        "<!doctype html><body><button id=btn popovertarget=p>go</button><div popover id=p>p</div>\
         <button id=hide popovertarget=p popovertargetaction=hide></button>",
    );
    let got = run(
        &mut w,
        "const p = document.getElementById('p'), btn = document.getElementById('btn'); const out = []; \
         out.push(btn.popoverTargetElement === p, btn.popoverTargetAction); \
         btn.click(); out.push(p.matches(':popover-open')); \
         document.getElementById('hide').click(); out.push(p.matches(':popover-open')); \
         btn.click(); p.remove(); out.push(p.matches(':popover-open')); document.body.append(p); \
         p.showPopover(); p.removeAttribute('popover'); out.push(p.matches(':popover-open')); \
         const q = document.createElement('div'); q.popover = ''; document.body.append(q); \
         btn.popoverTargetElement = q; out.push(btn.getAttribute('popovertarget'), btn.popoverTargetElement === q); \
         btn.click(); out.push(q.matches(':popover-open')); \
         out.join('|')",
    );
    assert_eq!(got, "true|toggle|true|false|false|false||true|true");
}

#[test]
fn invoker_commands() {
    // HTML §4.10.6: command/commandfor fire a CommandEvent and run popover commands; a custom
    // command only fires the event; a button in a form needs type=button.
    let mut w = window(
        "<!doctype html><body><div popover id=p></div><div id=t></div>\
         <button id=b commandfor=p command=show-popover></button><button id=c commandfor=t command=--Go></button>\
         <form><button id=f commandfor=p command=toggle-popover></button></form>",
    );
    let got = run(
        &mut w,
        "const out = []; const p = document.getElementById('p'), t = document.getElementById('t'); \
         const b = document.getElementById('b'), c = document.getElementById('c'), f = document.getElementById('f'); \
         p.addEventListener('command', e => out.push(e.command + ':' + (e.source === b) + ':' + e.cancelable)); \
         t.oncommand = e => out.push(e.command); \
         out.push(b.type, b.command, b.commandForElement === p, f.type); \
         b.click(); out.push(p.matches(':popover-open')); \
         c.click(); f.click(); out.push(p.matches(':popover-open')); \
         b.command = 'BOGUS'; out.push(JSON.stringify(b.command)); \
         try { new CommandEvent('command', { source: window }); } catch (e) { out.push(e.name); } \
         out.join('|')",
    );
    assert_eq!(got, "button|show-popover|true|button|show-popover:true:true|true|--Go|true|\"\"|TypeError");
}
