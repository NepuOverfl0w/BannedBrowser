//! Frames: framesets, iframes, link targets and frame scrolling (HTML §15.6, §4.8.5, §7.3.1.7).

use bb_engine::{new_client, LinkDisposition, Page, PageConfig, MAX_FRAME_DEPTH};
use bb_url::Url;

fn page_url(name: &str) -> Url {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pages/frames").join(name);
    Url::from_file_path(&p.canonicalize().unwrap().to_string_lossy()).unwrap()
}

fn load(name: &str, w: f32, h: f32) -> Page {
    let client = new_client(Vec::new());
    Page::load(&client, &page_url(name), PageConfig { viewport: (w, h), ..Default::default() })
}

fn titles(p: &Page) -> Vec<String> {
    p.frames.iter().map(|f| f.page.title.clone()).collect()
}

#[test]
fn frameset_loads_nested_frames_with_rects() {
    let p = load("index.html", 900.0, 500.0);
    assert!(p.frameset.is_some());
    assert_eq!(titles(&p), ["banner", "nav", "Welcome"]);
    let r: Vec<_> = p.frames.iter().map(|f| (f.rect.x, f.rect.y, f.rect.w, f.rect.h)).collect();
    // rows="64,*" with a 6px border; inner cols="180,*".
    assert_eq!(r[0], (0.0, 0.0, 900.0, 64.0));
    assert_eq!(r[1], (0.0, 70.0, 180.0, 430.0));
    assert_eq!(r[2], (186.0, 70.0, 714.0, 430.0));
    assert_eq!(p.frames[1].name, "nav");
    assert!(!p.frames[0].scrolling);
    assert_eq!(p.content_height(), 500.0, "a frameset never scrolls itself");
    // Resizing relayouts the frames.
    let mut p = p;
    p.set_viewport(1000.0, 600.0);
    assert_eq!(p.frames[2].rect.w, 814.0);
    assert_eq!(p.frames[2].page.config.viewport, (814.0, 530.0));
}

/// The user's click on a targeted link does what the link says, as following it by hand does.
#[test]
fn clicks_follow_targeted_links() {
    let client = new_client(Vec::new());
    for scripting in [true, false] {
        let config = PageConfig { viewport: (900.0, 500.0), scripting, ..Default::default() };
        let mut p = Page::load(&client, &page_url("index.html"), config);
        let nav = p.frames[1].rect;
        let links = |p: &Page, y: f32| {
            p.link_hit_at(nav.x + 80.0, y).is_some_and(|h| h.url.href().ends_with("links.html"))
        };
        let y = (0..400).map(|y| nav.y + y as f32).find(|&y| links(&p, y)).unwrap() + 4.0;
        let hit = p.click(nav.x + 80.0, y).follow.expect("the click follows the link");
        assert_eq!((hit.target.as_str(), hit.frame_path.as_slice()), ("main", &[1][..]));
        assert_eq!(p.follow_link(&client, hit), LinkDisposition::Frame);
        assert_eq!(titles(&p), ["banner", "nav", "Links"], "scripting: {scripting}");
    }
}

/// The frames of a frameset have boxes for scripts and the mouse.
#[test]
fn framesets_frames_hear_of_the_mouse() {
    let frame = "data:text/html,<title>x</title><body style='margin:0'><a href=b.html \
        style='display:block;height:100px'>link</a><script>document.title = innerWidth + 'x' + innerHeight; \
        for (const t of ['mousemove', 'mousedown', 'click']) addEventListener(t, e => \
        document.title += ` ${t} ${e.target.localName} ${e.clientX},${e.clientY}`)</script>";
    let html = format!(
        "<html><script>onload = () => {{ const r = document.querySelector('frame + frame').getBoundingClientRect(); \
         document.title = [r.x, r.y, r.width, r.height, document.elementFromPoint(150, 50).src.slice(0, 5)]; }}\
         </script><frameset cols='100,*' border=0><frame src='about:blank'><frame src=\"{frame}\"></frameset>"
    );
    let url = Url::parse("https://example.test/").unwrap();
    let config = PageConfig { viewport: (900.0, 500.0), ..Default::default() };
    let mut p = Page::from_html(&new_client(Vec::new()), &html, &url, config, 200, false);
    p.click(150.0, 60.0);
    assert_eq!(p.doc.title(), "100,0,800,500,data:");
    assert_eq!(p.frames[1].page.doc.title(), "800x500 mousedown a 50,60 click a 50,60");
}

