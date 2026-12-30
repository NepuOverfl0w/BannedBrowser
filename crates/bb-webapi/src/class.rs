//! The interfaces (WebIDL §3.7): their inheritance, interface objects and prototypes.
//!
//! A platform object's `class` in bb-js is a [`C`]; `implements` follows the parent chain.

use bb_dom::{Document, Namespace, NodeData, NodeId};
use bb_js::vm::heap::{NativeCall, NativeFn, ObjRef, Prop};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};

use crate::host::Host;

macro_rules! parent {
    (None) => {
        None
    };
    ($p:ident) => {
        Some(C::$p)
    };
}

macro_rules! interfaces {
    ($($c:ident : $parent:tt;)*) => {
        /// Interfaces, parents before children.
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
        #[repr(u32)]
        pub enum C { $($c),* }
        pub const ALL: &[C] = &[$(C::$c),*];
        const PARENTS: &[Option<C>] = &[$(parent!($parent)),*];
        const NAMES: &[&str] = &[$(stringify!($c)),*];
    };
}

interfaces! {
    EventTarget: None;
    Node: EventTarget;
    Document: Node;
    HTMLDocument: Document;
    XMLDocument: Document;
    DocumentType: Node;
    DocumentFragment: Node;
    ShadowRoot: DocumentFragment;
    CharacterData: Node;
    Text: CharacterData;
    CDATASection: Text;
    Comment: CharacterData;
    ProcessingInstruction: CharacterData;
    Attr: Node;
    Element: Node;
    HTMLElement: Element;
    HTMLUnknownElement: HTMLElement;
    HTMLHtmlElement: HTMLElement;
    HTMLHeadElement: HTMLElement;
    HTMLTitleElement: HTMLElement;
    HTMLBaseElement: HTMLElement;
    HTMLLinkElement: HTMLElement;
    HTMLMetaElement: HTMLElement;
    HTMLStyleElement: HTMLElement;
    HTMLBodyElement: HTMLElement;
    HTMLHeadingElement: HTMLElement;
    HTMLParagraphElement: HTMLElement;
    HTMLHRElement: HTMLElement;
    HTMLPreElement: HTMLElement;
    HTMLQuoteElement: HTMLElement;
    HTMLOListElement: HTMLElement;
    HTMLUListElement: HTMLElement;
    HTMLMenuElement: HTMLElement;
    HTMLLIElement: HTMLElement;
    HTMLDListElement: HTMLElement;
    HTMLDivElement: HTMLElement;
    HTMLAnchorElement: HTMLElement;
    HTMLDataElement: HTMLElement;
    HTMLTimeElement: HTMLElement;
    HTMLSpanElement: HTMLElement;
    HTMLBRElement: HTMLElement;
    HTMLModElement: HTMLElement;
    HTMLPictureElement: HTMLElement;
    HTMLSourceElement: HTMLElement;
    HTMLImageElement: HTMLElement;
    HTMLIFrameElement: HTMLElement;
    HTMLEmbedElement: HTMLElement;
    HTMLObjectElement: HTMLElement;
    HTMLMediaElement: HTMLElement;
    HTMLVideoElement: HTMLMediaElement;
    HTMLAudioElement: HTMLMediaElement;
    HTMLTrackElement: HTMLElement;
    HTMLMapElement: HTMLElement;
    HTMLAreaElement: HTMLElement;
    HTMLTableElement: HTMLElement;
    HTMLTableCaptionElement: HTMLElement;
    HTMLTableColElement: HTMLElement;
    HTMLTableSectionElement: HTMLElement;
    HTMLTableRowElement: HTMLElement;
    HTMLTableCellElement: HTMLElement;
    HTMLFormElement: HTMLElement;
    HTMLLabelElement: HTMLElement;
    HTMLInputElement: HTMLElement;
    HTMLButtonElement: HTMLElement;
    HTMLSelectElement: HTMLElement;
    HTMLDataListElement: HTMLElement;
    HTMLOptGroupElement: HTMLElement;
    HTMLOptionElement: HTMLElement;
    HTMLTextAreaElement: HTMLElement;
    HTMLOutputElement: HTMLElement;
    HTMLProgressElement: HTMLElement;
    HTMLMeterElement: HTMLElement;
    HTMLFieldSetElement: HTMLElement;
    HTMLLegendElement: HTMLElement;
    HTMLDetailsElement: HTMLElement;
    HTMLDialogElement: HTMLElement;
    HTMLScriptElement: HTMLElement;
    HTMLTemplateElement: HTMLElement;
    HTMLSlotElement: HTMLElement;
    HTMLCanvasElement: HTMLElement;
    HTMLFrameSetElement: HTMLElement;
    HTMLFrameElement: HTMLElement;
    HTMLDirectoryElement: HTMLElement;
    HTMLFontElement: HTMLElement;
    HTMLMarqueeElement: HTMLElement;
    HTMLParamElement: HTMLElement;
    SVGElement: Element;
    MathMLElement: Element;
    SVGGraphicsElement: SVGElement;
    SVGAElement: SVGGraphicsElement;
    SVGAnimatedString: None;
    MathMLAnchorElement: MathMLElement;
    NodeList: None;
    HTMLCollection: None;
    HTMLOptionsCollection: HTMLCollection;
    HTMLFormControlsCollection: HTMLCollection;
    HTMLAllCollection: None;
    RadioNodeList: NodeList;
    DOMTokenList: None;
    NamedNodeMap: None;
    DOMStringMap: None;
    DOMImplementation: None;
    DOMException: None;
    QuotaExceededError: DOMException;
    Event: None;
    CustomEvent: Event;
    UIEvent: Event;
    MouseEvent: UIEvent;
    PointerEvent: MouseEvent;
    WheelEvent: MouseEvent;
    InputEvent: UIEvent;
    CompositionEvent: UIEvent;
    TextEvent: UIEvent;
    DragEvent: MouseEvent;
    StorageEvent: Event;
    DeviceOrientationEvent: Event;
    DeviceMotionEvent: Event;
    DeviceMotionEventAcceleration: None;
    DeviceMotionEventRotationRate: None;
    BeforeUnloadEvent: Event;
    KeyboardEvent: UIEvent;
    FocusEvent: UIEvent;
    ErrorEvent: Event;
    Window: EventTarget;
    CSSStyleDeclaration: None;
    Navigator: None;
    UserActivation: None;
    PluginArray: None;
    MimeTypeArray: None;
    Plugin: None;
    MimeType: None;
    External: None;
    BarProp: None;
    CloseWatcher: EventTarget;
    Navigation: EventTarget;
    NavigationHistoryEntry: EventTarget;
    NavigationTransition: None;
    NavigationActivation: None;
    NavigationDestination: None;
    NavigationPrecommitController: None;
    NavigateEvent: Event;
    NavigationCurrentEntryChangeEvent: Event;
    MediaQueryList: EventTarget;
    AnimationTimeline: None;
    DocumentTimeline: AnimationTimeline;
    Animation: EventTarget;
    CSSAnimation: Animation;
    CSSTransition: Animation;
    AnimationEffect: None;
    KeyframeEffect: AnimationEffect;
    MediaError: None;
    TimeRanges: None;
    AudioTrackList: EventTarget;
    VideoTrackList: EventTarget;
    AudioTrack: None;
    VideoTrack: None;
    TextTrackList: EventTarget;
    TextTrack: EventTarget;
    TextTrackCueList: None;
    TextTrackCue: EventTarget;
    VTTCue: TextTrackCue;
    VTTRegion: None;
    StyleSheet: None;
    CSSStyleSheet: StyleSheet;
    StyleSheetList: None;
    CSSRuleList: None;
    MediaList: None;
    CSSRule: None;
    CSSGroupingRule: CSSRule;
    CSSStyleRule: CSSGroupingRule;
    CSSNestedDeclarations: CSSRule;
    CSSConditionRule: CSSGroupingRule;
    CSSMediaRule: CSSConditionRule;
    CSSSupportsRule: CSSConditionRule;
    CSSContainerRule: CSSConditionRule;
    CSSImportRule: CSSRule;
    CSSFontFaceRule: CSSRule;
    CSSPageRule: CSSGroupingRule;
    CSSKeyframesRule: CSSRule;
    CSSKeyframeRule: CSSRule;
    CSSNamespaceRule: CSSRule;
    CSSLayerBlockRule: CSSGroupingRule;
    CSSLayerStatementRule: CSSRule;
    CSSScopeRule: CSSGroupingRule;
    CSSStartingStyleRule: CSSGroupingRule;
    CSSCounterStyleRule: CSSRule;
    CSSPropertyRule: CSSRule;
    CSSFontFeatureValuesRule: CSSRule;
    DOMRectReadOnly: None;
    DOMRect: DOMRectReadOnly;
    DOMRectList: None;
    DOMPointReadOnly: None;
    DOMPoint: DOMPointReadOnly;
    DOMQuad: None;
    DOMMatrixReadOnly: None;
    DOMMatrix: DOMMatrixReadOnly;
    URL: None;
    URLSearchParams: None;
    Headers: None;
    Request: None;
    Response: None;
    AbortController: None;
    AbortSignal: EventTarget;
    XMLHttpRequestEventTarget: EventTarget;
    XMLHttpRequest: XMLHttpRequestEventTarget;
    XMLHttpRequestUpload: XMLHttpRequestEventTarget;
    ProgressEvent: Event;
    TextEncoder: None;
    PromiseRejectionEvent: Event;
    SecurityPolicyViolationEvent: Event;
    CloseEvent: Event;
    WebSocket: EventTarget;
    EventSource: EventTarget;
    Performance: EventTarget;
    PerformanceEntry: None;
    PerformanceMark: PerformanceEntry;
    PerformanceMeasure: PerformanceEntry;
    PerformanceResourceTiming: PerformanceEntry;
    PerformanceNavigationTiming: PerformanceResourceTiming;
    PerformanceServerTiming: None;
    PerformancePaintTiming: PerformanceEntry;
    PerformanceEventTiming: PerformanceEntry;
    EventCounts: None;
    PerformanceTiming: None;
    PerformanceNavigation: None;
    PerformanceObserver: None;
    PerformanceObserverEntryList: None;
    ReportingObserver: None;
    IDBFactory: None;
    IDBRequest: EventTarget;
    IDBOpenDBRequest: IDBRequest;
    IDBDatabase: EventTarget;
    IDBTransaction: EventTarget;
    IDBObjectStore: None;
    IDBIndex: None;
    IDBCursor: None;
    IDBCursorWithValue: IDBCursor;
    IDBKeyRange: None;
    IDBRecord: None;
    IDBVersionChangeEvent: Event;
    URLPattern: None;
    TextDecoder: None;
    Storage: None;
    MutationObserver: None;
    MutationRecord: None;
    AbstractRange: None;
    StaticRange: AbstractRange;
    Range: AbstractRange;
    NodeIterator: None;
    TreeWalker: None;
    Selection: None;
    DOMParser: None;
    Sanitizer: None;
    TrustedHTML: None;
    TrustedScript: None;
    TrustedScriptURL: None;
    TrustedHTMLParserOptions: None;
    TrustedTypePolicy: None;
    TrustedTypePolicyFactory: None;
    XMLSerializer: None;
    Blob: None;
    File: Blob;
    FileList: None;
    DataTransfer: None;
    DataTransferItemList: None;
    DataTransferItem: None;
    FileReader: EventTarget;
    FileReaderSync: None;
    FormData: None;
    FormDataEvent: Event;
    SubmitEvent: Event;
    ToggleEvent: Event;
    CommandEvent: Event;
    PageTransitionEvent: Event;
    PopStateEvent: Event;
    HashChangeEvent: Event;
    TrackEvent: Event;
    AnimationEvent: Event;
    AnimationPlaybackEvent: Event;
    MediaQueryListEvent: Event;
    TransitionEvent: Event;
    History: None;
    Location: None;
    DOMStringList: None;
    Origin: None;
    CustomElementRegistry: None;
    ElementInternals: None;
    ValidityState: None;
    CustomStateSet: None;
    Crypto: None;
    MessageEvent: Event;
    Worker: EventTarget;
    WorkerGlobalScope: EventTarget;
    DedicatedWorkerGlobalScope: WorkerGlobalScope;
    SharedWorker: EventTarget;
    SharedWorkerGlobalScope: WorkerGlobalScope;
    ServiceWorkerGlobalScope: WorkerGlobalScope;
    ServiceWorker: EventTarget;
    ServiceWorkerRegistration: EventTarget;
    ServiceWorkerContainer: EventTarget;
    Client: None;
    WindowClient: Client;
    Clients: None;
    ExtendableEvent: Event;
    InstallEvent: ExtendableEvent;
    ExtendableMessageEvent: ExtendableEvent;
    FetchEvent: ExtendableEvent;
    CacheStorage: None;
    Cache: None;
    WorkerLocation: None;
    WorkerNavigator: None;
    MessageChannel: None;
    MessagePort: EventTarget;
    BroadcastChannel: EventTarget;
    CanvasRenderingContext2D: None;
    CanvasGradient: None;
    CanvasPattern: None;
    ImageData: None;
    TextMetrics: None;
    Path2D: None;
    ImageBitmap: None;
    OffscreenCanvas: EventTarget;
    OffscreenCanvasRenderingContext2D: None;
    ImageBitmapRenderingContext: None;
    FontFace: None;
    FontFaceSet: EventTarget;
    FontFaceSetLoadEvent: Event;
    NavigationPreloadManager: None;
}

