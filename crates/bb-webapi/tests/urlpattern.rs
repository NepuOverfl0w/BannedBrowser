//! URLPattern (URL Pattern Standard): constructor strings and dictionaries, canonicalized
//! pattern strings, test()/exec() with groups, base URLs, ignoreCase and errors.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;
impl Embedder for Page {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
}

fn run(src: &str) -> String {
    let mut w = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    match w.vm.run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        Ok(v) => format!("{v:?}"),
        Err(e) => panic!("{}", w.vm.describe(&e)),
    }
}

#[test]
fn constructor_strings_become_canonical_components() {
    let got = run("var p = new URLPattern('https://:sub.example.com/books/:id(\\\\d+)/?q=*#top');\
         [p.protocol, p.username, p.hostname, p.port, p.pathname, p.search, p.hash, p.hasRegExpGroups].join('|')");
    // A `?` right after a group is its modifier; after a `/` it starts the search.
    assert_eq!(got, "https|*|:sub.example.com||/books/:id(\\d+)/|q=*|top|true");
    assert_eq!(run("new URLPattern('https://a/:id(x)?q').pathname"), "/:id(x)?q");
    // A hostname without a port means the default port; a relative pattern needs a base URL.
    let got = run("var r = [];\
         r.push(new URLPattern('https://example.com/*').port);\
         r.push(new URLPattern('/a/:b', 'https://example.com:8443/x').port);\
         r.push(new URLPattern({pathname: '/caf\u{e9}/ /:x'}).pathname);\
         r.push(new URLPattern({hostname: 'EXAMPLE.com'}).hostname);\
         for (var bad of [['/a'], [{pathname: '/:x/:x'}], [{pathname: '/(\\\\d'}], ['https://a', 'https://b', {}, 1],\
                          [{pathname: '/a'}, 'https://base/']]) {\
           try { new URLPattern(...bad); r.push('ok'); } catch (e) { r.push(e.name); }\
         }\
         r.join('|')");
    assert_eq!(got, "|8443|/caf%C3%A9/%20/:x|example.com|TypeError|TypeError|TypeError|ok|TypeError");
}

#[test]
fn exec_returns_inputs_and_groups() {
    let got = run("var p = new URLPattern({pathname: '/books/:id/:rest*', hostname: '{:sub.}?example.com'});\
         var m = p.exec('https://www.example.com/books/42/a/b?x#y');\
         var r = [JSON.stringify(m.inputs), m.hostname.groups.sub, m.pathname.groups.id, m.pathname.groups.rest,\
                  m.pathname.input, m.search.input, JSON.stringify(m.search.groups)];\
         r.push(p.test('https://example.com/books/7'), p.exec('https://example.com/films/7'));\
         var n = p.exec({pathname: '/books/x', hostname: 'example.com'});\
         r.push(JSON.stringify(n.inputs), n.hostname.groups.sub, 'sub' in n.hostname.groups);\
         r.push(p.test('/books/1', 'https://example.com/'), p.test('::', 'not a base'));\
         try { p.test({pathname: '/'}, 'https://example.com/'); } catch (e) { r.push(e.name); }\
         r.join('|')");
    assert_eq!(
        got,
        "[\"https://www.example.com/books/42/a/b?x#y\"]|www|42|a/b|/books/42/a/b|x|{\"0\":\"x\"}|true||\
         [{\"hostname\":\"example.com\",\"pathname\":\"/books/x\"}]||true|true|false|TypeError"
    );
}

#[test]
fn options_and_base_urls() {
    let got = run("var r = [];\
         var p = new URLPattern({pathname: '/Foo'}, {ignoreCase: true});\
         r.push(p.test({pathname: '/fOO'}), new URLPattern({pathname: '/Foo'}).test({pathname: '/foo'}));\
         var q = new URLPattern({pathname: 'b/:c', baseURL: 'https://example.com/a/x?q#h'});\
         r.push(q.protocol, q.hostname, q.pathname, q.search, q.hash);\
         r.push(q.test('https://example.com/a/b/1'), q.test('https://example.com/a/b/1?q'));\
         var s = new URLPattern({protocol: 'data', pathname: 'text/plain,:x'});\
         r.push(s.pathname, s.exec('data:text/plain,hi').pathname.groups.x);\
         r.push(new URLPattern({port: '(.*)'}).test({port: 'invalid80'}));\
         r.join('|')");
    assert_eq!(got, "true|false|https|example.com|/a/b/:c|*|*|true|true|text/plain,:x|hi|false");
}