#[test]
fn targeted_links_navigate_frames() {
    let client = new_client(Vec::new());
    let mut p = Page::load(
        &client,
        &page_url("index.html"),
        PageConfig { viewport: (900.0, 500.0), ..Default::default() },
    );
    // "Cool Links" in the nav frame (target="main"). Find it via hit testing.
    let nav = p.frames[1].rect;
    let hit = (0..400)
        .step_by(4)
        .find_map(|y| {
            let h = p.link_hit_at(nav.x + 60.0, nav.y + y as f32)?;
            h.url.href().ends_with("links.html").then_some(h)
        })
        .expect("Cool Links link is hit-testable inside the nav frame");
    assert_eq!(hit.target, "main");
    assert_eq!(hit.frame_path, vec![1]);
    assert_eq!(p.follow_link(&client, hit), LinkDisposition::Frame);
    assert_eq!(titles(&p), ["banner", "nav", "Links"]);
    // A link without target inside a frame navigates that frame.
    let main = p.frames[2].rect;
    let hit = (0..300)
        .step_by(4)
        .find_map(|y| {
            let h = p.link_hit_at(main.x + 80.0, main.y + y as f32)?;
            h.url.href().ends_with("welcome.html").then_some(h)
        })
        .unwrap();
    assert_eq!(hit.target, "");
    assert_eq!(p.follow_link(&client, hit), LinkDisposition::Frame);
    assert_eq!(titles(&p)[2], "Welcome");
    // target="_top" leaves the frameset.
    let hit = (0..400)
        .step_by(4)
        .find_map(|y| p.link_hit_at(nav.x + 50.0, nav.y + y as f32).filter(|h| h.target == "_top"))
        .unwrap();
    assert!(
        matches!(p.follow_link(&client, hit), LinkDisposition::Top(u) if u.url.href().ends_with("welcome.html"))
    );
    // Unknown names and _blank open a new tab.
    let mut h = p.link_hit_at(nav.x + 60.0, nav.y + 40.0).unwrap_or(bb_engine::LinkHit {
        url: page_url("links.html"),
        target: String::new(),
        frame_path: vec![1],
        post: None,
        source: Default::default(),
    });
    h.target = "_blank".into();
    assert!(matches!(p.follow_link(&client, h.clone()), LinkDisposition::NewTab(_)));
    h.target = "nonexistent".into();
    assert!(matches!(p.follow_link(&client, h), LinkDisposition::NewTab(_)));
}

#[test]
fn frames_scroll_independently() {
    let mut p = load("index.html", 900.0, 500.0);
    let main = p.frames[2].rect;
    assert_eq!(p.scroll_at(main.x + 10.0, main.y + 10.0, 0.0, 200.0), (0.0, 0.0));
    assert_eq!(p.frames[2].scroll_y, 200.0);
    // scrolling="no" banner doesn't consume the wheel.
    assert_eq!(p.scroll_at(10.0, 10.0, 0.0, 100.0), (0.0, 100.0));
    // Scrolling up past the top is not consumed.
    assert_eq!(p.scroll_at(main.x + 10.0, main.y + 10.0, 0.0, -1000.0), (0.0, 0.0));
    assert_eq!(p.scroll_at(main.x + 10.0, main.y + 10.0, 0.0, -10.0), (0.0, -10.0));
    // The rendered frame shows the scrolled content (no panic, right size).
    let c = p.render(0.0, 1.0, 900, 500);
    assert_eq!(c.to_rgba().len(), 900 * 500 * 4);
}

#[test]
fn iframes_load_src_and_srcdoc_and_accept_targets() {
    let client = new_client(Vec::new());
    let mut p = Page::load(
        &client,
        &page_url("inline.html"),
        PageConfig { viewport: (900.0, 400.0), ..Default::default() },
    );
    assert!(p.frameset.is_none());
    assert_eq!(p.frames.len(), 2);
    assert_eq!(p.frames[0].page.title, "Links");
    assert_eq!(p.frames[0].name, "inner");
    assert_eq!((p.frames[0].rect.w, p.frames[0].rect.h), (320.0, 120.0));
    assert!(p.frames[1].page.doc.text_content(bb_dom::Document::ROOT).contains("srcdoc content"));
    let hit = (0..400)
        .step_by(3)
        .find_map(|y| p.link_hit_at(60.0, y as f32).filter(|h| h.target == "inner"))
        .expect("link targeting the iframe");
    assert_eq!(p.follow_link(&client, hit), LinkDisposition::Frame);
    assert_eq!(p.frames[0].page.title, "Welcome");
}