pub fn name(c: C) -> &'static str {
    NAMES[c as usize]
}

pub fn parent(c: C) -> Option<C> {
    PARENTS[c as usize]
}

pub fn from_u32(c: u32) -> Option<C> {
    ALL.get(c as usize).copied()
}

/// Whether an object of class `c` implements interface `iface`.
pub fn implements(c: u32, iface: C) -> bool {
    let mut cur = from_u32(c);
    while let Some(x) = cur {
        if x == iface {
            return true;
        }
        cur = parent(x);
    }
    false
}

/// The interface of an HTML element (HTML §3.2.2 "element interface").
pub fn html_class(name: &str) -> C {
    match name {
        "html" => C::HTMLHtmlElement,
        "head" => C::HTMLHeadElement,
        "title" => C::HTMLTitleElement,
        "base" => C::HTMLBaseElement,
        "link" => C::HTMLLinkElement,
        "meta" => C::HTMLMetaElement,
        "style" => C::HTMLStyleElement,
        "body" => C::HTMLBodyElement,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => C::HTMLHeadingElement,
        "p" => C::HTMLParagraphElement,
        "hr" => C::HTMLHRElement,
        "pre" | "listing" | "xmp" => C::HTMLPreElement,
        "blockquote" | "q" => C::HTMLQuoteElement,
        "ol" => C::HTMLOListElement,
        "ul" => C::HTMLUListElement,
        "menu" => C::HTMLMenuElement,
        "li" => C::HTMLLIElement,
        "dl" => C::HTMLDListElement,
        "div" => C::HTMLDivElement,
        "a" => C::HTMLAnchorElement,
        "data" => C::HTMLDataElement,
        "time" => C::HTMLTimeElement,
        "span" => C::HTMLSpanElement,
        "br" => C::HTMLBRElement,
        "ins" | "del" => C::HTMLModElement,
        "picture" => C::HTMLPictureElement,
        "source" => C::HTMLSourceElement,
        "img" => C::HTMLImageElement,
        "iframe" => C::HTMLIFrameElement,
        "embed" => C::HTMLEmbedElement,
        "object" => C::HTMLObjectElement,
        "video" => C::HTMLVideoElement,
        "audio" => C::HTMLAudioElement,
        "track" => C::HTMLTrackElement,
        "map" => C::HTMLMapElement,
        "area" => C::HTMLAreaElement,
        "table" => C::HTMLTableElement,
        "caption" => C::HTMLTableCaptionElement,
        "colgroup" | "col" => C::HTMLTableColElement,
        "tbody" | "thead" | "tfoot" => C::HTMLTableSectionElement,
        "tr" => C::HTMLTableRowElement,
        "td" | "th" => C::HTMLTableCellElement,
        "form" => C::HTMLFormElement,
        "label" => C::HTMLLabelElement,
        "input" => C::HTMLInputElement,
        "button" => C::HTMLButtonElement,
        "select" => C::HTMLSelectElement,
        "datalist" => C::HTMLDataListElement,
        "optgroup" => C::HTMLOptGroupElement,
        "option" => C::HTMLOptionElement,
        "textarea" => C::HTMLTextAreaElement,
        "output" => C::HTMLOutputElement,
        "progress" => C::HTMLProgressElement,
        "meter" => C::HTMLMeterElement,
        "fieldset" => C::HTMLFieldSetElement,
        "legend" => C::HTMLLegendElement,
        "details" => C::HTMLDetailsElement,
        "dialog" => C::HTMLDialogElement,
        "script" => C::HTMLScriptElement,
        "template" => C::HTMLTemplateElement,
        "slot" => C::HTMLSlotElement,
        "canvas" => C::HTMLCanvasElement,
        "frameset" => C::HTMLFrameSetElement,
        "frame" => C::HTMLFrameElement,
        "dir" => C::HTMLDirectoryElement,
        "font" => C::HTMLFontElement,
        "marquee" => C::HTMLMarqueeElement,
        "param" => C::HTMLParamElement,
        // Elements of HTML's index whose interface is HTMLElement itself.
        "article" | "section" | "nav" | "aside" | "hgroup" | "header" | "footer" | "address" | "dt"
        | "dd" | "figure" | "figcaption" | "main" | "search" | "em" | "strong" | "small" | "s" | "cite"
        | "dfn" | "abbr" | "ruby" | "rt" | "rp" | "code" | "var" | "samp" | "kbd" | "sub" | "sup" | "i"
        | "b" | "u" | "mark" | "bdi" | "bdo" | "wbr" | "summary" | "noscript" | "acronym" | "basefont"
        | "big" | "center" | "nobr" | "noembed" | "noframes" | "plaintext" | "rb" | "rtc" | "strike"
        | "tt" => C::HTMLElement,
        n if is_valid_custom_element_name(n) => C::HTMLElement,
        _ => C::HTMLUnknownElement,
    }
}

