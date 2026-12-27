//! Web Animations on a whole page: they change what is laid out and painted, and the page asks
//! for frames only while one plays.
use std::time::{Duration, Instant};

use bb_engine::{new_client, Page, PageConfig};
use bb_url::Url;

fn page(html: &str) -> Page {
    let config = PageConfig { viewport: (400.0, 300.0), ..Default::default() };
    let url = Url::parse("https://example.test/").unwrap();
    Page::from_html(&new_client(Vec::new()), html, &url, config, 200, false)
}

fn text(p: &Page, id: &str) -> String {
    p.doc.text_content(p.doc.get_element_by_id(id).unwrap())
}

/// The colour of the page at a point.
fn at(p: &Page, x: usize, y: usize) -> [u8; 3] {
    let c = p.render(0.0, 1.0, 400, 300);
    let i = (y * c.w as usize + x) * 4;
    [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
}

const BOX: &str = "<!doctype html><style>body{margin:0} #d{position:absolute;width:100px;height:100px;\
     background:rgb(255,0,0)}</style><div id=d></div><p id=out style='position:absolute;top:200px'></p>";

#[test]
fn a_paused_animation_shows_where_it_is() {
    let mut p = page(&format!(
        "{BOX}<script>var a = d.animate({{left: ['0px', '200px'], backgroundColor: 'rgb(0, 0, 255)'}}, 1000);\
         a.pause(); a.currentTime = 500;\
         out.textContent = d.getBoundingClientRect().left + ' ' + getComputedStyle(d).backgroundColor;</script>"
    ));
    assert_eq!(text(&p, "out"), "100 rgb(128, 0, 128)");
    assert_eq!((at(&p, 50, 50), at(&p, 150, 50)), ([255, 255, 255], [128, 0, 128]));
    p.with_window(|w| {
        w.run_script("a.currentTime = 750");
    });
    assert_eq!((at(&p, 125, 50), at(&p, 225, 50)), ([255, 255, 255], [64, 0, 191]));
    p.with_window(|w| {
        w.run_script("a.cancel()");
    });
    assert_eq!(at(&p, 50, 50), [255, 0, 0]);
}

#[test]
fn a_page_plays_an_animation_to_its_end() {
    let mut p = page(&format!(
        "{BOX}<script>var a = d.animate({{left: ['0px', '200px']}}, {{duration: 150, fill: 'forwards'}});\
         a.onfinish = () => {{ out.textContent = 'done' }};</script>"
    ));
    let mut seen = Vec::new();
    let start = Instant::now();
    while text(&p, "out") != "done" {
        assert!(start.elapsed() < Duration::from_secs(20), "the animation never ends");
        std::thread::sleep(p.script_wakeup().expect("frames while it plays"));
        p.run_scripts();
        let left = (0..400).position(|x| at(&p, x, 50) == [255, 0, 0]).unwrap();
        if seen.last() != Some(&left) {
            seen.push(left);
        }
    }
    assert!(seen.is_sorted() && seen.last() == Some(&200), "{seen:?}");
    // It holds its last value without asking for more frames.
    p.run_scripts();
    assert_eq!(p.script_wakeup(), None);
    assert_eq!(at(&p, 250, 50), [255, 0, 0]);
}

/// Run the page's frames until `done`, which must come soon.
fn run_until(p: &mut Page, what: &str, mut done: impl FnMut(&Page) -> bool) {
    let start = Instant::now();
    while !done(p) {
        assert!(start.elapsed() < Duration::from_secs(20), "never: {what}");
        std::thread::sleep(p.script_wakeup().unwrap_or_else(|| panic!("no frames: {what}")));
        p.run_scripts();
    }
}

/// Where the box is on the page's middle row.
fn left(p: &Page) -> Option<usize> {
    let c = p.render(0.0, 1.0, 400, 300);
    let row = &c.pixels[50 * c.w as usize * 4..];
    (0..400).position(|x| row[x * 4..x * 4 + 3] == [255, 0, 0])
}

/// Nothing keeps the page awake once what is under way is done.
fn rests(p: &mut Page) -> bool {
    (0..5).any(|_| {
        p.run_scripts();
        p.script_wakeup().is_none()
    })
}

fn script(p: &mut Page, src: &str) {
    p.with_window(|w| {
        w.run_script(src);
    });
}

const LOG: &str =
    "for (const e of ['animationstart', 'animationiteration', 'animationend', 'transitionrun', \
     'transitionstart', 'transitionend', 'transitioncancel']) d.addEventListener(e, v => { \
     out.textContent += e + ':' + (v.animationName || v.propertyName) + ' ' });";

/// Wait until the box has moved by itself, which it does slowly: a slow machine skips frames.
fn moves(p: &mut Page) {
    run_until(p, "the box moves", |p| left(p).is_some_and(|x| x > 0));
    assert!(left(p).is_some_and(|x| x < 200), "{:?}", left(p));
}

/// Take the box's animation to `ms`, and run the page's frames until `event` came.
fn seek(p: &mut Page, ms: u32, event: &str) {
    script(p, &format!("d.getAnimations()[0].currentTime = {ms}"));
    run_until(p, event, |p| text(p, "out").contains(event));
}

#[test]
fn a_css_animation_plays_and_ends() {
    let mut p = page(&format!(
        "{BOX}<style>@keyframes slide {{ from {{ left: 0 }} to {{ left: 200px }} }}
         #d {{ animation: slide 10s linear 2 forwards }}</style><script>{LOG}</script>"
    ));
    moves(&mut p);
    seek(&mut p, 11_000, "animationiteration");
    assert!(left(&p).is_some_and(|x| (20..200).contains(&x)), "{:?}", left(&p));
    seek(&mut p, 19_990, "animationend");
    assert_eq!(text(&p, "out"), "animationstart:slide animationiteration:slide animationend:slide ");
    assert_eq!((at(&p, 150, 50), at(&p, 250, 50)), ([255, 255, 255], [255, 0, 0]));
    // It asks for no more frames, and goes with its rule.
    assert!(rests(&mut p));
    script(&mut p, "d.style.animation = 'none'");
    assert_eq!(at(&p, 50, 50), [255, 0, 0]);
}

#[test]
fn a_transition_goes_to_the_new_style() {
    let mut p = page(&format!(
        "{BOX}<style>#d {{ left: 0; transition: left 10s linear }} #d.on {{ left: 200px }}</style><script>{LOG}</script>"
    ));
    assert!(rests(&mut p));
    script(&mut p, "d.className = 'on'");
    moves(&mut p);
    seek(&mut p, 9_990, "transitionend");
    assert_eq!(text(&p, "out"), "transitionrun:left transitionstart:left transitionend:left ");
    assert_eq!(at(&p, 250, 50), [255, 0, 0]);
    assert!(rests(&mut p));
}

#[test]
fn an_element_that_goes_ends_its_animations() {
    let mut p = page(&format!(
        "{BOX}<style>@keyframes pulse {{ to {{ opacity: 0 }} }} #d {{ animation: pulse 1s infinite }}</style>"
    ));
    p.run_scripts();
    assert!(p.script_wakeup().is_some());
    script(&mut p, "d.style.display = 'none'; out.textContent = document.getAnimations().length");
    assert_eq!(text(&p, "out"), "0");
    assert!(rests(&mut p));
}

/// A dialog can fade out: `display` changes when the transition ends.
#[test]
fn an_element_can_fade_in_and_out() {
    let mut p = page(
        "<!doctype html><style>body{margin:0} #d{position:absolute;width:100px;height:100px;background:rgb(255,0,0);\
         transition: opacity 100s linear, display 100s allow-discrete} #d[hidden]{opacity:0;display:none}\
         @starting-style{#d{opacity:0}}</style><div id=d hidden></div>\
         <script>const seek = t => d.getAnimations().forEach(a => { a.pause(); a.currentTime = t })</script>",
    );
    assert_eq!(at(&p, 50, 50), [255, 255, 255]);
    script(&mut p, "d.hidden = false; seek(50000)");
    assert_eq!(at(&p, 50, 50), [255, 128, 128]);
    script(&mut p, "d.getAnimations().forEach(a => a.finish())");
    p.run_scripts();
    assert_eq!(at(&p, 50, 50), [255, 0, 0]);
    script(&mut p, "d.hidden = true; seek(50000)");
    assert_eq!(at(&p, 50, 50), [255, 128, 128]);
    script(&mut p, "d.getAnimations().forEach(a => a.finish())");
    p.run_scripts();
    assert_eq!(at(&p, 50, 50), [255, 255, 255]);
}