#[test]
fn self_framing_page_stops_at_depth_limit() {
    fn depth(p: &Page) -> u8 {
        p.frames.iter().map(|f| 1 + depth(&f.page)).max().unwrap_or(0)
    }
    let config = PageConfig { viewport: (800.0, 600.0), scripting: false, ..Default::default() };
    let client = new_client(Vec::new());
    assert_eq!(depth(&Page::load(&client, &page_url("recursive.html"), config)), MAX_FRAME_DEPTH);
    // With scripts, it is in itself once, where its frame stays blank.
    let p = load("recursive.html", 800.0, 600.0);
    assert_eq!(depth(&p), 2);
    let inner = &p.frames[0].page;
    assert_eq!(inner.url.href(), p.url.href());
    assert_eq!(inner.frames[0].page.url.href(), "about:blank");
    // Pages in one another.
    let nested = |inner: String| {
        format!("<iframe srcdoc=\"{}\"></iframe>", inner.replace('&', "&amp;").replace('"', "&quot;"))
    };
    let html = (0..MAX_FRAME_DEPTH + 3).fold("<p>".to_string(), |inner, _| nested(inner));
    let config = PageConfig { viewport: (800.0, 600.0), ..Default::default() };
    let p = Page::from_html(&client, &html, &page_url("index.html"), config, 200, false);
    assert_eq!(depth(&p), MAX_FRAME_DEPTH);
}

#[test]
fn image_at_finds_images_including_inside_frames() {
    let client = new_client(Vec::new());
    let html = "<body style='margin:0'><img src='pic.gif' width=50 height=40><iframe srcdoc=\"<body style='margin:0'><img src='in.png' width=30 height=30>\" width=100 height=100 style='border:0'></iframe>";
    let url = page_url("index.html");
    let p = Page::from_html(
        &client,
        html,
        &url,
        PageConfig { viewport: (400.0, 300.0), ..Default::default() },
        200,
        false,
    );
    // The 40px image sits on the baseline of a line made 100px tall by the iframe.
    assert_eq!(p.image_at(10.0, 10.0), None, "above the image");
    assert!(p.image_at(10.0, 80.0).unwrap().href().ends_with("/frames/pic.gif"));
    let f = p.frames[0].rect;
    assert!(p.image_at(f.x + 5.0, f.y + 5.0).unwrap().href().ends_with("/frames/in.png"));
    assert_eq!(p.image_at(f.x + 80.0, f.y + 80.0), None, "iframe background, no image");
}

#[test]
fn frame_urls_snapshot_and_restore() {
    let client = new_client(Vec::new());
    let mut p = Page::load(
        &client,
        &page_url("index.html"),
        PageConfig { viewport: (900.0, 500.0), ..Default::default() },
    );
    let initial = p.frame_urls();
    let paths: Vec<Vec<usize>> = initial.iter().map(|(path, _)| path.clone()).collect();
    assert_eq!(paths, vec![vec![0], vec![1], vec![2]]);
    assert!(initial[2].1.href().ends_with("welcome.html"));
    // Navigate the main frame, as a targeted link would.
    assert!(p.navigate_frame(&client, &[2], &page_url("links.html")));
    let after = p.frame_urls();
    assert!(after[2].1.href().ends_with("links.html"));
    // Restoring the first snapshot only reloads the frame that differs.
    // (A reload resets a frame's scroll position, so a scrolled nav frame shows whether it
    // was reloaded.)
    p.frames[1].scroll_y = 7.0;
    assert!(p.restore_frames(&client, &initial));
    assert_eq!(titles(&p), ["banner", "nav", "Welcome"]);
    assert_eq!(p.frames[1].scroll_y, 7.0, "unchanged frames are not reloaded");
    assert_eq!(p.frames[2].scroll_y, 0.0);
    // Already in that state: nothing to do.
    assert!(!p.restore_frames(&client, &initial));
    // And forward again.
    assert!(p.restore_frames(&client, &after));
    assert_eq!(titles(&p)[2], "Links");
}

