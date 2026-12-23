//! HTML §4.8.11 media elements without playback: the load and resource selection
//! algorithms' states and events, play() and pause(), volume and MediaError.
use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};
use std::rc::Rc;

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn window() -> Window {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><body>");
    window
}

fn run(window: &mut Window, source: &str) {
    if let Err(error) = window.vm.run_script(source) {
        panic!("{}", window.vm.describe(&error))
    }
    window.vm.run_jobs();
    for _ in 0..4 {
        window.run_tasks();
        window.vm.run_jobs();
    }
}

fn check(window: &mut Window, source: &str) {
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{source}: {result:?}");
}

#[test]
fn an_unsupported_src_fails_with_media_err_src_not_supported() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var log = [], v = document.createElement('video');
        for (var t of ['loadstart', 'error', 'play', 'waiting']) v.addEventListener(t, e => log.push(e.type));
        v.src = 'clip.webm';
        var sync = v.networkState;
        var p = v.play(), rejected = '';
        p.catch(e => { rejected = e.name; });
    "#,
    );
    check(
        &mut window,
        r#"
        sync === HTMLMediaElement.NETWORK_NO_SOURCE && v.networkState === v.NETWORK_NO_SOURCE &&
          v.error instanceof MediaError && v.error === v.error &&
          v.error.code === MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED &&
          v.currentSrc === 'https://example.test/clip.webm' && rejected === 'NotSupportedError' &&
          log.join() === 'play,waiting,loadstart,error' && !v.paused &&
          v.canPlayType('video/webm') === '' && isNaN(v.duration) && v.readyState === 0
    "#,
    );
}

#[test]
fn no_source_leaves_the_element_empty_and_removing_src_in_the_same_script_wins() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var v = document.createElement('video'), loadstart = false;
        v.onloadstart = () => { loadstart = true; };
        v.setAttribute('src', '');
        var sync = v.networkState;
        v.removeAttribute('src');
    "#,
    );
    check(&mut window, "sync === 3 && v.networkState === v.NETWORK_EMPTY && !loadstart && v.error === null");
}

#[test]
fn source_children_fire_error_at_each_and_wait() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var v = document.createElement('audio'), errors = 0, mediaError = false;
        v.onerror = () => { mediaError = true; };
        for (var i = 0; i < 2; i++) {
          var s = document.createElement('source');
          s.src = 'a' + i + '.ogg';
          s.onerror = () => { errors++; };
          v.appendChild(s);
        }
        document.body.appendChild(v);
    "#,
    );
    check(
        &mut window,
        "errors === 2 && !mediaError && v.error === null && v.networkState === v.NETWORK_NO_SOURCE",
    );
}

#[test]
fn volume_rates_and_pause() {
    let mut window = window();
    run(
        &mut window,
        r#"
        var v = new Audio(), events = [], threw = [];
        for (var t of ['volumechange', 'ratechange', 'pause', 'timeupdate']) v.addEventListener(t, e => events.push(e.type));
        try { v.volume = 1.5; } catch (e) { threw.push(e.name); }
        try { v.volume = NaN; } catch (e) { threw.push(e.name); }
        v.volume = 0.5; v.muted = true; v.playbackRate = 2;
        v.play().catch(() => {});
        v.pause();
    "#,
    );
    check(
        &mut window,
        r#"
        threw.join() === 'IndexSizeError,TypeError' && v.volume === 0.5 && v.muted && v.paused &&
          events.join() === 'volumechange,volumechange,ratechange,timeupdate,pause' &&
          v.buffered.length === 0 && v.audioTracks === v.audioTracks && v.videoTracks.length === 0
    "#,
    );
}
