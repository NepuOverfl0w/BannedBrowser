//! Page scripts (milestone E): scripts change what is rendered; timers, click listeners and
//! `location` navigations go through the page.

use bb_dom::Document;
use bb_engine::{new_client, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    page_with(&new_client(Vec::new()), html)
}

/// A page loaded with `client` (one client is one profile, or one private window).
fn page_with(client: &bb_net::Client, html: &str) -> Page {
    let url = Url::parse("http://example.test/page.html").unwrap();
    Page::from_html(
        client,
        html,
        &url,
        PageConfig { viewport: (800.0, 600.0), ..Default::default() },
        200,
        false,
    )
}

fn text(p: &Page, id: &str) -> String {
    let n = p.doc.get_element_by_id(id).unwrap_or_else(|| panic!("no #{id}"));
    p.doc.text_content(n)
}

fn rect(p: &Page, id: &str) -> [f32; 4] {
    p.element_rects_by_id().into_iter().find(|(i, _)| i == id).unwrap_or_else(|| panic!("no #{id}")).1
}

#[test]
fn scripts_change_the_rendered_page() {
    let p = page(
        "<!doctype html><title>Before</title><noscript><p id=ns>no</p></noscript>\
         <p id=a>static</p><div id=box style='height:10px'></div>\
         <script>document.title = 'After';\
           document.getElementById('a').textContent = 'from script ' + (2 + 3);\
           document.getElementById('box').setAttribute('style', 'height: 77px');\
           document.write('<p id=w>written</p>');</script><p id=after>after</p>",
    );
    assert_eq!(p.title, "After");
    assert_eq!(text(&p, "a"), "from script 5");
    assert_eq!(text(&p, "w"), "written");
    assert_eq!(rect(&p, "box")[3], 77.0, "layout sees the script's style");
    // <noscript> is raw text with scripting on, and not rendered.
    assert!(p.element_rects_by_id().iter().all(|(i, _)| i != "ns"));
    // document.write output comes before the rest of the document.
    assert!(rect(&p, "w")[1] < rect(&p, "after")[1]);
}

#[test]
fn timers_run_through_the_page() {
    let mut p = page(
        "<!doctype html><p id=t>0</p><script>var n = 0;\
         setTimeout(function () { n++; document.getElementById('t').textContent = 'fired ' + n; }, 0);</script>",
    );
    assert_eq!(text(&p, "t"), "0");
    assert!(p.script_wakeup().is_some());
    // Wait for the timer to be due, then run it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while text(&p, "t") == "0" && std::time::Instant::now() < deadline {
        if let Some(d) = p.script_wakeup() {
            std::thread::sleep(d);
        }
        p.run_scripts();
    }
    assert_eq!(text(&p, "t"), "fired 1");
    assert!(p.script_repaint);
    assert!(p.script_wakeup().is_none(), "nothing left to run");
}

#[test]
fn click_listeners_run_and_can_cancel() {
    let mut p = page(
        "<!doctype html><a id=l href='/elsewhere' style='display:block;height:40px'\
         onclick='clicks++; if (clicks > 1) event.preventDefault()'>link</a>\
         <p id=c>0</p><script>var clicks = 0;\
         document.getElementById('l').addEventListener('mousedown', function (e) {\
           document.getElementById('c').textContent = e.type + ' ' + e.isTrusted + ' ' + e.clientX;\
         });</script>",
    );
    let [x, y, w, h] = rect(&p, "l");
    let (cx, cy) = ((x + w / 2.0).round(), y + h / 2.0);
    assert!(p.script_click(cx, cy), "the first click isn't canceled");
    assert_eq!(text(&p, "c"), format!("mousedown true {cx}"));
    assert!(!p.script_click(cx, cy), "the second click is canceled");
}

/// HTML §4.10.19.5: a disabled control gets no clicks, though it is where the pointer is.
#[test]
fn disabled_controls_get_no_clicks() {
    let mut p = page(
        "<!doctype html><button id=b disabled onclick='c.textContent += this.id' \
         style='display:block;height:40px'>b</button><p id=c></p>",
    );
    let [x, y, w, h] = rect(&p, "b");
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    p.script_click(cx, cy);
    assert_eq!(text(&p, "c"), "");
    p.with_window(|w| {
        w.run_script("b.disabled = false");
    });
    assert!(p.script_click(cx, cy));
    assert_eq!(text(&p, "c"), "b");
}

/// The same sheets with other media, or in another tree, style the page anew.
#[test]
fn sheets_are_followed_when_their_media_or_tree_changes() {
    let mut p = page(
        "<!doctype html><style id=s media=print>div { height: 50px }</style>\
         <div id=box style='width:9px'></div><p id=host></p><script>const height = () => box.offsetHeight;\
         const seen = [height()]; s.media = 'screen'; seen.push(height()); s.media = 'print';\
         seen.push(height()); s.removeAttribute('media'); seen.push(height());\
         host.attachShadow({mode: 'open'}).append(s); seen.push(height()); document.title = seen;</script>",
    );
    p.run_scripts();
    assert_eq!(p.doc.title(), "0,50,0,50,0");
    p.with_window(|w| {
        w.run_script("document.head.append(host.shadowRoot.firstChild)");
    });
    assert_eq!(rect(&p, "box")[3], 50.0);
}

