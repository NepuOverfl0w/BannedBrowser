//! HTML §8.9.1 Navigator as an interface, its plugin arrays, and the Document members of
//! HTML §3.1.3 and §6.8.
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

fn check(url: &str, source: &str) {
    let mut window = Window::new(Url::parse(url).unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><body>");
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error))
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{source}: {result:?}");
}

#[test]
fn navigator_members_are_brand_checked_prototype_attributes() {
    check(
        "https://example.test/",
        r#"
        var d = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent');
        var threw = false;
        try { d.get.call({}); } catch (e) { threw = e instanceof TypeError; }
        navigator instanceof Navigator && clientInformation === navigator && threw &&
          typeof d.get === 'function' && !Object.hasOwn(navigator, 'userAgent') &&
          navigator.languages === navigator.languages && Object.isFrozen(navigator.languages) &&
          navigator.plugins instanceof PluginArray && navigator.plugins.length === 0 &&
          navigator.plugins.namedItem('PDF Viewer') === null && navigator.mimeTypes.length === 0 &&
          navigator.userActivation instanceof UserActivation && !navigator.userActivation.isActive &&
          typeof navigator.registerProtocolHandler === 'function' &&
          external instanceof External && external.IsSearchProviderInstalled() === undefined
    "#,
    );
}

#[test]
fn protocol_handlers_are_secure_context_only() {
    check(
        "http://example.test/",
        "!('registerProtocolHandler' in navigator) && navigator.userAgent.length > 0",
    );
}

#[test]
fn document_visibility_design_mode_and_commands() {
    check(
        "https://example.test/",
        r#"
        var other = document.implementation.createHTMLDocument('');
        document.designMode = 'ON';
        var on = document.designMode;
        document.designMode = 'bogus';
        /^\d\d\/\d\d\/\d{4} \d\d:\d\d:\d\d$/.test(document.lastModified) &&
          document.visibilityState === 'visible' && !document.hidden &&
          other.visibilityState === 'hidden' && other.hidden && on === 'on' &&
          document.designMode === 'on' && other.designMode === 'off' &&
          document.execCommand('bold') === false && document.queryCommandSupported('bold') === false &&
          document.queryCommandValue('bold') === ''
    "#,
    );
}

#[test]
fn window_and_canvas_members_check_this_and_argument_counts() {
    check(
        "https://example.test/",
        r#"
        var threw = [];
        function t(f) { try { f(); threw.push('none'); } catch (e) { threw.push(e.name); } }
        var getClosed = Object.getOwnPropertyDescriptor(window, 'closed').get;
        t(() => getClosed.call({}));
        t(() => window.alert.call({}));
        var ctx = document.createElement('canvas').getContext('2d');
        var lw = Object.getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, 'lineWidth');
        t(() => lw.set.call({}, 2));
        t(() => ctx.createLinearGradient.call(null, 0, 0, 1, 1));
        t(() => ctx.arc(0, 0, 1, 0));
        ctx.imageSmoothingQuality = 'high';
        ctx.imageSmoothingQuality = 'bogus';
        threw.join() === 'TypeError,TypeError,TypeError,TypeError,TypeError' &&
          getClosed.call(undefined) === false && getClosed.call(window) === false &&
          (function () { return this.name; })() === '' && window.captureEvents() === undefined &&
          ctx.imageSmoothingQuality === 'high'
    "#,
    );
}

#[test]
fn bars_lenient_handlers_and_video_size() {
    check(
        "https://example.test/",
        r#"
        var d = Object.getOwnPropertyDescriptor(Document.prototype, 'onreadystatechange');
        var x = Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, 'onreadystatechange');
        var xThrew = false;
        try { x.get.call({}); } catch (e) { xThrew = e instanceof TypeError; }
        var ci = Object.getOwnPropertyDescriptor(window, 'clientInformation');
        toolbar instanceof BarProp && toolbar.visible === true && d.get.call({}) === undefined &&
          xThrew && typeof ci.get === 'function' && clientInformation === navigator &&
          Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onmouseenter').get.call({}) === undefined &&
          document.createElement('video').videoWidth === 0
    "#,
    );
}

#[test]
fn message_event_ports_and_init_message_event() {
    check(
        "https://example.test/",
        r#"
        var ch = new MessageChannel();
        var e = new MessageEvent('message', { data: 5, ports: [ch.port1] });
        var plain = new MessageEvent('message');
        var threw = [];
        try { new MessageEvent('message', { ports: [{}] }); } catch (x) { threw.push(x.name); }
        try { plain.initMessageEvent('m', false, false, 1, '', '', {}); } catch (x) { threw.push(x.name); }
        plain.initMessageEvent('m', true, false, 'd', 'https://o.test', 'id', null, [ch.port2]);
        Object.isFrozen(e.ports) && e.ports[0] === ch.port1 && e.ports === e.ports &&
          Object.isFrozen(plain.ports) && plain.type === 'm' && plain.bubbles && plain.data === 'd' &&
          plain.origin === 'https://o.test' && plain.lastEventId === 'id' &&
          plain.ports[0] === ch.port2 && threw.join() === 'TypeError,TypeError' &&
          document.createElement('object').contentDocument === null &&
          document.createElement('embed').getSVGDocument() === null
    "#,
    );
}