/// A page with one sandboxed frame (`sandbox`), filled by `body`.
fn sandboxed(sandbox: &str, body: &str, scripting: bool) -> Page {
    let html = format!(
        "<!doctype html><body style='margin:0'><iframe name=f sandbox='{sandbox}' srcdoc=\"\
         <body style='margin:0'>{body}\" width=300 height=200 style='border:0'></iframe>"
    );
    let url = Url::parse("https://example.test/").unwrap();
    let config = PageConfig { viewport: (400.0, 300.0), scripting, ..Default::default() };
    Page::from_html(&new_client(Vec::new()), &html, &url, config, 200, true)
}

#[test]
fn a_sandbox_limits_where_links_go() {
    use bb_webapi::sandbox::parse;
    let client = new_client(Vec::new());
    let link = |target: &str| format!("<a href='https://a.test/' target='{target}'>link link</a>");
    for scripting in [true, false] {
        let follow = |sandbox: &str, target: &str| {
            let mut p = sandboxed(sandbox, &link(target), scripting);
            let hit = p.link_hit_at(5.0, 8.0).expect("the frame's link");
            p.follow_link(&client, hit)
        };
        for target in ["_top", "_parent", "_blank", "elsewhere"] {
            assert_eq!(follow("allow-scripts", target), LinkDisposition::Blocked, "{target}");
        }
        // A new tab keeps the sandbox, unless it may escape.
        let popups = ["allow-popups", "allow-popups allow-popups-to-escape-sandbox"];
        for (tokens, flags) in popups.into_iter().zip([parse("allow-popups"), 0]) {
            match follow(tokens, "_blank") {
                LinkDisposition::NewTab(r) => assert_eq!(r.sandbox, flags, "{tokens}"),
                other => panic!("{tokens}: {other:?}"),
            }
        }
        assert!(matches!(follow("allow-top-navigation", "_top"), LinkDisposition::Top(r) if r.sandbox == 0));
        // A download is blocked before anything is fetched.
        let p = sandboxed("allow-scripts", "<a download href='https://a.test/'>link link</a>", scripting);
        assert!(p.link_hit_at(5.0, 8.0).is_none());
    }
}

#[test]
fn a_sandbox_turns_off_forms_and_scripts() {
    let body = "<form action='https://a.test/'><button style='width:100px;height:40px'>Go</button></form>\
                <noscript>no scripts here</noscript><script>document.title = 'ran'</script>";
    for scripting in [true, false] {
        let mut p = sandboxed("", body, scripting);
        assert!(p.click(20.0, 20.0).submit.is_none(), "scripting {scripting}");
        assert_eq!(p.frames[0].page.title, "");
        let mut p = sandboxed("allow-forms allow-scripts", body, scripting);
        assert!(p.click(20.0, 20.0).submit.is_some(), "scripting {scripting}");
        assert_eq!(p.frames[0].page.title, if scripting { "ran" } else { "" });
    }
    // noscript is shown where scripts can't run.
    let height = |sandbox: &str| {
        sandboxed(sandbox, "<noscript><p style='height:250px'>", true).frames[0].page.content_height()
    };
    assert!(height("") >= 250.0);
    assert!(height("allow-scripts") < 250.0);
}

#[test]
fn a_tab_opened_from_a_sandbox_is_sandboxed() {
    use bb_webapi::sandbox::parse;
    let client = new_client(Vec::new());
    let url = Url::parse("https://example.test/").unwrap();
    let html = "<!doctype html><title>-</title><script>document.title = origin</script>";
    let title = |sandbox| {
        let config = PageConfig { sandbox, ..Default::default() };
        Page::from_html(&client, html, &url, config, 200, true).title
    };
    assert_eq!(title(0), "https://example.test");
    assert_eq!(title(parse("allow-scripts")), "null");
    assert_eq!(title(parse("allow-same-origin")), "-");
}

/// A page that `html` makes, in a small window.
fn page_of(html: &str, scripting: bool) -> Page {
    let url = Url::parse("https://example.test/dir/page.html").unwrap();
    let config = PageConfig { viewport: (400.0, 300.0), scripting, ..Default::default() };
    Page::from_html(&new_client(Vec::new()), html, &url, config, 200, true)
}