#[test]
fn a_click_fires_pointer_events_before_the_mouse_events() {
    let mut p = page(
        "<!doctype html><button id=b style='display:block;height:40px'>b</button><p id=log></p>\
         <script>var log = [], b = document.getElementById('b'), n = 0;\
         ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click'].forEach(function (t) {\
           b.addEventListener(t, function (e) {\
             log.push(t + (e instanceof PointerEvent ? ':' + e.pointerType + e.pointerId + e.isPrimary : ''));\
             document.getElementById('log').textContent = log.join(' ');\
           });\
         });\
         b.addEventListener('pointerdown', function (e) { if (++n == 2) e.preventDefault(); });</script>",
    );
    let [x, y, w, h] = rect(&p, "b");
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    p.script_click(cx, cy);
    assert_eq!(
        text(&p, "log"),
        "pointerdown:mouse1true mousedown pointerup:mouse1true mouseup click:mouse1true"
    );
    // A canceled pointerdown suppresses the compatibility mouse events, not the click.
    p.script_click(cx, cy);
    assert!(text(&p, "log").ends_with(" pointerdown:mouse1true pointerup:mouse1true click:mouse1true"));
}

#[test]
fn location_assignment_asks_for_navigation() {
    let mut p = page("<!doctype html><script>location.href = 'next.html?x=1';</script>");
    let (to, _) = p.take_script_navigation().expect("a navigation");
    assert_eq!(to.href(), "http://example.test/next.html?x=1");
}

#[test]
fn a_meta_refresh_navigates_in_place_when_due() {
    // HTML §4.2.5.3: after the load and the given time, replacing the history entry.
    let mut p = page("<!doctype html><meta http-equiv=Refresh content='0.5; URL=\"next.html\"'><p>moved");
    p.run_scripts();
    let (to, replace) = p.take_script_navigation().expect("a refresh");
    assert_eq!((to.href().as_str(), replace), ("http://example.test/next.html", true));
    // Once only.
    p.run_scripts();
    assert!(p.take_script_navigation().is_none());
    // Not before its time, and one in a shadow tree or a javascript: URL never.
    let mut p = page("<!doctype html><meta http-equiv=refresh content='60; next.html'><p>later");
    p.run_scripts();
    assert!(p.take_script_navigation().is_none());
    assert!(p.script_wakeup().is_some_and(|d| d.as_secs() >= 50));
    let mut p = page("<!doctype html><meta http-equiv=refresh content='0; javascript:x=1'><p>no");
    p.run_scripts();
    assert!(p.take_script_navigation().is_none() && p.script_wakeup().is_none());
}

#[test]
fn scripting_off_renders_noscript() {
    let client = new_client(Vec::new());
    let url = Url::parse("http://example.test/").unwrap();
    let cfg = PageConfig { scripting: false, ..Default::default() };
    let p = Page::from_html(
        &client,
        "<noscript><p id=ns>no js</p></noscript><script>document.title='x'</script>",
        &url,
        cfg,
        200,
        false,
    );
    assert!(p.script.is_none());
    assert_eq!(text(&p, "ns"), "no js");
    assert_ne!(p.title, "x");
}

#[test]
fn styles_and_geometry_from_scripts() {
    let p = page(
        "<!doctype html><style>body{margin:0} #b{width:120px;height:30px;padding:5px;border:2px solid red}\
         .x{color:rgb(0, 128, 0)}</style>\
         <div id=b class=x>box</div><p id=out></p><p id=out2></p>\
         <script>var b = document.getElementById('b'), r = b.getBoundingClientRect();\
         var cs = getComputedStyle(b);\
         document.getElementById('out').textContent = [r.width, r.height, b.offsetWidth, b.clientWidth,\
           cs.color, cs.getPropertyValue('display'), cs.width, document.elementFromPoint(10, 10) === b].join(' ');\
         b.style.backgroundColor = 'blue'; b.style.setProperty('margin-left', '10px', 'important');\
         document.getElementById('out2').textContent = b.style.cssText + ' | ' + b.style.marginLeft + ' ' +\
           b.style.getPropertyPriority('margin-left') + ' ' + b.style.length;</script>",
    );
    assert_eq!(text(&p, "out"), "134 44 134 130 rgb(0, 128, 0) block 120px true");
    assert_eq!(text(&p, "out2"), "background-color: blue; margin-left: 10px !important; | 10px important 2");
    assert_eq!(rect(&p, "b")[0], 10.0, "the inline style applies");
}

/// Run the page's tasks until `id`'s text stops being `from` (or 5 s pass).
fn wait_for_change(p: &mut Page, id: &str, from: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while text(p, id) == from && std::time::Instant::now() < deadline {
        if let Some(d) = p.script_wakeup() {
            std::thread::sleep(d.min(std::time::Duration::from_millis(20)));
        }
        p.run_scripts();
    }
}

#[test]
fn fetch_xhr_and_url_from_scripts() {
    let mut p = page(
        "<!doctype html><p id=f>waiting</p><p id=x>waiting</p><p id=u></p>\
         <script>\
         fetch('data:text/plain,hello%20fetch').then(r => r.text().then(t => {\
           document.getElementById('f').textContent = r.status + ' ' + r.ok + ' ' + t;\
           return fetch('data:application/json,{\"a\":[1,2]}');\
         })).then(r => r.json()).then(j => { document.getElementById('f').textContent += ' ' + j.a.length; });\
         var x = new XMLHttpRequest(); x.open('GET', 'data:text/plain,from%20xhr');\
         x.onload = function () { document.getElementById('x').textContent = x.readyState + ' ' + x.status + ' ' + x.responseText; };\
         x.send();\
         var u = new URL('../a/b?c=1#d', 'https://example.com/x/y');\
         u.searchParams.append('e', '2 3'); u.hostname = 'example.org';\
         document.getElementById('u').textContent = u.href + ' ' + new TextEncoder().encode('é').length;\
         </script>",
    );
    assert_eq!(text(&p, "u"), "https://example.org/a/b?c=1&e=2+3#d 2");
    wait_for_change(&mut p, "f", "waiting");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !text(&p, "f").ends_with(" 2") && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        p.run_scripts();
    }
    assert_eq!(text(&p, "f"), "200 true hello fetch 2");
    wait_for_change(&mut p, "x", "waiting");
    assert_eq!(text(&p, "x"), "4 200 from xhr");
}