/// HTML §4.13.2 valid custom element name (the parts that matter for the interface).
pub fn is_valid_custom_element_name(n: &str) -> bool {
    let mut cs = n.chars();
    matches!(cs.next(), Some('a'..='z'))
        && n.contains('-')
        && !n.chars().any(|c| c.is_ascii_uppercase())
        && !matches!(
            n,
            "annotation-xml"
                | "color-profile"
                | "font-face"
                | "font-face-src"
                | "font-face-uri"
                | "font-face-format"
                | "font-face-name"
                | "missing-glyph"
        )
}

/// The interface of a node.
pub fn node_class(doc: &Document, id: NodeId) -> C {
    match &doc.node(id).data {
        NodeData::Document => C::Document,
        NodeData::DocumentFragment if doc.is_shadow_root(id) => C::ShadowRoot,
        NodeData::DocumentFragment => C::DocumentFragment,
        NodeData::Doctype { .. } => C::DocumentType,
        NodeData::Element(e) => match e.ns {
            Namespace::Html => html_class(&e.name),
            Namespace::Svg if e.name == "a" => C::SVGAElement,
            Namespace::Svg => C::SVGElement,
            Namespace::MathMl if e.name == "a" => C::MathMLAnchorElement,
            Namespace::MathMl => C::MathMLElement,
            _ => C::Element,
        },
        NodeData::Text(_) if doc.is_cdata(id) => C::CDATASection,
        NodeData::Text(_) => C::Text,
        NodeData::Comment(_) => C::Comment,
        NodeData::ProcessingInstruction { .. } => C::ProcessingInstruction,
    }
}

fn illegal(vm: &mut Vm, _c: NativeCall) -> JsResult<Value> {
    vm.type_error("Illegal constructor")
}

