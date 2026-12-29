//! Web fonts over real sockets: pages show the fonts of their `@font-face` rules, with scripts on
//! and off, and ask for those that their text needs.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bb_engine::{Page, PageConfig};
use bb_net::{Client, ClientConfig};
use bb_url::Url;

/// "A" in it is 0.6 em wide, 0.5 em high above the baseline (see bb-text's testdata/make.py).
const BOXES: &[u8] = include_bytes!("../../bb-text/testdata/boxes.woff2");
/// The same as a variable font: up to 1 em at weight 900.
const VAR: &[u8] = include_bytes!("../../bb-text/testdata/var.woff2");

/// What is at a path: its type, headers and body, and how long that takes.
type Resource = (&'static str, &'static str, Vec<u8>, u64);

struct Server {
    origin: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn new(at: impl Fn(&str) -> Option<Resource> + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (log, at) = (requests.clone(), Arc::new(at));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (log, at) = (log.clone(), at.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    if reader.read_line(&mut request).is_err() {
                        return;
                    }
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                        line.clear();
                    }
                    let path = request.split(' ').nth(1).unwrap_or("/").to_string();
                    log.lock().unwrap().push(path.clone());
                    let (status, ty, headers, body) = match at(&path) {
                        Some((ty, headers, body, ms)) => {
                            std::thread::sleep(Duration::from_millis(ms));
                            ("200 OK", ty, headers, body)
                        }
                        None => ("404 Not Found", "text/plain", "", Vec::new()),
                    };
                    let length = body.len();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: {ty}\r\n{headers}Content-Length: {length}\r\n\
                         Connection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(&body);
                });
            }
        });
        Server { origin, requests }
    }

    fn count(&self, path: &str) -> usize {
        self.requests.lock().unwrap().iter().filter(|p| *p == path).count()
    }

    fn load(&self, path: &str, scripting: bool) -> Page {
        let client = Client::new(ClientConfig { no_proxy_env: true, ..Default::default() });
        let config = PageConfig { viewport: (800.0, 600.0), scripting, ..Default::default() };
        Page::load(&client, &Url::parse(&format!("{}{path}", self.origin)).unwrap(), config)
    }
}

fn html(s: &str) -> Option<Resource> {
    Some(("text/html", "", format!("<!doctype html><title>t</title>{s}").into_bytes(), 0))
}

fn css(s: &str) -> Option<Resource> {
    Some(("text/css", "", s.as_bytes().to_vec(), 0))
}

fn font(bytes: &[u8]) -> Option<Resource> {
    Some(("font/woff2", "", bytes.to_vec(), 0))
}

fn width(page: &Page, id: &str) -> f32 {
    let node = page.doc.get_element_by_id(id).unwrap();
    bb_layout::element_box(&page.layout, &page.doc, node).unwrap().border.w
}