#[test]
fn inserted_scripts_and_images() {
    // A 2×3 PNG.
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAADCAIAAAA2iEnWAAAAEElEQVR4nGP4z8AARAwoFABE0AX7pM/egAAAAABJRU5ErkJggg==";
    let html = format!(
        "<!doctype html><p id=a>no</p><p id=b>no</p>\
         <script>var s = document.createElement('script'); s.textContent = \"document.getElementById('a').textContent = 'inline ran'\";\
         document.body.appendChild(s);\
         var e = document.createElement('script'); e.src = \"data:text/javascript,document.getElementById('b').textContent = 'external ran'\";\
         document.body.appendChild(e);\
         var i = document.createElement('img'); i.id = 'img'; i.src = 'data:image/png;base64,{png}'; document.body.appendChild(i);\
         setTimeout(function () {{ var j = new Image(); j.id = 'img2'; j.src = i.src + '#later'; document.body.appendChild(j);\
           document.getElementById('a').textContent = 'timer ran'; }}, 0);</script>"
    );
    let mut p = page(&html);
    assert_eq!(text(&p, "a"), "inline ran", "an inserted inline script runs at once");
    wait_for_change(&mut p, "b", "no");
    assert_eq!(text(&p, "b"), "external ran", "an inserted external script runs as a task");
    let [_, _, w, h] = rect(&p, "img");
    assert_eq!((w, h), (2.0, 3.0), "the inserted image was loaded");
    wait_for_change(&mut p, "a", "inline ran");
    let [_, _, w, h] = rect(&p, "img2");
    assert_eq!((w, h), (2.0, 3.0), "an image inserted later loads too");
}

#[test]
fn storage_and_cookies() {
    let client = new_client(Vec::new());
    let url = Url::parse("http://example.test/page.html").unwrap();
    let cfg = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    let first = "<!doctype html><p id=o></p><script>localStorage.setItem('a', '1'); localStorage.b = '2';\
                 sessionStorage.s = 'x'; document.cookie = 'c=3; path=/';\
                 document.getElementById('o').textContent = localStorage.length + ' ' + localStorage.getItem('b') +\
                   ' ' + Object.keys(localStorage).join(',') + ' ' + document.cookie;</script>";
    let p = Page::from_html(&client, first, &url, cfg, 200, false);
    assert_eq!(text(&p, "o"), "2 2 a,b c=3");
    // Another page of the same origin, with the same client: localStorage and the cookie stay;
    // sessionStorage is the tab's (HTML §12.2.3), so the next page of the origin in it has it.
    let second = "<!doctype html><p id=o></p><script>delete localStorage.a;\
                  document.getElementById('o').textContent = JSON.stringify(localStorage) + ' ' +\
                    sessionStorage.length + ' ' + document.cookie;</script>";
    let p2 = Page::from_html(&client, second, &url, cfg, 200, false);
    assert_eq!(text(&p2, "o"), "{\"b\":\"2\"} 1 c=3");
    // Another tab has its own.
    let tab = client.for_tab();
    let p2 = Page::from_html(&tab, second, &url, cfg, 200, false);
    assert_eq!(text(&p2, "o"), "{\"b\":\"2\"} 0 c=3");
    assert_eq!(client.storage().area("http://example.test"), vec![("b".to_string(), "2".to_string())]);
    // Another origin sees none of it.
    let other = Url::parse("http://other.test/").unwrap();
    let p3 = Page::from_html(&client, second, &other, cfg, 200, false);
    assert_eq!(text(&p3, "o"), "{} 0 ");
}

#[test]
fn mutation_observers_ranges_and_traversal() {
    let p = page(
        "<!doctype html><ul id=list><li>one</li></ul><p id=log></p><p id=r>Hello brave world</p>\
         <p id=walk><b>x</b><i>y</i></p><p id=named></p>\
         <script>\
           var log = [];\
           var mo = new MutationObserver(function (records) {\
             records.forEach(function (r) { log.push(r.type + ':' + (r.attributeName || r.addedNodes.length)); });\
             document.getElementById('log').textContent = log.join(',');\
           });\
           mo.observe(list, { childList: true, attributes: true, subtree: true });\
           var li = document.createElement('li'); li.textContent = 'two'; list.appendChild(li);\
           list.setAttribute('data-x', '1');\
           var range = document.createRange();\
           var t = document.getElementById('r').firstChild;\
           range.setStart(t, 6); range.setEnd(t, 11);\
           var picked = range.toString();\
           range.deleteContents();\
           var w = document.createTreeWalker(document.getElementById('walk'), NodeFilter.SHOW_ELEMENT);\
           var tags = []; while (w.nextNode()) tags.push(w.currentNode.tagName);\
           getSelection().selectAllChildren(document.getElementById('walk'));\
           named.textContent = picked + '|' + tags.join('') + '|' + getSelection().toString();\
         </script>",
    );
    // The observer ran at the microtask checkpoint after the script.
    assert_eq!(text(&p, "log"), "childList:1,attributes:data-x");
    assert_eq!(text(&p, "r"), "Hello  world");
    // `named` is the element with that id (named access on the Window).
    assert_eq!(text(&p, "named"), "brave|BI|xy");
}

#[test]
fn dom_parser_and_xml_serializer() {
    let p = page(
        "<!doctype html><p id=out></p><script>\
           var d = new DOMParser().parseFromString(\
             '<feed xmlns=\"urn:f\"><e n=\"1\">a &amp; b<![CDATA[<x>]]></e></feed>', 'application/xml');\
           var e = d.documentElement.firstChild;\
           var bad = new DOMParser().parseFromString('<a><b></a>', 'text/xml');\
           var html = new DOMParser().parseFromString('<p>hi<script>window.ran = 1</scr' + 'ipt>', 'text/html');\
           document.body.appendChild(document.adoptNode(html.body.firstChild));\
           out.textContent = [d.documentElement.namespaceURI, e.getAttribute('n'), e.textContent,\
             e.lastChild.nodeType, bad.documentElement.localName,\
             new XMLSerializer().serializeToString(d), typeof window.ran].join('|');\
         </script>",
    );
    assert_eq!(
        text(&p, "out"),
        "urn:f|1|a & b<x>|4|parsererror|<feed xmlns=\"urn:f\"><e n=\"1\">a &amp; b<![CDATA[<x>]]></e></feed>|undefined"
    );
}