#[test]
fn editing_hints_autocapitalize_autocorrect_writing_suggestions() {
    check(
        "https://example.test/",
        r#"
        var form = document.createElement('form');
        form.setAttribute('autocapitalize', 'words');
        form.autocorrect = false;
        var input = document.createElement('input'), div = document.createElement('div');
        form.append(input, div);
        document.body.append(form);
        var pw = document.createElement('input'); pw.type = 'password';
        var outer = document.createElement('div'); outer.writingSuggestions = 'false';
        var inner = document.createElement('span'); outer.append(inner);
        var bad = document.createElement('span'); bad.setAttribute('writingsuggestions', 'bogus');
        outer.append(bad);
        input.autocapitalize === 'words' && div.autocapitalize === '' && input.autocorrect === false &&
          div.autocorrect === true && pw.autocorrect === false && form.getAttribute('autocorrect') === 'off' &&
          inner.writingSuggestions === 'false' && bad.writingSuggestions === 'true' &&
          (div.autocapitalize = 'foo', div.autocapitalize === 'sentences')
    "#,
    );
}

#[test]
fn close_watchers_request_close_and_abort_signals() {
    check(
        "https://example.test/",
        r#"
        var events = [];
        var w = new CloseWatcher();
        w.oncancel = e => { events.push('cancel:' + e.cancelable); e.preventDefault(); };
        w.onclose = () => events.push('close');
        w.requestClose();
        w.oncancel = e => events.push('cancel2:' + e.cancelable);
        w.requestClose();
        w.requestClose();
        var ac = new AbortController();
        var w2 = new CloseWatcher({ signal: ac.signal });
        w2.onclose = () => events.push('w2 close');
        ac.abort();
        w2.close();
        var w3 = new CloseWatcher();
        w3.onclose = () => events.push('w3 close');
        w3.destroy();
        w3.close();
        var threw = false;
        try { new CloseWatcher({ signal: {} }); } catch (e) { threw = e instanceof TypeError; }
        events.join() === 'cancel:true,cancel2:true,close' && threw && w instanceof EventTarget
    "#,
    );
}

#[test]
fn document_location_is_unforgeable_and_window_prototypes_are_immutable() {
    check(
        "https://example.test/",
        r#"
        var d = Object.getOwnPropertyDescriptor(document, 'location');
        var other = document.implementation.createHTMLDocument('');
        var threw = [];
        try { Object.setPrototypeOf(Window.prototype, {}); } catch (e) { threw.push(e.name); }
        try { other.location = 'https://example.test/x'; } catch (e) { threw.push(e.name); }
        d && !d.configurable && typeof d.get === 'function' && document.location === location &&
          !('location' in Document.prototype) && other.location === null &&
          Reflect.setPrototypeOf(EventTarget.prototype, {}) === false &&
          threw.join() === 'TypeError,TypeError'
    "#,
    );
}

#[test]
fn match_media_lists() {
    check(
        "https://example.test/",
        r#"
        var wide = matchMedia('(min-width: 500px)'), bad = matchMedia('(bogus)'), all = matchMedia('');
        var calls = 0;
        var f = () => calls++;
        wide.addListener(f);
        wide.addListener(f);
        wide.dispatchEvent(new MediaQueryListEvent('change', { media: wide.media, matches: true }));
        wide.removeListener(f);
        wide.dispatchEvent(new Event('change'));
        wide instanceof MediaQueryList && wide instanceof EventTarget && wide.matches &&
          wide.media === '(min-width: 500px)' && !bad.matches &&
          all.media === '' && all.matches && calls === 1 && !matchMedia('print').matches &&
          matchMedia('(prefers-color-scheme: light)').matches
    "#,
    );
}

#[test]
fn wheel_events() {
    check(
        "https://example.test/",
        r#"
        var e = new WheelEvent('wheel', { deltaY: 3.5, deltaMode: WheelEvent.DOM_DELTA_LINE, clientX: 4 });
        var threw = false;
        try { new WheelEvent('wheel', { deltaX: NaN }); } catch (x) { threw = x instanceof TypeError; }
        e instanceof MouseEvent && e.deltaY === 3.5 && e.deltaX === 0 && e.deltaMode === 1 &&
          e.clientX === 4 && WheelEvent.DOM_DELTA_PAGE === 2 && threw
    "#,
    );
}
