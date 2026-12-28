//! Trusted Types in a window: with `require-trusted-types-for 'script'` the places that run
//! strings take only what a policy made, and the default policy sees the rest.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{integrity_policy, Embedder, Window};

struct Page;

impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no network".into())
    }
}

/// A window whose response had policy `csp` as header `name`. `seen` has the violations, `fails`
/// says how a function fails.
fn window(name: &str, csp: &str, html: &str) -> Window {
    let mut w = Window::new(Url::parse("https://a.test/page").unwrap(), Rc::new(Page));
    integrity_policy::declare(&w.host, &[(name.to_string(), csp.to_string())]);
    w.load_html(&format!(
        "<!doctype html><script>var ran = [], seen = [];\
         document.addEventListener('securitypolicyviolation', e => seen.push(\
         [e.effectiveDirective, e.blockedURI, e.sample].join(' ').trim()));\
         function fails(f) {{ try {{ f(); return 'no'; }} catch (e) {{ return e.name; }} }}\
         </script><body>{html}"
    ));
    settle(&mut w);
    w
}

fn enforcing(html: &str) -> Window {
    window("Content-Security-Policy", "require-trusted-types-for 'script'", html)
}

fn settle(w: &mut Window) {
    for _ in 0..20 {
        w.run_tasks();
    }
}

fn eval(w: &mut Window, src: &str) -> String {
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

const POLICY: &str = "var p = trustedTypes.createPolicy('p', {createHTML: s => s, createScript: s => s, \
                      createScriptURL: s => s});";

#[test]
fn sinks_take_only_trusted_strings() {
    let mut w = enforcing("<div id=d></div>");
    eval(&mut w, POLICY);
    let sinks = [
        ("d.innerHTML = X", "HTML"),
        ("d.insertAdjacentHTML('beforeend', X)", "HTML"),
        ("d.setHTMLUnsafe(X)", "HTML"),
        ("d.attachShadow({mode: 'open'}).innerHTML = X", "HTML"),
        ("document.createRange().createContextualFragment(X)", "HTML"),
        ("new DOMParser().parseFromString(X, 'text/html')", "HTML"),
        ("Document.parseHTMLUnsafe(X)", "HTML"),
        ("document.write(X)", "HTML"),
        ("document.createElement('iframe').srcdoc = X", "HTML"),
        ("document.createElement('script').text = X", "Script"),
        ("document.createElement('script').textContent = X", "Script"),
        ("d.setAttribute('onclick', X)", "Script"),
        ("setTimeout(X)", "Script"),
        ("(0, eval)(X)", "Script"),
        ("document.createElement('script').src = X", "ScriptURL"),
        ("document.createElement('script').setAttributeNS(null, 'src', X)", "ScriptURL"),
    ];
    for (sink, ty) in sinks {
        // Shadow roots can only be attached once: each try has an element of its own.
        let run = |x: &str| {
            format!("fails(() => {{ var d = document.createElement('div'); {} }})", sink.replace('X', x))
        };
        let refused = if sink.contains("eval") { "EvalError" } else { "TypeError" };
        assert_eq!(eval(&mut w, &run("';'")), refused, "{sink}");
        assert_eq!(eval(&mut w, &run(&format!("p.create{ty}(';')"))), "no", "{sink}");
    }
    // (document.write() made the document anew.)
    eval(&mut w, "var d = document.createElement('div')");
    // One of another kind is a string like any other.
    assert_eq!(eval(&mut w, "fails(() => d.innerHTML = p.createScript('x'))"), "TypeError");
    // What isn't a sink takes strings.
    let safe =
        "d.textContent = 'a'; d.setAttribute('title', 'b'); d.setHTML('<b>c</b>'); setTimeout(() => {})";
    assert_eq!(eval(&mut w, &format!("fails(() => {{ {safe} }})")), "no");
    assert_eq!(eval(&mut w, "d.innerHTML"), "<b>c</b>");
}

#[test]
fn violations_name_the_sink_and_the_start_of_the_string() {
    let mut w = enforcing("<div id=d></div>");
    eval(&mut w, "fails(() => d.innerHTML = 'x'.repeat(50)); fails(() => new Function('a', 'return a'))");
    settle(&mut w);
    let html = format!("Element innerHTML|{}", "x".repeat(40));
    assert_eq!(
        eval(&mut w, "seen.join('\\n')"),
        format!(
            "require-trusted-types-for trusted-types-sink {html}\n\
             require-trusted-types-for trusted-types-sink Function|(a\n) {{\nreturn a\n}}"
        )
    );
    // A policy that only reports lets it through.
    let policy = "require-trusted-types-for 'script'";
    let mut w = window("Content-Security-Policy-Report-Only", policy, "<div id=d></div>");
    assert_eq!(eval(&mut w, "d.innerHTML = '<i>x</i>'; d.innerHTML"), "<i>x</i>");
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "seen.join()"),
        "require-trusted-types-for trusted-types-sink Element innerHTML|<i>x</i>"
    );
}