/// Run the page's scripts until `done`.
fn run_until(page: &mut Page, done: impl Fn(&Page) -> bool) {
    let start = Instant::now();
    while !done(page) {
        assert!(start.elapsed() < Duration::from_secs(20), "it never came to that: {:?}", page.title);
        page.run_scripts();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn text_is_in_the_fonts_that_its_page_brings() {
    for scripting in [true, false] {
        let server = Server::new(|path| match path {
            "/page" => html(
                "<link rel=stylesheet href=/css/site.css><style>span{font-size:100px;line-height:1}
                 @font-face{font-family:Unused;src:url(/unused.woff2)}
                 @font-face{font-family:Boxes;src:url(/bold.woff2);font-weight:bold}</style>
                 <span id=a style='font-family:Boxes'>A</span><br>
                 <span id=b style='font-family:Imported'>AA</span><br>
                 <span id=c style='font-family:Var;font-weight:900'>A</span><br>
                 <span id=d style='font-family:Unused,Boxes'></span>",
            ),
            // What sheets refer to is relative to them.
            "/css/site.css" => css("@import url(more/imported.css);
                 @font-face{font-family:Boxes;src:url(../no.woff2),url(../fonts/a.svg) format('svg'),
                 url(../fonts/boxes.woff2) format('woff2')}"),
            "/css/more/imported.css" => css("@font-face{font-family:Imported;src:url(boxes.woff2)}
                 @font-face{font-family:Var;src:url(var.woff2);font-weight:100 900}"),
            "/fonts/boxes.woff2" | "/css/more/boxes.woff2" => font(BOXES),
            "/css/more/var.woff2" => font(VAR),
            _ => None,
        });
        let page = server.load("/page", scripting);
        assert_eq!([width(&page, "a"), width(&page, "b"), width(&page, "c")], [60.0, 120.0, 100.0]);
        for (path, count) in [
            ("/no.woff2", 1),
            ("/fonts/a.svg", 0),
            ("/fonts/boxes.woff2", 1),
            ("/css/more/boxes.woff2", 1),
            ("/css/more/var.woff2", 1),
            ("/bold.woff2", 0),
        ] {
            assert_eq!(server.count(path), count, "{path}, scripting: {scripting}");
        }
    }
}

#[test]
fn only_characters_in_its_range_are_in_a_font() {
    for scripting in [true, false] {
        let server = Server::new(|path| match path {
            "/page" => html(
                "<style>p{font:100px/1 F;position:absolute}
                 @font-face{font-family:F;src:url(/first.woff2);unicode-range:U+20-41}
                 @font-face{font-family:F;src:url(/second.woff2);unicode-range:U+42-4F,U+4??;size-adjust:50%}
                 @font-face{font-family:F;src:url(/third.woff2);unicode-range:U+370-3ff}</style>
                 <p id=a>A</p><p id=b>B</p><p id=ab>AB</p>",
            ),
            "/first.woff2" | "/second.woff2" => font(BOXES),
            _ => None,
        });
        let page = server.load("/page", scripting);
        assert_eq!([width(&page, "a"), width(&page, "b"), width(&page, "ab")], [60.0, 30.0, 90.0]);
        assert_eq!(server.count("/third.woff2"), 0);
    }
}

#[test]
fn fonts_of_others_must_be_shared_and_allowed() {
    for scripting in [true, false] {
        let far = Server::new(|path| match path {
            "/shared.woff2" => Some(("font/woff2", "Access-Control-Allow-Origin: *\r\n", BOXES.to_vec(), 0)),
            "/own.woff2" => font(BOXES),
            _ => None,
        });
        let origin = far.origin.clone();
        let faces = |origin: &str| {
            format!(
                "<style>p{{font:100px/1 monospace;position:absolute}}
                 @font-face{{font-family:Shared;src:url({origin}/shared.woff2)}}
                 @font-face{{font-family:Own;src:url({origin}/own.woff2)}}</style>
                 <p id=shared style='font-family:Shared,monospace'>AA</p>
                 <p id=own style='font-family:Own,monospace'>AA</p><p id=plain>AA</p>"
            )
        };
        let server = Server::new(move |path| {
            let (ty, _, body, _) = html(&faces(&origin))?;
            let policy = match path {
                "/page" => "",
                "/strict" => "Content-Security-Policy: font-src 'self'\r\n",
                _ => return None,
            };
            Some((ty, policy, body, 0))
        });
        let page = server.load("/page", scripting);
        assert_eq!(width(&page, "shared"), 120.0);
        assert_eq!(width(&page, "own"), width(&page, "plain"));
        assert_eq!((far.count("/shared.woff2"), far.count("/own.woff2")), (1, 1));
        let page = server.load("/strict", scripting);
        assert_eq!(width(&page, "shared"), width(&page, "plain"));
        assert_eq!((far.count("/shared.woff2"), far.count("/own.woff2")), (1, 1));
    }
}

/// Resource Timing §3.3: the fonts that style sheets of other origins ask for show, but scripts, which
/// may not look into those sheets, don't get to know of them.
#[test]
fn scripts_are_not_told_what_sheets_of_others_load() {
    let far = Server::new(|path| {
        let shared = "Access-Control-Allow-Origin: *\r\n";
        let face = |name: &str| format!("@font-face{{font-family:{name};src:url({name}.woff2)}}");
        let sheet = |headers, text: String| Some(("text/css", headers, text.into_bytes(), 0));
        match path {
            "/a.css" => sheet("", format!("@import 'b.css';{}", face("A"))),
            "/b.css" => sheet("", face("B")),
            "/c.css" => sheet(shared, face("C")),
            _ if path.ends_with(".woff2") => Some(("font/woff2", shared, BOXES.to_vec(), 0)),
            _ => None,
        }
    });
    let origin = far.origin.clone();
    let server = Server::new(move |path| match path {
        "/page" => html(&format!(
            "<link rel=stylesheet href='{origin}/a.css'>
             <link rel=stylesheet href='{origin}/c.css' crossorigin>
             <link rel=stylesheet href='d.css'>
             <style>p{{font:100px/1 monospace;position:absolute}}</style>
             <p id=a style='font-family:A'>AA</p><p id=b style='font-family:B'>AA</p>
             <p id=c style='font-family:C'>AA</p><p id=d style='font-family:D'>AA</p>
             <script>onload = () => setTimeout(() => {{
               const names = performance.getEntriesByType('resource').map(e => e.name.split('/').pop());
               document.title = names.filter(n => n.endsWith('woff2')).sort();
             }}, 1)</script>"
        )),
        "/d.css" => css("@font-face{font-family:D;src:url(D.woff2)}"),
        "/D.woff2" => font(BOXES),
        _ => None,
    });
    let mut page = server.load("/page", true);
    run_until(&mut page, |p| p.title != "t");
    assert_eq!(page.title, "C.woff2,D.woff2");
    assert_eq!(["a", "b", "c", "d"].map(|id| width(&page, id)), [120.0; 4]);
}

#[test]
fn a_late_font_takes_its_place_when_it_comes() {
    let server = Server::new(|path| {
        match path {
        "/page" => html(
            "<style>p{font:100px/1 Late,monospace;position:absolute}
             @font-face{font-family:Late;src:url(/late.woff2);font-display:swap}
             @font-face{font-family:TooLate;src:url(/too-late.woff2);font-display:optional}</style>
             <p id=a>AAA</p><p id=b style='font-family:TooLate,monospace'>AAA</p>
             <p id=c style='font-family:monospace'>AAA</p>
             <script>var log = [document.fonts.status];
             document.fonts.ready.then(() => log.push('ready', a.offsetWidth));
             onload = () => { log.push('load', [...document.fonts].map(f => f.status)); document.title = log; }</script>",
        ),
        "/late.woff2" | "/too-late.woff2" => Some(("font/woff2", "", BOXES.to_vec(), 700)),
        _ => None,
    }
    });
    let mut page = server.load("/page", true);
    let plain = width(&page, "c");
    assert!(plain != 180.0 || width(&page, "a") == plain);
    // The load event waits for fonts, and has a task of its own once they are there (HTML §13.2.7).
    assert_eq!(page.title, "t");
    run_until(&mut page, |p| p.title != "t");
    assert_eq!(page.title, "loading,ready,180,load,loaded,loaded");
    assert_eq!((width(&page, "a"), width(&page, "b")), (180.0, plain));
}

/// The load event of a page comes right after that of the last frame it waited for.
#[test]
fn a_page_loads_with_its_frames_fonts() {
    let server = Server::new(|path| match path {
        "/page" => {
            html("<script>log = []; onload = () => log.push('page')</script><iframe src=/frame></iframe>")
        }
        "/frame" => html(
            "<style>@font-face{font-family:Late;src:url(/late.woff2);font-display:swap}</style>
             <p style='font-family:Late'>AAA</p><script>
             document.fonts.ready.then(() => parent.log.push('ready'));
             onload = () => {
               parent.log.push('frame');
               setTimeout(() => { parent.log.push('timer'); parent.document.title = parent.log; });
             }</script>",
        ),
        "/late.woff2" => Some(("font/woff2", "", BOXES.to_vec(), 400)),
        _ => None,
    });
    let mut page = server.load("/page", true);
    run_until(&mut page, |p| p.title != "t");
    assert_eq!(page.title, "ready,frame,page,timer");
}

#[test]
fn scripts_bring_text_that_needs_other_fonts() {
    let server = Server::new(|path| match path {
        "/page" => html(
            "<style>p{font:100px/1 monospace;position:absolute}
             @font-face{font-family:Boxes;src:url(/boxes.woff2)}
             @font-face{font-family:Var;src:url(/var.woff2);font-weight:100 900}</style>
             <p id=a>A</p><p id=b>AA</p><p id=c>A</p><script>
             onload = () => setTimeout(() => {
               a.style.fontFamily = 'Boxes';
               var f = new FontFace('Mine', 'url(/boxes.woff2)', {sizeAdjust: '1%'});
               f.sizeAdjust = '200%';
               document.fonts.add(f); f.load();
               b.style.fontFamily = 'Mine';
             }, 1);</script>",
        ),
        "/boxes.woff2" => font(BOXES),
        "/var.woff2" => font(VAR),
        _ => None,
    });
    let mut page = server.load("/page", true);
    assert_eq!(server.count("/boxes.woff2"), 0);
    run_until(&mut page, |p| width(p, "a") == 60.0 && width(p, "b") == 240.0);
    // A rule that comes later.
    let mut w = page.script.take().unwrap();
    w.swap_document(&mut page.doc);
    w.vm.run_script("c.style.font = '900 100px/1 Var'; document.styleSheets[0].deleteRule(1)").unwrap();
    w.swap_document(&mut page.doc);
    page.script = Some(w);
    page.with_window(|w| w.host.mark_dirty());
    run_until(&mut page, |p| width(p, "c") == 100.0);
    assert!(width(&page, "a") != 60.0);
}

#[test]
fn frames_have_their_own_fonts() {
    for scripting in [true, false] {
        let server = Server::new(|path| match path {
            "/page" => html(
                "<style>@font-face{font-family:Outer;src:url(/boxes.woff2)}</style>
                 <iframe src=/frame width=700></iframe>",
            ),
            "/frame" => html(
                "<style>p{font:100px/1 monospace;position:absolute}
                 @font-face{font-family:Boxes;src:url(/boxes.woff2)}</style>
                 <p id=a style='font-family:Boxes'>AA</p><p id=b style='font-family:Outer,monospace'>AA</p>
                 <p id=c>AA</p>",
            ),
            "/boxes.woff2" => font(BOXES),
            _ => None,
        });
        let page = server.load("/page", scripting);
        let frame = &page.frames[0].page;
        assert_eq!(width(frame, "a"), 120.0, "scripting: {scripting}");
        assert_eq!(width(frame, "b"), width(frame, "c"));
    }
}

#[test]
fn closed_pages_leave_no_fonts() {
    for scripting in [true, false] {
        let server = Server::new(|path| match path {
            "/page" => html(
                "<style>@font-face{font-family:Boxes;src:url(/boxes.woff2)}</style>
                 <p id=a style='font:100px Boxes'>A</p>",
            ),
            "/boxes.woff2" => font(BOXES),
            _ => None,
        });
        let faces = || bb_text::FontSystem::lock().web_fonts_in_use();
        let page = server.load("/page", scripting);
        page.render(0.0, 1.0, 100, 100);
        assert!(faces() > 0);
        drop(page);
        // (Other tests' pages come and go meanwhile.)
        let start = Instant::now();
        while faces() > 0 {
            assert!(start.elapsed() < Duration::from_secs(20), "{} fonts are left", faces());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