#[test]
fn blobs_files_form_data_and_crypto() {
    let mut p = page(
        "<!doctype html><form id=f><input name=a value=1><input name=b value=2></form><p id=out>wait</p><script>\
           var parts = [];\
           var b = new Blob(['hello ', new Uint8Array([119, 111, 114, 108, 100])], { type: 'Text/Plain' });\
           parts.push(b.size + b.type + new File(['x'], 'n.txt').name);\
           var fd = new FormData(document.getElementById('f'));\
           fd.append('file', b, 'h.txt');\
           parts.push([...fd.keys()].join(','));\
           var r = new FileReader();\
           r.onload = function () {\
             parts.push(r.result);\
             var u = new Uint8Array(16); crypto.getRandomValues(u);\
             parts.push(/^[0-9a-f-]{36}$/.test(crypto.randomUUID()) && u.some(function (x) { return x; }));\
             fetch(URL.createObjectURL(b.slice(0, 5))).then(function (res) { return res.text(); }).then(function (t) {\
               parts.push(t);\
               return new Response(fd).formData();\
             }).then(function (back) {\
               parts.push(back.get('a') + back.get('file').name + back.get('file').size);\
               document.getElementById('out').textContent = parts.join('|');\
             });\
           };\
           r.readAsText(b);\
         </script>",
    );
    wait_for_change(&mut p, "out", "wait");
    assert_eq!(text(&p, "out"), "11text/plainn.txt|a,b,file|hello world|true|hello|1h.txt11");
}

#[test]
fn shared_workers() {
    // Two pages of the same origin and profile asking for the same shared worker get one
    // worker: its `connect` count is shared. Another profile's (or a private window's) page
    // gets a worker of its own (HTML: shared workers are matched by storage key too).
    let html = "<!doctype html><p id=r>-</p><script>\
         var w = new SharedWorker('data:text/javascript,var n = 0;\
           onconnect = function (e) { n++; e.ports[0].postMessage(n + \\':\\' + name); };',\
           'engine-test-counter');\
         w.port.onmessage = function (e) { document.getElementById('r').textContent = e.data; };\
         </script>";
    let profile = new_client(Vec::new());
    let mut a = page_with(&profile, html);
    wait_for_change(&mut a, "r", "-");
    assert_eq!(text(&a, "r"), "1:engine-test-counter");
    let mut b = page_with(&profile, html);
    wait_for_change(&mut b, "r", "-");
    assert_eq!(text(&b, "r"), "2:engine-test-counter");
    let mut private = page(html);
    wait_for_change(&mut private, "r", "-");
    assert_eq!(text(&private, "r"), "1:engine-test-counter");
}

#[test]
fn dedicated_workers_and_structured_clone() {
    let mut p = page(
        "<!doctype html><p id=out>wait</p><script>\
           var src = 'onmessage = function (e) {' +\
             ' var m = e.data; m.map.set(\"seen\", self.name);' +\
             ' setTimeout(function () { postMessage({ map: m.map, sum: m.bytes.reduce(function (a, b) { return a + b; }, 0) }); }, 1);' +\
             ' if (m.fail) { throw new Error(\"boom\"); }' +\
             '};';\
           var w = new Worker(URL.createObjectURL(new Blob([src])), { name: 'w1' });\
           var parts = [];\
           var copy = structuredClone({ d: new Date(5), r: /a/g, s: new Set([1]) });\
           parts.push(copy.d.getTime() + copy.r.flags + copy.s.has(1));\
           w.onerror = function (e) { parts.push('error:' + /boom/.test(e.message)); e.preventDefault(); done(); };\
           w.onmessage = function (e) { parts.push(e.data.map.get('seen') + e.data.sum); done(); };\
           var n = 0;\
           function done() { if (++n == 2) document.getElementById('out').textContent = parts.join('|'); }\
           w.postMessage({ map: new Map([['a', 1]]), bytes: new Uint8Array([1, 2, 3]), fail: true });\
         </script>",
    );
    wait_for_change(&mut p, "out", "wait");
    let t = text(&p, "out");
    assert!(t.starts_with("5gtrue|"), "{t}");
    assert!(t.contains("w16") && t.contains("error:true"), "{t}");
}

#[test]
fn message_channels_and_ports_in_workers() {
    let mut p = page(
        "<!doctype html><p id=out>wait</p><script>\
           var parts = [];\
           var ch = new MessageChannel();\
           ch.port1.onmessage = function (e) { parts.push('local:' + e.data); next(); };\
           ch.port2.postMessage('tick');\
           var w = new Worker(URL.createObjectURL(new Blob([\
             'onmessage = function (e) { e.ports[0].postMessage(\"via port \" + e.data); };'])));\
           var ch2 = new MessageChannel();\
           ch2.port1.onmessage = function (e) { parts.push(e.data); next(); };\
           w.postMessage('hello', [ch2.port2]);\
           var n = 0;\
           function next() { if (++n == 2) document.getElementById('out').textContent = parts.sort().join('|'); }\
         </script>",
    );
    wait_for_change(&mut p, "out", "wait");
    assert_eq!(text(&p, "out"), "local:tick|via port hello");
}