#[test]
fn the_default_policy_sees_strings() {
    let mut w = enforcing("<div id=d></div>");
    eval(
        &mut w,
        "var asked = []; trustedTypes.createPolicy('default', {\
         createHTML: (s, type, sink) => { asked.push(type + ' ' + sink); return s == 'no' ? null : s.toUpperCase(); },\
         createScript: s => s.replace('(\"a', '(\"b')})",
    );
    assert_eq!(eval(&mut w, "d.innerHTML = 'x'; d.innerHTML + asked"), "XTrustedHTML Element innerHTML");
    assert_eq!(eval(&mut w, "fails(() => d.innerHTML = 'no')"), "TypeError");
    // Code that it changes doesn't run with eval(), and does as a script.
    assert_eq!(eval(&mut w, "fails(() => eval('ran.push(\"a\")')) + ran"), "EvalError");
    eval(&mut w, "var s = document.createElement('script'); s.append('ran.push(\"a\")'); d.append(s)");
    assert_eq!(eval(&mut w, "ran.join()"), "b");
    // There is one default policy, which can't be replaced.
    assert_eq!(eval(&mut w, "fails(() => trustedTypes.createPolicy('default', {}))"), "TypeError");
}

#[test]
fn a_changed_script_is_not_trusted() {
    let mut w = enforcing("<script>ran.push('parsed')</script>");
    eval(&mut w, POLICY);
    // Text put into it with DOM methods isn't what a setter was given.
    eval(
        &mut w,
        "for (const extra of [false, true]) {\
           const s = document.createElement('script');\
           s.text = p.createScript('ran.push(\"set\");');\
           if (extra) s.append('ran.push(\"added\")');\
           document.body.append(s);\
         }",
    );
    settle(&mut w);
    assert_eq!(eval(&mut w, "ran.join()"), "parsed,set");
    assert_eq!(
        eval(&mut w, "seen.join()"),
        "require-trusted-types-for trusted-types-sink HTMLScriptElement text|ran.push(\"set\");ran.push(\"added\")"
    );
}

#[test]
fn the_page_says_which_policies_there_may_be() {
    let policy = "trusted-types one two 'allow-duplicates'";
    let mut w = window("Content-Security-Policy", policy, "");
    let make = |name: &str| format!("fails(() => trustedTypes.createPolicy('{name}', {{}}))");
    for (name, result) in [("one", "no"), ("one", "no"), ("two", "no"), ("three", "TypeError")] {
        assert_eq!(eval(&mut w, &make(name)), result, "{name}");
    }
    settle(&mut w);
    assert_eq!(eval(&mut w, "seen.join()"), "trusted-types trusted-types-policy three");
    // Without the keyword a name is taken once.
    let mut w = window("Content-Security-Policy", "trusted-types *", "");
    assert_eq!(eval(&mut w, &make("one")), "no");
    assert_eq!(eval(&mut w, &make("one")), "TypeError");
}

#[test]
fn trusted_strings_cannot_be_forged() {
    let mut w = enforcing("<div id=d></div>");
    eval(&mut w, POLICY);
    let forged = [
        "Object.create(TrustedHTML.prototype)",
        "Object.setPrototypeOf({toString: () => 'x'}, TrustedHTML.prototype)",
        "new Proxy(p.createHTML('x'), {})",
    ];
    for x in forged {
        assert_eq!(eval(&mut w, &format!("fails(() => d.innerHTML = {x})")), "TypeError", "{x}");
        assert_eq!(eval(&mut w, &format!("String(trustedTypes.isHTML({x}))")), "false", "{x}");
    }
    assert_eq!(eval(&mut w, "fails(() => new TrustedHTML('x'))"), "TypeError");
    // A real one keeps its string, whatever its toString() says.
    eval(&mut w, "var x = p.createHTML('real'); x.toString = () => 'forged'; d.innerHTML = x");
    assert_eq!(eval(&mut w, "d.innerHTML"), "real");
}

#[test]
fn a_policy_may_vouch_for_parser_options() {
    let mut w = enforcing("<div id=d></div>");
    eval(
        &mut w,
        "var o = trustedTypes.createPolicy('o', {createParserOptions: given => ({sanitizer: {elements: ['b']}})});\
         var trusted = o.createParserOptions({})",
    );
    // They make any markup fit, the way that they say.
    assert_eq!(eval(&mut w, "d.setHTMLUnsafe('<b>x</b><i>y</i>', trusted); d.innerHTML"), "<b>x</b>");
    assert_eq!(eval(&mut w, "fails(() => d.setHTMLUnsafe('<b>x</b>', {}))"), "TypeError");
}

#[test]
fn javascript_urls_go_through_the_default_policy() {
    let mut w = enforcing("");
    eval(&mut w, "location.href = 'javascript:void ran.push(1)'");
    settle(&mut w);
    assert_eq!(
        eval(&mut w, "ran.length + seen.join()"),
        "0require-trusted-types-for trusted-types-sink Location href|void ran.push(1)"
    );
    eval(&mut w, "trustedTypes.createPolicy('default', {createScript: s => s.replace('1', '2')})");
    eval(&mut w, "location.href = 'javascript:void ran.push(1)'");
    settle(&mut w);
    assert_eq!(eval(&mut w, "ran.join()"), "2");
}

#[test]
fn without_the_directive_strings_are_as_ever() {
    let mut w = window("Content-Security-Policy", "img-src 'self'", "<div id=d></div>");
    eval(
        &mut w,
        "var asked = 0; trustedTypes.createPolicy('default', {createHTML: s => { asked++; return ''; }})",
    );
    assert_eq!(eval(&mut w, "d.innerHTML = 'x'; eval('1'); d.innerHTML + asked"), "x0");
    assert_eq!(eval(&mut w, "trustedTypes.getAttributeType('SCRIPT', 'src')"), "TrustedScriptURL");
    assert_eq!(eval(&mut w, "String(trustedTypes.getPropertyType('div', 'title'))"), "null");
}