#[test]
fn clicked_javascript_links_run_in_their_target() {
    let client = new_client(Vec::new());
    let page = |target: &str, code: &str| {
        format!(
            "<!doctype html><title>Old</title><body style='margin:0'><a target='{target}' \
             href=\"javascript:{code}\">link link</a><br><iframe name=f srcdoc='<title>F</title>'></iframe>"
        )
    };
    let click = |p: &mut Page| {
        assert!(p.script_click(5.0, 8.0));
        let hit = p.link_hit_at(5.0, 8.0).expect("the link");
        p.follow_link(&client, hit)
    };
    // It runs once, and the page stays.
    let mut p = page_of(&page("", "void(document.title += '!')"), true);
    assert_eq!(click(&mut p), LinkDisposition::Script);
    assert_eq!(p.title, "Old!");
    assert!(p.take_script_navigation().is_none() && p.take_script_document().is_none());
    // A string is the page's new document, at the same URL and with the same base.
    let code = "'<title>New</title><a href=x>link link</a><script>document.title += document.URL</script>'";
    let mut p = page_of(&page("", code), true);
    assert_eq!(click(&mut p), LinkDisposition::Script);
    let new = p.take_script_document().expect("a document");
    assert_eq!(new.title, "Newhttps://example.test/dir/page.html");
    assert_eq!((new.url.href(), new.secure), (p.url.href(), true));
    // In a frame, by name.
    let mut p = page_of(&page("f", "'<title>' + parent.document.title + '</title>'"), true);
    assert_eq!(click(&mut p), LinkDisposition::Script);
    assert_eq!(titles(&p), ["Old"]);
    // A new window or one without scripting has nothing to run it.
    for (target, scripting) in [("_blank", true), ("elsewhere", true), ("", false)] {
        let mut p = page_of(&page(target, "'x'"), scripting);
        assert_eq!(click(&mut p), LinkDisposition::Blocked, "{target}");
        assert!(p.take_script_popups().is_empty() && p.take_script_document().is_none());
    }
}

#[test]
fn a_javascript_links_document_keeps_the_sandbox() {
    let mut p = sandboxed(
        "allow-scripts",
        "<a href='javascript:&quot;<title>&quot; + origin + &quot;</title><script>\
         document.title += origin</script>&quot;'>link link</a>",
        true,
    );
    let hit = p.link_hit_at(5.0, 8.0).expect("the frame's link");
    assert_eq!(p.follow_link(&new_client(Vec::new()), hit), LinkDisposition::Script);
    assert_eq!(titles(&p), ["nullnull"]);
}

#[test]
fn clicked_links_go_through_the_pages_navigate_event() {
    let client = new_client(Vec::new());
    let page = |href: &str| {
        let html = format!(
            "<!doctype html><title>T</title><body style='margin:0'><a href='{href}'>link link</a>\
             <div style='height: 2000px'></div><p id=far>far</p><script>\
             navigation.onnavigate = e => {{ document.title += e.userInitiated + e.sourceElement.localName;\
               if (e.destination.url.endsWith('app')) e.intercept(); }}</script>"
        );
        page_of(&html, true)
    };
    let click = |p: &mut Page| {
        assert!(p.script_click(5.0, 8.0));
        let hit = p.link_hit_at(5.0, 8.0).expect("the link");
        p.follow_link(&client, hit)
    };
    // One the page doesn't handle is the tab's to load.
    let mut p = page("next.html");
    assert!(matches!(click(&mut p), LinkDisposition::Top(r) if r.url.pathname() == "/dir/next.html"));
    assert_eq!(p.title, "Ttruea");
    assert!(p.take_script_history().is_empty());
    // One it handles only changes the URL.
    let mut p = page("app");
    assert_eq!(click(&mut p), LinkDisposition::Script);
    let changes: Vec<_> = p.take_script_history().into_iter().map(|(u, push)| (u.href(), push)).collect();
    assert_eq!(changes, [("https://example.test/dir/app".to_string(), true)]);
    assert!(p.take_script_navigation().is_none());
    // A fragment is a place in the page, which comes into view.
    let mut p = page("#far");
    assert_eq!(click(&mut p), LinkDisposition::Script);
    assert_eq!(p.take_script_history().len(), 1);
    assert!(p.take_scroll().is_some_and(|y| y > 1300.0));
}

#[test]
fn links_follow_the_url_that_scripts_gave_the_page() {
    let client = new_client(Vec::new());
    let html = "<!doctype html><body style='margin:0'><a href='next.html'>link link</a>\
        <script>history.pushState(null, '', '/other/place')</script>";
    let mut p = page_of(html, true);
    assert_eq!(p.url.pathname(), "/other/place");
    assert_eq!(p.loaded_url.pathname(), "/dir/page.html");
    let hit = p.link_hit_at(5.0, 8.0).expect("the link");
    assert!(
        matches!(p.follow_link(&client, hit), LinkDisposition::Top(r) if r.url.pathname() == "/other/next.html")
    );
}