/// Constructors of the interfaces that have one.
fn constructor(c: C) -> Option<(NativeFn, u32)> {
    Some(match c {
        C::EventTarget => (crate::events::event_target_ctor, 0),
        C::CSSStyleSheet => (crate::cssom::sheet_ctor, 0),
        C::VTTCue => (crate::text_track::vtt_cue_ctor, 3),
        C::VTTRegion => (crate::text_track::vtt_region_ctor, 0),
        C::Event => (crate::events::event_ctor, 1),
        C::CustomEvent => (crate::events::custom_event_ctor, 1),
        C::UIEvent | C::MouseEvent | C::KeyboardEvent | C::FocusEvent | C::ErrorEvent => {
            (crate::events::event_ctor, 1)
        }
        C::PointerEvent | C::InputEvent | C::WheelEvent => (crate::events::event_ctor, 1),
        C::CompositionEvent | C::DragEvent | C::StorageEvent => (crate::events::event_ctor, 1),
        C::DeviceOrientationEvent | C::DeviceMotionEvent => (crate::events::event_ctor, 1),
        C::Text => (crate::dom::text_ctor, 0),
        C::Comment => (crate::dom::comment_ctor, 0),
        C::DocumentFragment => (crate::dom::fragment_ctor, 0),
        C::Document => (crate::dom::document_ctor, 0),
        C::DOMException => (crate::exception::ctor, 0),
        C::QuotaExceededError => (crate::exception::quota_ctor, 0),
        C::DOMRect | C::DOMRectReadOnly => (crate::css::rect_ctor, 0),
        C::DOMPoint | C::DOMPointReadOnly => (crate::geometry::point_ctor, 0),
        C::DOMQuad => (crate::geometry::quad_ctor, 0),
        C::DOMMatrix | C::DOMMatrixReadOnly => (crate::geometry::matrix_ctor, 0),
        C::URL => (crate::url::url_ctor, 1),
        C::Headers => (crate::net::headers_ctor, 0),
        C::Request => (crate::net::request_ctor, 1),
        C::Response => (crate::net::response_ctor, 0),
        C::AbortController => (crate::net::abort_controller_ctor, 0),
        C::CloseWatcher => (crate::close_watcher::ctor, 0),
        C::DocumentTimeline => (crate::animation::timeline_ctor, 0),
        C::Animation => (crate::animation::animation_ctor, 0),
        C::KeyframeEffect => (crate::animation::effect_ctor, 1),
        C::XMLHttpRequest => (crate::net::xhr_ctor, 0),
        C::ProgressEvent => (crate::events::event_ctor, 1),
        C::TextEncoder => (crate::net::text_encoder_ctor, 0),
        C::URLPattern => (crate::urlpattern::ctor, 0),
        C::TextDecoder => (crate::net::text_decoder_ctor, 0),
        C::URLSearchParams => (crate::url::params_ctor, 0),
        C::MutationObserver => (crate::mutation::observer_ctor, 1),
        C::Range => (crate::range::range_ctor, 0),
        C::DOMParser => (crate::xml::dom_parser_ctor, 0),
        C::Sanitizer => (crate::sanitizer::sanitizer_ctor, 0),
        C::Blob => (crate::blob::blob_ctor, 0),
        C::File => (crate::blob::file_ctor, 2),
        C::DataTransfer => (crate::data_transfer::ctor, 0),
        C::FileReader => (crate::blob::file_reader_ctor, 0),
        C::FileReaderSync => (crate::blob::file_reader_sync_ctor, 0),
        C::FormData => (crate::blob::form_data_ctor, 0),
        C::FormDataEvent => (crate::events::event_ctor, 2),
        C::SubmitEvent => (crate::events::event_ctor, 1),
        C::ToggleEvent => (crate::events::event_ctor, 1),
        C::NavigateEvent | C::NavigationCurrentEntryChangeEvent => (crate::events::event_ctor, 2),
        C::CommandEvent => (crate::events::event_ctor, 1),
        C::PageTransitionEvent => (crate::events::event_ctor, 1),
        C::PopStateEvent
        | C::HashChangeEvent
        | C::AnimationEvent
        | C::AnimationPlaybackEvent
        | C::TransitionEvent
        | C::TrackEvent
        | C::MediaQueryListEvent => (crate::events::event_ctor, 1),
        C::MessageEvent => (crate::events::event_ctor, 1),
        C::Worker => (crate::worker::worker_ctor, 1),
        C::SharedWorker => (crate::shared_worker::shared_worker_ctor, 1),
        C::ExtendableEvent | C::InstallEvent | C::ExtendableMessageEvent => (crate::events::event_ctor, 1),
        C::PromiseRejectionEvent => (crate::events::event_ctor, 2),
        C::SecurityPolicyViolationEvent => (crate::events::event_ctor, 1),
        C::CloseEvent => (crate::events::event_ctor, 1),
        C::WebSocket => (crate::websocket::ctor, 1),
        C::EventSource => (crate::eventsource::ctor, 1),
        C::PerformanceMark => (crate::perf::mark_ctor, 1),
        C::PerformanceObserver => (crate::perf::observer_ctor, 1),
        C::ReportingObserver => (crate::reporting::observer_ctor, 1),
        C::Origin => (crate::origin::ctor, 0),
        C::IDBVersionChangeEvent => (crate::events::event_ctor, 1),
        // FetchEvent(type, eventInitDict): the dictionary is required.
        C::FetchEvent => (crate::events::event_ctor, 2),
        C::MessageChannel => (crate::port::message_channel_ctor, 0),
        C::BroadcastChannel => (crate::port::broadcast_channel_ctor, 1),
        C::ImageData => (crate::canvas::image_data_ctor, 2),
        C::Path2D => (crate::canvas::path2d_ctor, 0),
        C::OffscreenCanvas => (crate::offscreen::ctor, 2),
        C::FontFace => (crate::fonts::font_face_ctor, 2),
        C::FontFaceSetLoadEvent => (crate::events::event_ctor, 1),
        C::XMLSerializer => (crate::xml::xml_serializer_ctor, 0),
        C::StaticRange => (crate::range::static_range_ctor, 1),
        C::CustomElementRegistry => (crate::ce::registry_ctor, 0),
        // HTML element interfaces have [HTMLConstructor] (custom elements).
        c if c != C::HTMLUnknownElement && implements(c as u32, C::HTMLElement) => (crate::ce::html_ctor, 0),
        _ => return None,
    })
}

/// What a global object is (HTML §7.2, §10.2.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Window,
    DedicatedWorker,
    SharedWorker,
    ServiceWorker,
}