#[test]
fn canvas_drawings_are_painted() {
    let p = page(
        "<!doctype html><style>body{margin:0}</style><canvas id=c width=100 height=50></canvas>\
         <p id=out></p><script>\
           var ctx = document.getElementById('c').getContext('2d');\
           ctx.fillStyle = 'rgb(255, 0, 0)';\
           ctx.fillRect(0, 0, 50, 50);\
           ctx.fillStyle = '#00f';\
           ctx.beginPath(); ctx.arc(75, 25, 20, 0, Math.PI * 2); ctx.fill();\
           var d = ctx.getImageData(75, 25, 1, 1).data;\
           out.textContent = [d[0], d[1], d[2], d[3], c.toDataURL().slice(0, 22)].join(',');\
         </script>",
    );
    assert_eq!(text(&p, "out"), "0,0,255,255,data:image/png;base64,");
    let r = p.render(0.0, 1.0, 120, 60);
    let at = |x: usize, y: usize| {
        let i = (y * r.w as usize + x) * 4;
        [r.pixels[i], r.pixels[i + 1], r.pixels[i + 2]]
    };
    assert_eq!(at(10, 10), [255, 0, 0], "the canvas is painted");
    assert_eq!(at(75, 25), [0, 0, 255]);
    assert_eq!(at(110, 10), [255, 255, 255], "outside the canvas");
}

#[test]
fn frames_have_their_own_windows() {
    // A same-origin srcdoc frame and an opaque-origin data: frame.
    let child = "<p id=c>child</p><script>\
        parent.document.getElementById('a').textContent = 'from frame ' + frameElement.id + ' ' + \
          (parent === top) + ' ' + (window !== parent);\
        document.getElementById('c').textContent = 'child ran';</script>";
    let data = "data:text/html,<script>var r = []; try { parent.document; r.push('read') } \
        catch (e) { r.push(e.name) } parent.postMessage(r.join() + ' ' + typeof parent.length, '*');</script>";
    let html = format!(
        "<!doctype html><p id=a>-</p><p id=b>-</p><p id=m>-</p>\
         <iframe id=f1 srcdoc=\"{child}\" width=200 height=50></iframe>\
         <iframe id=f2 src=\"{data}\" width=200 height=50></iframe>\
         <script>onmessage = function (e) {{\
           document.getElementById('m').textContent = e.data + ' ' + (e.source === frames[1]) + ' ' + e.origin; }};\
         onload = function () {{\
           var r = [length, frames[0].document.getElementById('c').textContent,\
             document.getElementById('f2').contentDocument];\
           try {{ frames[1].document; r.push('leaked') }} catch (e) {{ r.push(e.name) }}\
           try {{ frames[1].someGlobal = 1; r.push('set') }} catch (e) {{ r.push(e.name) }}\
           r.push(typeof frames[1].postMessage, frames[0] instanceof Object);\
           document.getElementById('b').textContent = r.join();\
         }};</script>",
        child = child.replace('"', "&quot;"),
        data = data.replace('"', "&quot;"),
    );
    let mut p = page(&html);
    assert_eq!(text(&p, "a"), "from frame f1 true true");
    // A frame's realm has its own intrinsics: its window isn't an instance of ours.
    assert_eq!(text(&p, "b"), "2,child ran,,SecurityError,SecurityError,function,false");
    // The frames render their own documents (changed by their scripts).
    let c = p.frames[0].page.doc.get_element_by_id("c").expect("the frame's document");
    assert_eq!(p.frames[0].page.doc.text_content(c), "child ran");
    wait_for_change(&mut p, "m", "-");
    assert_eq!(text(&p, "m"), "SecurityError number true null");
}

#[test]
fn removed_frames_stop_automatic_tasks_but_referenced_functions_and_documents_survive() {
    let mut p = page(
        "<!doctype html><p id=t>-</p><iframe id=f srcdoc='x'></iframe><script>try {\
         var detachedCalls=0,w = frames[0], f = w.Function('return 1 + 1');\
         w.document.body.textContent='retained';\
         w.setTimeout(function(){detachedCalls++},0);\
         var r = [f()];\
         document.getElementById('f').remove();\
         r.push(f(),w.document.body.textContent);\
         w.setTimeout(function(){detachedCalls++},0);\
         r.push(length);\
         var i = document.createElement('iframe'); document.body.appendChild(i);\
         i.contentDocument.open(); i.contentDocument.write('<b id=x>written</b>'); i.contentDocument.close();\
         r.push(i.contentDocument.getElementById('x').textContent);\
         document.getElementById('t').textContent = r.join();\
         } catch (e) { document.getElementById('t').textContent = 'threw ' + e + ' ' + r; }</script>",
    );
    // HTML §7.3.1.4 discards the navigable, not ECMA-262 §9.3's still-reachable
    // realm. The old TypeError expectation incorrectly disabled saved functions.
    assert_eq!(text(&p, "t"), "2,2,retained,0,written");
    p.run_scripts();
    p.with_window(|w| w.run_script("document.getElementById('t').textContent=detachedCalls"));
    assert_eq!(text(&p, "t"), "0", "neither pre-removal nor post-removal detached timers run");
}

#[test]
fn module_scripts_import() {
    let mut p = page(
        "<!doctype html><p id=m>-</p><p id=d>-</p><p id=b>-</p>\
         <script type=module>import { v } from 'data:text/javascript,export const v = 40 + 2';\
         document.getElementById('m').textContent = 'static ' + v;\
         import('data:text/javascript,export default 7').then(function (x) {\
           document.getElementById('d').textContent = 'dynamic ' + x.default; });\
         import('bare').catch(function (e) { document.getElementById('b').textContent = e.name; });</script>\
         <p id=s>-</p><script id=late></script><script>\
         document.getElementById('late').src = \"data:text/javascript,document.getElementById('s').textContent = 'src set'\";</script>",
    );
    assert_eq!(text(&p, "m"), "static 42");
    wait_for_change(&mut p, "d", "-");
    assert_eq!(text(&p, "d"), "dynamic 7");
    // A bare specifier no import map maps doesn't resolve.
    assert_eq!(text(&p, "b"), "TypeError");
    // Setting src on a connected script that never ran runs it.
    wait_for_change(&mut p, "s", "-");
    assert_eq!(text(&p, "s"), "src set");
}

