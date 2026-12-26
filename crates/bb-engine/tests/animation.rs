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