/// Interfaces exposed in a worker ([Exposed=DedicatedWorker], [Exposed=SharedWorker] and
/// wider).
fn exposed_in_worker(c: C, scope: Scope) -> bool {
    match c {
        C::DedicatedWorkerGlobalScope => return scope == Scope::DedicatedWorker,
        C::SharedWorkerGlobalScope => return scope == Scope::SharedWorker,
        // [Exposed=ServiceWorker] (Service Workers §4).
        C::ServiceWorkerGlobalScope
        | C::Client
        | C::WindowClient
        | C::Clients
        | C::ExtendableEvent
        | C::InstallEvent
        | C::ExtendableMessageEvent
        | C::FetchEvent => return scope == Scope::ServiceWorker,
        // [Exposed=(Window,Worker)] (§3.1, §3.2, §5.4, §5.5); the container is only on
        // windows here.
        C::ServiceWorker
        | C::ServiceWorkerRegistration
        | C::NavigationPreloadManager
        | C::Cache
        | C::CacheStorage => return true,
        // File API §6.2: [Exposed=(DedicatedWorker,SharedWorker)].
        C::FileReaderSync => return scope != Scope::ServiceWorker,
        _ => {}
    }
    matches!(
        c,
        C::EventTarget
            | C::Event
            | C::CustomEvent
            | C::ErrorEvent
            | C::MessageEvent
            | C::ProgressEvent
            | C::DOMException
            | C::QuotaExceededError
            | C::AbortController
            | C::AbortSignal
            | C::URL
            | C::URLSearchParams
            | C::Headers
            | C::Request
            | C::Response
            | C::XMLHttpRequestEventTarget
            | C::XMLHttpRequest
            | C::XMLHttpRequestUpload
            | C::TextEncoder
            | C::PromiseRejectionEvent
            | C::SecurityPolicyViolationEvent
            | C::CloseEvent
            | C::WebSocket
            | C::EventSource
            | C::Performance
            | C::PerformanceEntry
            | C::PerformanceMark
            | C::PerformanceMeasure
            | C::PerformanceResourceTiming
            | C::PerformanceServerTiming
            | C::PerformanceObserver
            | C::ReportingObserver
            | C::PerformanceObserverEntryList
            | C::IDBFactory
            | C::IDBRequest
            | C::IDBOpenDBRequest
            | C::IDBDatabase
            | C::IDBTransaction
            | C::IDBObjectStore
            | C::IDBIndex
            | C::IDBCursor
            | C::IDBCursorWithValue
            | C::IDBKeyRange
            | C::IDBRecord
            | C::IDBVersionChangeEvent
            | C::URLPattern
            | C::TextDecoder
            | C::Blob
            | C::File
            | C::FileList
            | C::FileReader
            | C::FileReaderSync
            | C::FormData
            | C::Crypto
            | C::TrustedHTML
            | C::TrustedScript
            | C::TrustedScriptURL
            | C::TrustedTypePolicy
            | C::TrustedTypePolicyFactory
            | C::Worker
            | C::WorkerGlobalScope
            | C::DedicatedWorkerGlobalScope
            | C::WorkerLocation
            | C::WorkerNavigator
            | C::DOMStringList
            | C::Origin
            | C::MessageChannel
            | C::MessagePort
            | C::BroadcastChannel
            | C::ImageData
            | C::Path2D
            | C::ImageBitmap
            | C::CanvasGradient
            | C::CanvasPattern
            | C::TextMetrics
            | C::OffscreenCanvas
            | C::OffscreenCanvasRenderingContext2D
            | C::ImageBitmapRenderingContext
            | C::FontFace
            | C::FontFaceSet
            | C::FontFaceSetLoadEvent
            | C::DOMRectReadOnly
            | C::DOMRect
            | C::DOMPointReadOnly
            | C::DOMPoint
            | C::DOMQuad
            | C::DOMMatrixReadOnly
            | C::DOMMatrix
    )
}

/// Interfaces exposed on a Window (all but the worker-only ones).
/// Interfaces exposed only in secure contexts (WebIDL [SecureContext]); the window's URL
/// stands for its context's.
fn secure_context_only(c: C) -> bool {
    // Device Orientation §4.1–4.3.
    matches!(
        c,
        C::DeviceOrientationEvent
            | C::DeviceMotionEvent
            | C::DeviceMotionEventAcceleration
            | C::DeviceMotionEventRotationRate
    )
}

fn exposed_in_window(c: C) -> bool {
    !matches!(
        c,
        C::WorkerGlobalScope
            | C::DedicatedWorkerGlobalScope
            | C::SharedWorkerGlobalScope
            | C::ServiceWorkerGlobalScope
            | C::Client
            | C::WindowClient
            | C::Clients
            | C::ExtendableEvent
            | C::InstallEvent
            | C::ExtendableMessageEvent
            | C::FetchEvent
            | C::WorkerLocation
            | C::WorkerNavigator
            | C::FileReaderSync
    )
}

/// Create every interface object and prototype (WebIDL §3.7.1–3.7.3) and expose them on
/// the global object, which becomes a Window.
pub fn install(vm: &mut Vm, h: &Host) {
    install_scope(vm, h, Scope::Window);
}

/// As [`install`], for a Window, a DedicatedWorkerGlobalScope or a SharedWorkerGlobalScope.
pub fn install_scope(vm: &mut Vm, h: &Host, scope: Scope) {
    let worker = scope != Scope::Window;
    let g = vm.realm.global;
    let mut protos: Vec<ObjRef> = Vec::with_capacity(ALL.len());
    let mut ctors: Vec<ObjRef> = Vec::with_capacity(ALL.len());
    for &c in ALL {
        let parent_proto = match parent(c) {
            Some(p) => protos[p as usize],
            None if c == C::DOMException => vm.realm.error_proto(bb_js::vm::ErrorKind::Error),
            None => vm.realm.object_proto,
        };
        let proto = vm.new_object_with_proto(Some(parent_proto));
        let (f, len) = constructor(c).unwrap_or((illegal, 0));
        let ctor = realm::native_with(vm, name(c), len, f, true, Vec::new());
        if let Some(p) = parent(c) {
            vm.heap.obj_mut(ctor).proto = Some(ctors[p as usize]);
        }
        vm.heap
            .obj_mut(ctor)
            .props
            .insert(PropKey::lit("prototype"), Prop::data(Value::Object(proto), false, false, false));
        vm.heap.obj_mut(proto).props.insert(PropKey::lit("constructor"), Prop::method(Value::Object(ctor)));
        realm::to_string_tag(vm, proto, name(c));
        let exposed = if worker { exposed_in_worker(c, scope) } else { exposed_in_window(c) }
            && (!secure_context_only(c) || crate::service_worker::secure_context(h));
        if exposed {
            realm::value(vm, g, name(c), Value::Object(ctor));
        }
        protos.push(proto);
        ctors.push(ctor);
    }
    *h.protos.borrow_mut() = protos.clone();
    *h.ctors.borrow_mut() = ctors.clone();
    for &c in ALL {
        let (p, k) = (protos[c as usize], ctors[c as usize]);
        // The Window's setup puts its members on the global object itself.
        if worker && c == C::Window {
            continue;
        }
        setup(vm, c, p, k, worker);
    }
    if scope == Scope::DedicatedWorker {
        vm.heap.obj_mut(g).proto = Some(protos[C::DedicatedWorkerGlobalScope as usize]);
        crate::worker::setup_worker_global(vm, g);
        return;
    }
    if scope == Scope::SharedWorker {
        vm.heap.obj_mut(g).proto = Some(protos[C::SharedWorkerGlobalScope as usize]);
        crate::worker::setup_shared_worker_global(vm, g);
        return;
    }
    if scope == Scope::ServiceWorker {
        vm.heap.obj_mut(g).proto = Some(protos[C::ServiceWorkerGlobalScope as usize]);
        crate::worker::setup_service_worker_global(vm, g);
        return;
    }
    crate::traversal::install_node_filter(vm);
    // WebIDL §3.7.3 [LegacyWindowAlias]: more names for interface objects, on Window only
    // (URL's webkitURL; Geometry §5–6's SVG names; WebKitCSSMatrix is set with DOMMatrix).
    for (alias, c) in [
        ("webkitURL", C::URL),
        ("SVGPoint", C::DOMPoint),
        ("SVGRect", C::DOMRect),
        ("SVGMatrix", C::DOMMatrix),
    ] {
        bb_js::vm::realm::value(vm, g, alias, Value::Object(ctors[c as usize]));
    }
    crate::window::install_window_properties(vm, h);
    // The global object is the Window (HTML §7.2); its prototype chain is Window's.
    vm.heap.obj_mut(g).proto = Some(protos[C::Window as usize]);
}