#[test]
fn import_maps() {
    let mut p = page(
        "<!doctype html><p id=a>-</p><p id=b>-</p><p id=c>-</p><p id=r>-</p>\
         <script type=importmap>{\"imports\": {\"lib\": \"data:text/javascript,export default 'mapped'\",\
           \"pkg/\": \"https://cdn.example/pkg/\"}}</script>\
         <script type=module>import v from 'lib'; document.getElementById('a').textContent = v;\
         document.getElementById('r').textContent = import.meta.resolve('pkg/x.js');</script>\
         <script type=module>document.getElementById('b').textContent = 'second inline module';</script>\
         <script>import('unmapped').catch(function (e) { document.getElementById('c').textContent = e.name; });\
         </script>",
    );
    assert_eq!(text(&p, "a"), "mapped");
    assert_eq!(text(&p, "r"), "https://cdn.example/pkg/x.js");
    // Each inline module script is its own module.
    assert_eq!(text(&p, "b"), "second inline module");
    wait_for_change(&mut p, "c", "-");
    assert_eq!(text(&p, "c"), "TypeError");
}

#[test]
fn parser_constructs_custom_elements() {
    let p = page(
        "<!doctype html><p id=log></p><script>var log = [];\
         customElements.define('x-sync', class extends HTMLElement {\
           static observedAttributes = ['a'];\
           constructor() { super();\
             log.push('ctor:' + this.attributes.length + ':' + (this.parentNode === null) + ':' + this.childNodes.length);\
             try { document.write('x'); } catch (e) { log.push(e.name); } }\
           attributeChangedCallback(n, o, v) { log.push('attr:' + n + '=' + v + ':' + (this.parentNode === null)); }\
           connectedCallback() { log.push('connected:' + this.isConnected); }\
         });</script>\
         <x-sync a=1><span>kid</span></x-sync><script>\
         log.push('after:' + (document.querySelector('x-sync') instanceof customElements.get('x-sync')));\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    // The constructor runs as the start tag is read: no attributes, parent or children
    // yet, and document.write throws; then the attributes, then the insertion.
    assert_eq!(text(&p, "log"), "ctor:0:true:0 InvalidStateError attr:a=1:true connected:true after:true");
}

#[test]
fn custom_elements() {
    let p = page(
        "<!doctype html><x-early id=e></x-early><p id=log></p><script>\
         var log = [];\
         class XEl extends HTMLElement {\
           static observedAttributes = ['v'];\
           constructor() { super(); log.push('ctor:' + (this.id || 'new')); }\
           connectedCallback() { log.push('connected:' + this.id); }\
           attributeChangedCallback(n, o, v) { log.push('attr:' + n + '=' + v); }\
         }\
         customElements.define('x-early', XEl);\
         log.push(document.getElementById('e') instanceof XEl);\
         var made = document.createElement('x-early');\
         made.id = 'm'; made.setAttribute('v', '1');\
         document.body.appendChild(made);\
         customElements.whenDefined('x-early').then(function (c) { log.push('defined:' + (c === XEl)); });\
         log.push(customElements.get('x-early') === XEl, customElements.getName(XEl));\
         try { customElements.define('nodash', class extends HTMLElement {}); } catch (e) { log.push(e.name); }\
         </script><x-early id=late v=2></x-early><script>\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    // The parser constructs the defined `late` element before appending its attributes.
    assert_eq!(
        text(&p, "log"),
        "ctor:e connected:e true ctor:new attr:v=1 connected:m true x-early SyntaxError defined:true ctor:new attr:v=2 connected:late"
    );
}

#[test]
fn streams() {
    let mut p = page(
        "<!doctype html><p id=log>-</p><script>\
         (async function () {\
           var log = [];\
           var r = new Blob(['hello ', 'streams']).stream().pipeThrough(new TextDecoderStream()).getReader();\
           var s = ''; for (;;) { var x = await r.read(); if (x.done) break; s += x.value; }\
           log.push(s);\
           var res = new Response('body text');\
           var reader = res.body.getReader();\
           var first = await reader.read();\
           log.push(first.value.length, res.bodyUsed);\
           var up = new TransformStream({ transform(c, ctl) { ctl.enqueue(c.toUpperCase()); } });\
           var w = up.writable.getWriter(); w.write('a'); w.write('b'); w.close();\
           var collected = [];\
           await up.readable.pipeTo(new WritableStream({ write(c) { collected.push(c); } }));\
           log.push(collected.join(''));\
           var text = await new Response(ReadableStream.from(['x', 'y'].map(c => new TextEncoder().encode(c)))).text();\
           log.push(text);\
           document.getElementById('log').textContent = log.join(' ');\
         })().catch(function (e) { document.getElementById('log').textContent = 'error ' + e; });</script>",
    );
    wait_for_change(&mut p, "log", "-");
    assert_eq!(text(&p, "log"), "hello streams 9 true AB xy");
}

#[test]
fn shadow_trees_render_and_scope_styles() {
    let mut p = page(
        "<!doctype html><style>p { color: rgb(0, 0, 255) }</style>\
         <div id=host><template shadowrootmode=open>\
         <style>p { color: rgb(255, 0, 0) } :host { display: block; padding-left: 50px }\
         ::slotted(span) { font-weight: bold }</style>\
         <p>Shadow text</p><slot name=a></slot><slot>fallback</slot></template>\
         <span id=s slot=a>slotted</span></div>\
         <p id=outside>outside</p><div id=imperative></div><p id=log></p><script>\
         var log = [];\
         var host = document.getElementById('host');\
         log.push(host.shadowRoot.mode, host.shadowRoot.querySelector('p').textContent.length);\
         log.push(document.getElementById('s').assignedSlot.name);\
         var sr = document.getElementById('imperative').attachShadow({ mode: 'closed' });\
         sr.innerHTML = '<b id=inner>in shadow</b>';\
         log.push(String(document.getElementById('inner')), sr.getElementById('inner').textContent.length);\
         var path = [];\
         sr.firstChild.addEventListener('ping', function (e) { path.push(e.composedPath().length); });\
         document.body.addEventListener('ping', function (e) { path.push(e.target.id); });\
         sr.firstChild.dispatchEvent(new Event('ping', { bubbles: true, composed: true }));\
         log.push(path.join(','));\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    assert_eq!(text(&p, "log"), "open 11 a null 9 7,imperative");
    // The shadow tree is rendered (its own <style> applies inside it only), the slotted span
    // is placed in its slot, and :host styles the host.
    let shadow_p = p
        .doc
        .shadow_including_descendants(Document::ROOT)
        .into_iter()
        .find(|&n| p.doc.is_html(n, "p") && p.doc.containing_shadow_root(n).is_some());
    let shadow_p = shadow_p.expect("the shadow tree's <p>");
    assert_eq!(p.styles.get(shadow_p).unwrap().color, bb_css::Rgba { r: 255, g: 0, b: 0, a: 255 });
    let outside = p.doc.get_element_by_id("outside").unwrap();
    assert_eq!(p.styles.get(outside).unwrap().color, bb_css::Rgba { r: 0, g: 0, b: 255, a: 255 });
    let s = p.doc.get_element_by_id("s").unwrap();
    assert_eq!(p.styles.get(s).unwrap().font_weight, 700);
    assert!(rect(&p, "s")[0] >= 50.0, "the host's padding comes from :host");
    assert_eq!(p.find("Shadow text", 0.0).0, 1);
    assert_eq!(p.find("fallback", 0.0).0, 1);
    assert_eq!(p.find("in shadow", 0.0).0, 1);
}

#[test]
fn defined_pseudo_class() {
    let p = page(
        "<!doctype html><style>:not(:defined) { color: rgb(255, 0, 0) } :defined { color: rgb(0, 128, 0) }</style>\
         <x-later id=later></x-later><x-never id=never></x-never><p id=plain>p</p><p id=log></p><script>\
         var log = [document.querySelectorAll(':not(:defined)').length];\
         customElements.define('x-later', class extends HTMLElement {});\
         log.push(document.getElementById('later').matches(':defined'), document.getElementById('never').matches(':defined'));\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    assert_eq!(text(&p, "log"), "2 true false");
    let color = |id: &str| p.styles.get(p.doc.get_element_by_id(id).unwrap()).unwrap().color;
    assert_eq!(color("later"), bb_css::Rgba { r: 0, g: 128, b: 0, a: 255 });
    assert_eq!(color("never"), bb_css::Rgba { r: 255, g: 0, b: 0, a: 255 });
    assert_eq!(color("plain"), bb_css::Rgba { r: 0, g: 128, b: 0, a: 255 });
}

#[test]
fn byte_streams_and_stream_bodies() {
    let mut p = page(
        "<!doctype html><p id=log>-</p><script>\
         (async function () {\
           var log = [];\
           var reader = new Response('hello bytes').body.getReader({ mode: 'byob' });\
           var r = await reader.read(new Uint8Array(5));\
           log.push(r.value.length, String.fromCharCode.apply(null, r.value));\
           var pulls = 0;\
           var rs = new ReadableStream({ type: 'bytes', autoAllocateChunkSize: 16, pull(c) {\
             var v = c.byobRequest.view; v[0] = 65 + pulls; c.byobRequest.respond(1);\
             if (++pulls == 3) c.close(); } });\
           var all = await new Response(rs).text();\
           log.push(all);\
           var body = new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode('streamed')); c.close(); } });\
           try { new Request('/x', { method: 'POST', body: body }); } catch (e) { log.push(e.name); }\
           var req = new Request('/x', { method: 'POST', body: body, duplex: 'half' });\
           var copy = req.clone();\
           log.push(await req.text(), await copy.text());\
           document.getElementById('log').textContent = log.join(' ');\
         })().catch(function (e) { document.getElementById('log').textContent = 'error ' + e; });</script>",
    );
    wait_for_change(&mut p, "log", "-");
    assert_eq!(text(&p, "log"), "5 hello ABC TypeError streamed streamed");
}

#[test]
fn details_toggle_events_and_exclusive_groups() {
    let mut p = page(
        "<!doctype html><details id=a name=g open><summary>A</summary>a</details>\
         <details id=b name=g><summary>B</summary>b</details><p id=log>-</p><script>\
         var log = [];\
         function note(e) { log.push(e.target.id + ':' + e.oldState + '>' + e.newState); }\
         document.getElementById('a').addEventListener('toggle', note);\
         document.getElementById('b').addEventListener('toggle', note);\
         setTimeout(function () {\
           document.getElementById('b').open = true;\
           setTimeout(function () {\
             log.push(document.getElementById('a').open);\
             document.getElementById('log').textContent = log.join(' ');\
           }, 30);\
         }, 30);</script>",
    );
    wait_for_change(&mut p, "log", "-");
    assert_eq!(text(&p, "log"), "a:closed>open a:open>closed b:closed>open false");
}

#[test]
fn element_internals_and_form_associated_custom_elements() {
    let p = page(
        "<!doctype html><style>x-check:state(on) { color: rgb(0, 128, 0) }</style>\
         <form id=f><label for=c id=l>label</label><x-check id=c name=agree></x-check>\
         <fieldset id=fs disabled><x-check id=d name=off></x-check></fieldset></form><p id=log></p><script>\
         var log = [];\
         class XCheck extends HTMLElement {\
           static formAssociated = true;\
           constructor() { super(); this.i = this.attachInternals(); }\
           formAssociatedCallback(form) { log.push('assoc:' + this.id + ':' + (form && form.id)); }\
           formDisabledCallback(d) { log.push('disabled:' + this.id + ':' + d); }\
           formResetCallback() { log.push('reset:' + this.id); }\
         }\
         customElements.define('x-check', XCheck);\
         var c = document.getElementById('c');\
         c.i.setFormValue('yes'); c.i.states.add('on');\
         document.getElementById('d').i.setFormValue('no');\
         var fd = new FormData(document.getElementById('f'));\
         log.push(Array.from(fd.entries()).join(';'));\
         log.push(c.i.form.id, document.getElementById('l').control.id, c.i.labels.length);\
         log.push(document.getElementById('fs').elements.length, document.forms.length);\
         c.i.setValidity({ valueMissing: true }, 'Check it');\
         var invalid = 0; c.addEventListener('invalid', function () { invalid++; });\
         log.push(c.i.checkValidity(), invalid, c.i.validity.valueMissing, c.i.validationMessage);\
         document.getElementById('f').reset();\
         try { document.createElement('x-check').attachInternals(); } catch (e) { log.push(e.name); }\
         try { c.attachInternals(); } catch (e) { log.push(e.name); }\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    assert_eq!(
        text(&p, "log"),
        "assoc:c:f assoc:d:f disabled:d:true agree,yes f c 1 1 1 false 1 true Check it reset:c reset:d NotSupportedError NotSupportedError"
    );
    let c = p.doc.get_element_by_id("c").unwrap();
    assert_eq!(p.styles.get(c).unwrap().color, bb_css::Rgba { r: 0, g: 128, b: 0, a: 255 });
}

#[test]
fn constraint_validation_from_scripts() {
    let p = page(
        "<!doctype html><form id=f><input id=a required><select id=s required><option value=''>Pick<option>x</select>\
         <input id=u type=url value='nope'></form><p id=log></p><script>\
         var log = [], fired = [];\
         var a = document.getElementById('a'), s = document.getElementById('s'), u = document.getElementById('u');\
         [a, s, u].forEach(function (e) { e.addEventListener('invalid', function () { fired.push(e.id); }); });\
         log.push(a.validity.valueMissing, s.validity.valueMissing, u.validity.typeMismatch, a.willValidate);\
         log.push(document.getElementById('f').checkValidity(), fired.join(''));\
         a.value = 'x'; s.selectedIndex = 1; u.value = 'https://example.test/';\
         log.push(document.getElementById('f').checkValidity());\
         a.setCustomValidity('Taken'); log.push(a.validity.customError, a.validationMessage, a.checkValidity());\
         a.setCustomValidity(''); log.push(a.validity.valid, a.matches(':valid'));\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    assert_eq!(text(&p, "log"), "true true true true false asu true true Taken false true true");
}

#[test]
fn focus_from_scripts() {
    let p = page(
        "<!doctype html><style>:focus { color: rgb(255, 0, 0) } div:focus-within { color: rgb(0, 0, 255) }</style>\
         <input id=a><div id=wrap><button id=b>b</button></div><span id=s>not focusable</span>\
         <div id=host></div><p id=log></p><script>\
         var log = [];\
         var a = document.getElementById('a'), b = document.getElementById('b');\
         ['focus', 'blur', 'focusin', 'focusout'].forEach(function (t) {\
           document.addEventListener(t, function (e) { log.push(t + ':' + e.target.id); }, true);\
         });\
         a.focus(); log.push(document.activeElement.id);\
         b.focus(); log.push(document.activeElement.id);\
         document.getElementById('s').focus(); log.push(document.activeElement.id);\
         var sr = document.getElementById('host').attachShadow({ mode: 'open', delegatesFocus: true });\
         sr.innerHTML = '<span>x</span><input id=inner>';\
         document.getElementById('host').focus();\
         log.push(document.activeElement.id, sr.activeElement.id, document.getElementById('host').matches(':focus'));\
         document.getElementById('host').blur(); log.push(document.activeElement.tagName);\
         b.focus(); b.remove(); log.push(document.activeElement.tagName);\
         a.focus();\
         document.getElementById('log').textContent = log.join(' ');</script>",
    );
    assert_eq!(
        text(&p, "log"),
        "focus:a focusin:a a blur:a focusout:a focus:b focusin:b b b blur:b focusout:b focus:host focusin:host \
         host inner true blur:host focusout:host BODY focus:b focusin:b BODY focus:a focusin:a"
    );
    // The page's focus follows: the input is focused, and :focus styles it.
    let a = p.doc.get_element_by_id("a").unwrap();
    assert_eq!(p.focus.node, Some(a));
    assert_eq!(p.styles.get(a).unwrap().color, bb_css::Rgba { r: 255, g: 0, b: 0, a: 255 });
}

#[test]
fn user_focus_reaches_scripts() {
    let mut p = page(
        "<!doctype html><input id=a><input id=b><p id=log>-</p><script>\
         var log = [];\
         ['a', 'b'].forEach(function (id) {\
           var e = document.getElementById(id);\
           e.addEventListener('focus', function (ev) { log.push('focus:' + id + ':' + (ev.relatedTarget && ev.relatedTarget.id)); });\
           e.addEventListener('blur', function () { log.push('blur:' + id); });\
         });\
         </script>",
    );
    let [x, y, w, h] = rect(&p, "a");
    p.click(x + w / 2.0, y + h / 2.0);
    let [x, y, w, h] = rect(&p, "b");
    p.click(x + w / 2.0, y + h / 2.0);
    p.with_window(|w| {
        w.run_script(
            "document.getElementById('log').textContent = log.join(' ') + ' ' + document.activeElement.id",
        );
    });
    assert_eq!(text(&p, "log"), "focus:a:null blur:a focus:b:a b");
}