fn setup(vm: &mut Vm, c: C, proto: ObjRef, ctor: ObjRef, worker: bool) {
    match c {
        C::EventTarget => crate::events::setup_event_target(vm, proto),
        C::Node => crate::dom::setup_node(vm, proto, ctor),
        C::Document => {
            crate::dom::setup_document(vm, proto);
            crate::fonts::setup_document(vm, proto);
            crate::animation::setup_document(vm, proto);
            crate::animation::setup_document_or_shadow_root(vm, proto);
            crate::html_insert::setup_document_statics(vm, ctor);
            crate::idl::attr(vm, proto, "styleSheets", crate::cssom::style_sheets, None);
            crate::cssom::setup_adopted(vm, proto);
        }
        // HTML §4.12.1 `HTMLScriptElement.supports(type)`: the script types this engine runs.
        C::HTMLScriptElement => {
            crate::idl::op(vm, ctor, "supports", 1, |vm, c| {
                let ty = crate::host::rstr(vm, &c.arg(0))?;
                Ok(Value::Bool(matches!(ty.as_str(), "classic" | "module" | "importmap")))
            });
            crate::html::setup_element_interface(vm, c, proto);
        }
        C::DocumentType => crate::dom::setup_doctype(vm, proto),
        C::DocumentFragment => crate::dom::setup_fragment(vm, proto),
        C::CharacterData => {
            crate::dom::setup_chardata(vm, proto);
            crate::html_insert::setup_beside(vm, proto, C::CharacterData);
            crate::html_stream::setup_beside(vm, proto, C::CharacterData);
        }
        C::Text => {
            crate::dom::setup_text(vm, proto);
            crate::shadow::setup_text(vm, proto);
        }
        C::ShadowRoot => {
            crate::shadow::setup_shadow_root(vm, proto);
            crate::animation::setup_document_or_shadow_root(vm, proto);
            crate::idl::attr(vm, proto, "styleSheets", crate::cssom::style_sheets, None);
            crate::cssom::setup_adopted(vm, proto);
        }
        C::HTMLSlotElement => crate::shadow::setup_slot(vm, proto),
        C::ProcessingInstruction => crate::dom::setup_pi(vm, proto),
        C::Attr => crate::attr::setup_attr(vm, proto),
        C::Element => {
            crate::dom::setup_element(vm, proto);
            crate::shadow::setup_element(vm, proto);
            crate::animation::setup_animatable(vm, proto);
            crate::pointer::setup_element(vm, proto);
        }
        C::HTMLElement => {
            crate::html::setup_html_element(vm, proto);
            crate::internals::setup_html_element(vm, proto);
        }
        C::SVGGraphicsElement => {}
        C::SVGAElement => crate::svg::setup_a(vm, proto),
        C::SVGAnimatedString => crate::svg::setup_animated_string(vm, proto),
        C::MathMLAnchorElement => crate::svg::setup_math_a(vm, proto),
        C::SVGElement | C::MathMLElement => {
            crate::html::setup_html_or_svg_element(vm, proto);
            crate::focus::setup_element(vm, proto);
            crate::css::setup_inline_style(vm, proto);
            crate::events::setup_event_handlers(vm, proto);
        }
        C::NodeList => crate::collections::setup_node_list(vm, proto),
        C::HTMLCollection => crate::collections::setup_html_collection(vm, proto),
        C::HTMLOptionsCollection => crate::forms::setup_options_collection(vm, proto),
        C::HTMLFormControlsCollection => crate::collections::setup_form_controls_collection(vm, proto),
        C::RadioNodeList => crate::collections::setup_radio_node_list(vm, proto),
        C::HTMLAllCollection => crate::collections::setup_all_collection(vm, proto),
        C::DOMTokenList => crate::collections::setup_token_list(vm, proto),
        C::NamedNodeMap => crate::attr::setup_named_node_map(vm, proto),
        C::DOMImplementation => crate::dom::setup_implementation(vm, proto),
        C::DOMException => crate::exception::setup(vm, proto, ctor),
        C::QuotaExceededError => crate::exception::setup_quota(vm, proto),
        C::Event => crate::events::setup_event(vm, proto, ctor),
        C::CustomEvent => crate::events::setup_custom_event(vm, proto),
        C::UIEvent => crate::events::setup_ui_event(vm, proto),
        C::SubmitEvent => crate::events::setup_submit_event(vm, proto),
        C::ToggleEvent => crate::events::setup_toggle_event(vm, proto),
        C::CommandEvent => crate::events::setup_command_event(vm, proto),
        C::PageTransitionEvent => crate::events::setup_page_transition_event(vm, proto),
        C::PopStateEvent => crate::events::setup_simple_event(vm, proto, C::PopStateEvent),
        C::HashChangeEvent => crate::events::setup_simple_event(vm, proto, C::HashChangeEvent),
        C::AnimationEvent
        | C::AnimationPlaybackEvent
        | C::TransitionEvent
        | C::TrackEvent
        | C::MediaQueryListEvent => crate::events::setup_simple_event(vm, proto, c),
        C::MediaQueryList => crate::media_query::setup(vm, proto),
        C::AnimationTimeline => crate::animation::setup_timeline(vm, proto),
        C::Animation => crate::animation::setup_animation(vm, proto),
        C::CSSAnimation | C::CSSTransition => crate::animation::setup_css(vm, proto, c),
        C::AnimationEffect => crate::animation::setup_effect(vm, proto),
        C::KeyframeEffect => crate::animation::setup_keyframe_effect(vm, proto),
        C::HTMLMediaElement => {
            crate::media::setup_media_element(vm, proto, ctor);
            crate::text_track::setup_media(vm, proto);
            crate::html::setup_element_interface(vm, c, proto);
        }
        C::HTMLTrackElement => {
            crate::text_track::setup_track_element(vm, proto, ctor);
            crate::html::setup_element_interface(vm, c, proto);
        }
        C::TextTrackList => crate::text_track::setup_track_list(vm, proto),
        C::TextTrack => crate::text_track::setup_track(vm, proto),
        C::TextTrackCueList => crate::text_track::setup_cue_list(vm, proto),
        C::TextTrackCue => crate::text_track::setup_cue(vm, proto),
        C::VTTCue => crate::text_track::setup_vtt_cue(vm, proto),
        C::VTTRegion => crate::text_track::setup_vtt_region(vm, proto),
        C::MediaError => crate::media::setup_media_error(vm, proto, ctor),
        C::Navigator => crate::navigator::setup_navigator(vm, proto),
        C::UserActivation => crate::navigator::setup_user_activation(vm, proto),
        C::PluginArray | C::MimeTypeArray => crate::navigator::setup_empty_array(vm, proto, c),
        C::Plugin | C::MimeType => crate::navigator::setup_plugin(vm, proto, c),
        C::External => crate::navigator::setup_external(vm, proto),
        C::BarProp => crate::window::setup_bar_prop(vm, proto),
        C::CloseWatcher => crate::close_watcher::setup(vm, proto),
        C::Navigation => crate::navigation::setup(vm, proto),
        C::NavigationHistoryEntry => crate::navigation::setup_entry(vm, proto),
        C::NavigationTransition => crate::navigation::setup_transition(vm, proto),
        C::NavigationActivation => crate::navigation::setup_activation(vm, proto),
        C::NavigationDestination => crate::navigation::setup_destination(vm, proto),
        C::NavigationPrecommitController => crate::navigation::setup_controller(vm, proto),
        C::NavigateEvent => crate::navigation::setup_navigate_event(vm, proto),
        C::NavigationCurrentEntryChangeEvent => crate::events::setup_simple_event(vm, proto, c),
        C::TimeRanges => crate::media::setup_time_ranges(vm, proto),
        C::AudioTrackList => crate::media::setup_track_list(vm, proto, false),
        C::VideoTrackList => crate::media::setup_track_list(vm, proto, true),
        C::AudioTrack | C::VideoTrack => {}
        C::History => crate::history::setup(vm, proto),
        C::DOMStringList => crate::window::setup_string_list(vm, proto),
        C::Origin => crate::origin::setup(vm, proto, ctor),
        C::CustomElementRegistry => crate::ce::setup_registry(vm, proto),
        C::ElementInternals => crate::internals::setup_internals(vm, proto),
        C::ValidityState => crate::internals::setup_validity_state(vm, proto),
        C::CustomStateSet => crate::internals::setup_custom_state_set(vm, proto),
        C::MouseEvent => crate::events::setup_mouse_event(vm, proto),
        C::PointerEvent => crate::events::setup_pointer_event(vm, proto),
        C::WheelEvent => crate::events::setup_wheel_event(vm, proto, ctor),
        C::InputEvent => crate::events::setup_input_event(vm, proto),
        C::FocusEvent => crate::events::setup_focus_event(vm, proto),
        C::CompositionEvent | C::TextEvent | C::DragEvent | C::StorageEvent | C::BeforeUnloadEvent => {
            crate::events::setup_more_events(vm, proto, c)
        }
        C::DeviceOrientationEvent | C::DeviceMotionEvent => crate::events::setup_simple_event(vm, proto, c),
        C::DeviceMotionEventAcceleration | C::DeviceMotionEventRotationRate => {
            crate::events::setup_device_motion_values(vm, proto, c)
        }
        C::KeyboardEvent => crate::events::setup_keyboard_event(vm, proto, ctor),
        C::ErrorEvent => crate::events::setup_error_event(vm, proto),
        C::PromiseRejectionEvent => crate::events::setup_promise_rejection_event(vm, proto),
        C::SecurityPolicyViolationEvent => crate::events::setup_simple_event(vm, proto, c),
        C::CloseEvent => crate::websocket::setup_close_event(vm, proto),
        C::WebSocket => crate::websocket::setup(vm, proto, ctor),
        C::EventSource => crate::eventsource::setup(vm, proto, ctor),
        C::Performance => crate::perf::setup_performance(vm, proto),
        C::PerformanceEntry => crate::perf::setup_entry(vm, proto),
        C::PerformanceMark | C::PerformanceMeasure => crate::perf::setup_detail(vm, proto, c),
        C::PerformanceObserver => crate::perf::setup_observer(vm, proto, ctor),
        C::PerformanceResourceTiming => crate::perf::setup_resource_timing(vm, proto),
        C::PerformanceNavigationTiming => crate::perf::setup_navigation_timing(vm, proto),
        C::PerformanceServerTiming => crate::perf::setup_server_timing(vm, proto),
        C::PerformancePaintTiming => crate::perf::setup_paint_timing(vm, proto),
        C::PerformanceEventTiming => crate::event_timing::setup_event_timing(vm, proto),
        C::EventCounts => crate::event_timing::setup_event_counts(vm, proto),
        C::PerformanceTiming => crate::perf::setup_timing(vm, proto),
        C::PerformanceNavigation => crate::perf::setup_navigation(vm, proto, ctor),
        C::PerformanceObserverEntryList => crate::perf::setup_entry_list(vm, proto),
        C::ReportingObserver => crate::reporting::setup_observer(vm, proto),
        C::IDBFactory => crate::idb::setup_factory(vm, proto),
        C::IDBRequest => crate::idb::setup_request(vm, proto),
        C::IDBOpenDBRequest => crate::idb::setup_open_request(vm, proto),
        C::IDBDatabase => crate::idb::setup_database(vm, proto),
        C::IDBTransaction => crate::idb::setup_transaction(vm, proto),
        C::IDBObjectStore => crate::idb::setup_object_store(vm, proto),
        C::IDBIndex => crate::idb::setup_index(vm, proto),
        C::IDBCursor => crate::idb::setup_cursor(vm, proto),
        C::IDBCursorWithValue => crate::idb::setup_cursor_with_value(vm, proto),
        C::IDBKeyRange => crate::idb::setup_key_range(vm, proto, ctor),
        C::IDBRecord => crate::idb::setup_record(vm, proto),
        C::IDBVersionChangeEvent => crate::idb::setup_version_change_event(vm, proto),
        C::Window => {
            crate::window::setup_window(vm, proto);
            crate::selection::setup_window(vm, proto);
        }
        C::CSSStyleDeclaration => crate::css::setup_style_declaration(vm, proto),
        C::StyleSheet
        | C::CSSStyleSheet
        | C::StyleSheetList
        | C::CSSRuleList
        | C::MediaList
        | C::CSSRule
        | C::CSSStyleRule
        | C::CSSNestedDeclarations
        | C::CSSGroupingRule
        | C::CSSConditionRule
        | C::CSSMediaRule
        | C::CSSImportRule
        | C::CSSFontFaceRule
        | C::CSSNamespaceRule
        | C::CSSLayerBlockRule
        | C::CSSLayerStatementRule
        | C::CSSKeyframesRule
        | C::CSSKeyframeRule
        | C::CSSPageRule => crate::cssom::setup(vm, c, proto, ctor),
        C::DOMRectReadOnly => {
            crate::css::setup_rect_readonly(vm, proto);
            crate::geometry::setup_rect_statics(vm, ctor, c);
        }
        C::DOMRect => {
            crate::css::setup_rect(vm, proto);
            crate::geometry::setup_rect_statics(vm, ctor, c);
        }
        C::DOMPointReadOnly => crate::geometry::setup_point_readonly(vm, proto, ctor),
        C::DOMPoint => crate::geometry::setup_point(vm, proto, ctor),
        C::DOMQuad => crate::geometry::setup_quad(vm, proto, ctor),
        C::DOMMatrixReadOnly => crate::geometry::setup_matrix_readonly(vm, proto, ctor, worker),
        C::DOMMatrix => crate::geometry::setup_matrix(vm, proto, ctor, worker),
        C::DOMRectList => crate::css::setup_rect_list(vm, proto),
        C::URL => {
            crate::url::setup_url(vm, proto, ctor);
            crate::blob::setup_url_statics(vm, ctor);
        }
        C::URLSearchParams => crate::url::setup_params(vm, proto),
        C::Headers => crate::net::setup_headers(vm, proto),
        C::Request => crate::net::setup_request(vm, proto),
        C::Response => crate::net::setup_response(vm, proto, ctor),
        C::AbortController => crate::net::setup_abort_controller(vm, proto),
        C::AbortSignal => crate::net::setup_abort_signal(vm, proto, ctor),
        C::XMLHttpRequestEventTarget => crate::net::setup_xhr_target(vm, proto),
        C::XMLHttpRequest => crate::net::setup_xhr(vm, proto, ctor),
        C::ProgressEvent => crate::net::setup_progress_event(vm, proto),
        C::TextEncoder => crate::net::setup_text_encoder(vm, proto),
        C::URLPattern => crate::urlpattern::setup(vm, proto),
        C::TextDecoder => crate::net::setup_text_decoder(vm, proto),
        C::Storage => crate::storage::setup_storage(vm, proto),
        C::MutationObserver => crate::mutation::setup_observer(vm, proto),
        C::MutationRecord => crate::mutation::setup_record(vm, proto),
        C::AbstractRange => crate::range::setup_abstract_range(vm, proto),
        C::StaticRange => {}
        C::Range => crate::range::setup_range(vm, proto, ctor),
        C::NodeIterator => crate::traversal::setup_node_iterator(vm, proto),
        C::TreeWalker => crate::traversal::setup_tree_walker(vm, proto),
        C::Selection => crate::selection::setup_selection(vm, proto),
        C::DOMParser => crate::xml::setup_dom_parser(vm, proto),
        C::Sanitizer => crate::sanitizer::setup_sanitizer(vm, proto),
        C::TrustedHTML | C::TrustedScript | C::TrustedScriptURL => {
            crate::trusted_types::setup_string(vm, proto, c)
        }
        C::TrustedTypePolicy => crate::trusted_types::setup_policy(vm, proto, worker),
        C::TrustedTypePolicyFactory => crate::trusted_types::setup_factory(vm, proto),
        C::Blob => crate::blob::setup_blob(vm, proto),
        C::File => crate::blob::setup_file(vm, proto),
        C::FileList => crate::file_list::setup(vm, proto),
        C::DataTransfer => crate::data_transfer::setup(vm, proto),
        C::DataTransferItemList => crate::data_transfer::setup_list(vm, proto),
        C::DataTransferItem => crate::data_transfer::setup_item(vm, proto),
        C::FileReader => crate::blob::setup_file_reader(vm, proto, ctor),
        C::FileReaderSync => crate::blob::setup_file_reader_sync(vm, proto),
        C::FormData => crate::blob::setup_form_data(vm, proto),
        C::FormDataEvent => crate::blob::setup_form_data_event(vm, proto),
        C::Crypto => crate::blob::setup_crypto(vm, proto),
        C::MessageEvent => crate::worker::setup_message_event(vm, proto),
        C::Worker => crate::worker::setup_worker(vm, proto),
        C::SharedWorker => crate::shared_worker::setup_shared_worker(vm, proto),
        C::ServiceWorker => crate::service_worker::setup_service_worker(vm, proto),
        C::ServiceWorkerRegistration => crate::service_worker::setup_registration(vm, proto),
        C::NavigationPreloadManager => crate::service_worker::setup_navigation_preload(vm, proto),
        C::ServiceWorkerContainer => crate::service_worker::setup_container(vm, proto),
        C::Client => crate::service_worker::setup_client(vm, proto),
        C::WindowClient => crate::service_worker::setup_window_client(vm, proto),
        C::Clients => crate::service_worker::setup_clients(vm, proto),
        C::ExtendableEvent => crate::service_worker::setup_extendable_event(vm, proto),
        C::InstallEvent => crate::service_worker::setup_install_event(vm, proto),
        C::ExtendableMessageEvent => crate::service_worker::setup_extendable_message_event(vm, proto),
        C::FetchEvent => crate::service_worker::setup_fetch_event(vm, proto),
        C::CacheStorage => crate::cache::setup_cache_storage(vm, proto),
        C::Cache => crate::cache::setup_cache(vm, proto),
        C::MessageChannel => crate::port::setup_message_channel(vm, proto),
        C::MessagePort => crate::port::setup_message_port(vm, proto),
        C::BroadcastChannel => crate::port::setup_broadcast_channel(vm, proto),
        C::CanvasRenderingContext2D | C::OffscreenCanvasRenderingContext2D => {
            crate::canvas::setup_context(vm, proto)
        }
        C::OffscreenCanvas => crate::offscreen::setup_offscreen(vm, proto),
        C::ImageBitmapRenderingContext => crate::offscreen::setup_renderer(vm, proto),
        C::FontFace => crate::fonts::setup_font_face(vm, proto),
        C::FontFaceSet => crate::fonts::setup_font_face_set(vm, proto),
        C::FontFaceSetLoadEvent => crate::fonts::setup_load_event(vm, proto),
        C::CanvasGradient => crate::canvas::setup_gradient(vm, proto),
        C::CanvasPattern => crate::canvas::setup_pattern(vm, proto),
        C::ImageData => crate::canvas::setup_image_data(vm, proto),
        C::TextMetrics => crate::canvas::setup_text_metrics(vm, proto),
        C::Path2D => crate::canvas::setup_path2d(vm, proto),
        C::ImageBitmap => crate::canvas::setup_image_bitmap(vm, proto),
        C::WorkerGlobalScope | C::DedicatedWorkerGlobalScope | C::SharedWorkerGlobalScope => {}
        C::WorkerLocation => crate::worker::setup_location(vm, proto),
        C::WorkerNavigator => crate::navigator::setup_worker_navigator(vm, proto),
        C::XMLSerializer => crate::xml::setup_xml_serializer(vm, proto),
        _ => crate::html::setup_element_interface(vm, c, proto),
    }
}
