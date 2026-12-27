//! Computed value types and the [`ComputedStyle`] struct.

use bb_css::calc::Calc;
use bb_css::Rgba;
use std::rc::Rc;

/// `<length-percentage>` with lengths already resolved to px.
#[derive(Debug, Clone, PartialEq)]
pub enum LP {
    Px(f32),
    Pct(f32),
    /// calc() with length leaves resolved to px numbers.
    Calc(Rc<Calc>),
}

impl LP {
    pub const ZERO: LP = LP::Px(0.0);

    /// Resolve against a percentage basis.
    pub fn resolve(&self, base: f32) -> f32 {
        match self {
            LP::Px(v) => *v,
            LP::Pct(p) => p / 100.0 * base,
            LP::Calc(c) => c.eval_px(&PxOnly, base),
        }
    }

    pub fn is_zero(&self) -> bool {
        matches!(self, LP::Px(v) if *v == 0.0)
    }

    /// The px and the percentage it is the sum of, if it is one.
    pub(crate) fn parts(&self) -> Option<(Option<f32>, Option<f32>)> {
        fn sum(a: Option<f32>, b: Option<f32>, sign: f32) -> Option<f32> {
            match (a, b) {
                (None, None) => None,
                _ => Some(a.unwrap_or(0.0) + sign * b.unwrap_or(0.0)),
            }
        }
        fn of(c: &Calc) -> Option<(Option<f32>, Option<f32>)> {
            Some(match c {
                Calc::Number(n) => (Some(*n), None),
                Calc::Length(l) => (Some(l.to_px_static(16.0)?), None),
                Calc::Percent(p) => (None, Some(*p)),
                Calc::Add(a, b) | Calc::Sub(a, b) => {
                    let sign = if matches!(c, Calc::Add(..)) { 1.0 } else { -1.0 };
                    let (a, b) = (of(a)?, of(b)?);
                    (sum(a.0, b.0, sign), sum(a.1, b.1, sign))
                }
                Calc::Mul(a, b) | Calc::Div(a, b) => {
                    let (a, b) = (of(a)?, of(b)?);
                    let (v, by) = match (a, b) {
                        (v, (Some(n), None)) if matches!(c, Calc::Mul(..)) => (v, n),
                        (v, (Some(n), None)) if n != 0.0 => (v, 1.0 / n),
                        ((Some(n), None), v) if matches!(c, Calc::Mul(..)) => (v, n),
                        _ => return None,
                    };
                    (v.0.map(|x| x * by), v.1.map(|x| x * by))
                }
                _ => return None,
            })
        }
        match self {
            LP::Px(v) => Some((Some(*v), None)),
            LP::Pct(p) => Some((None, Some(*p))),
            LP::Calc(c) => of(c),
        }
    }

    pub(crate) fn from_parts(px: Option<f32>, pct: Option<f32>) -> LP {
        match (px, pct) {
            (Some(px), Some(pct)) => {
                LP::Calc(Rc::new(Calc::Add(Box::new(Calc::Percent(pct)), Box::new(Calc::Number(px)))))
            }
            (None, Some(pct)) => LP::Pct(pct),
            (px, None) => LP::Px(px.unwrap_or(0.0)),
        }
    }

    pub fn has_percent(&self) -> bool {
        match self {
            LP::Pct(_) => true,
            LP::Calc(c) => c.has_percent(),
            LP::Px(_) => false,
        }
    }
}

pub(crate) struct PxOnly;
impl bb_css::calc::LengthResolver for PxOnly {
    fn length_px(&self, l: &bb_css::Length) -> f32 {
        l.to_px_static(16.0).unwrap_or(0.0)
    }
}

/// `<length-percentage> | auto`.
#[derive(Debug, Clone, PartialEq)]
pub enum LPA {
    LP(LP),
    Auto,
}

impl LPA {
    pub const ZERO: LPA = LPA::LP(LP::Px(0.0));
    pub fn is_auto(&self) -> bool {
        matches!(self, LPA::Auto)
    }
    pub fn resolve(&self, base: f32) -> Option<f32> {
        match self {
            LPA::LP(lp) => Some(lp.resolve(base)),
            LPA::Auto => None,
        }
    }
    pub fn has_percent(&self) -> bool {
        matches!(self, LPA::LP(lp) if lp.has_percent())
    }
}

/// `max-width` / `max-height`: `none` or a length-percentage.
pub type MaxSize = Option<LP>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Display {
    None,
    Contents,
    Inline,
    Block,
    InlineBlock,
    FlowRoot,
    ListItem,
    Table,
    InlineTable,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    TableColumn,
    TableColumnGroup,
    TableCaption,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
}

impl Display {
    pub fn is_inline_level(self) -> bool {
        matches!(
            self,
            Display::Inline
                | Display::InlineBlock
                | Display::InlineTable
                | Display::InlineFlex
                | Display::InlineGrid
        )
    }

    /// CSS 2 §9.7 blockification.
    pub fn blockify(self) -> Display {
        match self {
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineTable => Display::Table,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::TableCaption => Display::Block,
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    pub fn is_visible(self) -> bool {
        !matches!(self, BorderStyle::None | BorderStyle::Hidden)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizing {
    ContentBox,
    BorderBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Visible,
    Hidden,
    Collapse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontStyle {
    Normal,
    Italic,
    Oblique,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
    /// `-webkit-center` / `-moz-center` / HTML `align=center`: also centers block children.
    LegacyCenter,
    LegacyLeft,
    LegacyRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Pre,
    Nowrap,
    PreWrap,
    PreLine,
    BreakSpaces,
}

impl WhiteSpace {
    pub fn preserves_spaces(self) -> bool {
        matches!(self, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces)
    }
    pub fn preserves_newlines(self) -> bool {
        !matches!(self, WhiteSpace::Normal | WhiteSpace::Nowrap)
    }
    pub fn wraps(self) -> bool {
        !matches!(self, WhiteSpace::Pre | WhiteSpace::Nowrap)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VerticalAlign {
    Baseline,
    Sub,
    Super,
    TextTop,
    TextBottom,
    Middle,
    Top,
    Bottom,
    Length(LP),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextDecorationLine {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStyleType {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    LowerGreek,
    DisclosureOpen,
    DisclosureClosed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStylePosition {
    Outside,
    Inside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderCollapse {
    Separate,
    Collapse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableLayout {
    Auto,
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionSide {
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    Auto,
    Default,
    Pointer,
    Text,
    Move,
    NotAllowed,
    Wait,
    Help,
    Crosshair,
    Progress,
    Grab,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GradientStop {
    pub color: Rgba,
    pub pos: Option<LP>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Image {
    Url(String),
    /// Angle in degrees (CSS convention: 180deg = to bottom).
    LinearGradient {
        angle: f32,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    RadialGradient {
        stops: Vec<GradientStop>,
        repeating: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgRepeat {
    Repeat,
    NoRepeat,
    Space,
    Round,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BgSize {
    Auto(LPA, LPA),
    Cover,
    Contain,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BgLayer {
    pub image: Option<Image>,
    pub repeat_x: BgRepeat,
    pub repeat_y: BgRepeat,
    pub pos_x: LP,
    pub pos_y: LP,
    pub size: BgSize,
    pub fixed: bool,
}

impl Default for BgLayer {
    fn default() -> Self {
        BgLayer {
            image: None,
            repeat_x: BgRepeat::Repeat,
            repeat_y: BgRepeat::Repeat,
            pos_x: LP::Pct(0.0),
            pos_y: LP::Pct(0.0),
            size: BgSize::Auto(LPA::Auto, LPA::Auto),
            fixed: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
    pub inset: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ContentItem {
    Text(String),
    Attr(String),
    OpenQuote,
    CloseQuote,
    Counter(String, ListStyleType),
    Url(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexWrap {
    NoWrap,
    Wrap,
    WrapReverse,
}

/// justify-content / align-* keyword subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Auto,
    Normal,
    Stretch,
    Start,
    End,
    Center,
    Baseline,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

thread_local! {
    static NO_CSS: Rc<str> = Rc::from("");
}

/// All computed properties for one element (or pseudo-element).
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    // ---- inherited ----
    pub color: Rgba,
    pub font_family: Rc<Vec<String>>,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub small_caps: bool,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    pub text_indent: LP,
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub visibility: Visibility,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    pub list_style_image: Option<String>,
    pub border_collapse: BorderCollapse,
    pub border_spacing: (f32, f32),
    pub caption_side: CaptionSide,
    pub empty_cells_show: bool,
    pub cursor: Cursor,
    pub direction_rtl: bool,
    pub color_scheme_dark: bool,
    /// Whether `color-scheme` allows dark (used for light-dark()).
    pub color_scheme_allows_dark: bool,
    pub custom: Rc<Vec<(String, Rc<Vec<bb_css::Cv>>)>>,
    /// Inherited decorations from ancestors (CSS Text Decoration §3: propagated).
    pub quotes_depth: u8,

    // ---- not inherited ----
    pub display: Display,
    /// `display` without what animations do to it.
    pub unanimated_display: Display,
    /// Some of the declarations it comes from are important.
    pub has_important: bool,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub top: LPA,
    pub right: LPA,
    pub bottom: LPA,
    pub left: LPA,
    pub width: LPA,
    pub height: LPA,
    /// `width` (or `height`) is a content-based keyword (`fit-content`; `min-content` and
    /// `max-content` are taken for it), with `Auto` above: the box doesn't fill what it is given.
    pub fit_width: bool,
    pub fit_height: bool,
    pub min_width: LPA,
    pub min_height: LPA,
    pub max_width: MaxSize,
    pub max_height: MaxSize,
    pub margin: [LPA; 4],
    pub padding: [LP; 4],
    pub border_width: [f32; 4],
    pub border_style: [BorderStyle; 4],
    pub border_color: [Rgba; 4],
    /// Which of the border colors (bits 0 to 3) and the background color (bit 4) are
    /// `currentcolor`; the fields have what that is.
    pub current_colors: u8,
    pub border_radius: [LP; 4],
    pub box_sizing: BoxSizing,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub z_index: Option<i32>,
    pub opacity: f32,
    pub background_color: Rgba,
    pub background: Vec<BgLayer>,
    pub box_shadow: Vec<Shadow>,
    pub text_decoration_line: TextDecorationLine,
    pub text_decoration_color: Option<Rgba>,
    pub vertical_align: VerticalAlign,
    pub table_layout: TableLayout,
    pub content: Option<Vec<ContentItem>>,
    pub outline_width: f32,
    pub outline_style: BorderStyle,
    pub outline_color: Option<Rgba>,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LPA,
    pub justify_content: Align,
    pub align_items: Align,
    pub align_self: Align,
    pub align_content: Align,
    pub row_gap: LP,
    pub column_gap: LP,
    pub order: i32,
    pub object_fit: ObjectFit,
    pub counter_reset: Vec<(String, i32)>,
    pub counter_increment: Vec<(String, i32)>,
    /// `transform: translate(...)` subset (px, px).
    pub translate: (LP, LP),
    /// `transform` isn't `none`, whatever its functions are.
    pub transformed: bool,
    /// The functions as they were declared, or "" for an animated value.
    pub transform_css: Rc<str>,
    /// `animation-*`, if anything but initial.
    pub animation: Option<Rc<crate::motion::Animations>>,
    /// `transition-*`, if anything but initial.
    pub transition: Option<Rc<crate::motion::Transitions>>,
}

impl ComputedStyle {
    /// Initial values for every property (CSS "initial").
    pub fn initial() -> ComputedStyle {
        ComputedStyle {
            color: Rgba::BLACK,
            font_family: Rc::new(vec!["serif".to_string()]),
            font_size: 16.0,
            font_weight: 400,
            font_style: FontStyle::Normal,
            small_caps: false,
            line_height: LineHeight::Normal,
            text_align: TextAlign::Start,
            text_indent: LP::ZERO,
            text_transform: TextTransform::None,
            white_space: WhiteSpace::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            visibility: Visibility::Visible,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            list_style_image: None,
            border_collapse: BorderCollapse::Separate,
            border_spacing: (0.0, 0.0),
            caption_side: CaptionSide::Top,
            empty_cells_show: true,
            cursor: Cursor::Auto,
            direction_rtl: false,
            color_scheme_dark: false,
            color_scheme_allows_dark: false,
            custom: Rc::new(Vec::new()),
            quotes_depth: 0,
            display: Display::Inline,
            unanimated_display: Display::Inline,
            has_important: false,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            top: LPA::Auto,
            right: LPA::Auto,
            bottom: LPA::Auto,
            left: LPA::Auto,
            width: LPA::Auto,
            height: LPA::Auto,
            fit_width: false,
            fit_height: false,
            min_width: LPA::Auto,
            min_height: LPA::Auto,
            max_width: None,
            max_height: None,
            margin: [LPA::ZERO, LPA::ZERO, LPA::ZERO, LPA::ZERO],
            padding: [LP::ZERO, LP::ZERO, LP::ZERO, LP::ZERO],
            border_width: [3.0; 4],
            border_style: [BorderStyle::None; 4],
            border_color: [Rgba::BLACK; 4],
            current_colors: 0b1111,
            border_radius: [LP::ZERO, LP::ZERO, LP::ZERO, LP::ZERO],
            box_sizing: BoxSizing::ContentBox,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            z_index: None,
            opacity: 1.0,
            background_color: Rgba::TRANSPARENT,
            background: Vec::new(),
            box_shadow: Vec::new(),
            text_decoration_line: TextDecorationLine::default(),
            text_decoration_color: None,
            vertical_align: VerticalAlign::Baseline,
            table_layout: TableLayout::Auto,
            content: None,
            outline_width: 3.0,
            outline_style: BorderStyle::None,
            outline_color: None,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LPA::Auto,
            justify_content: Align::Normal,
            align_items: Align::Normal,
            align_self: Align::Auto,
            align_content: Align::Normal,
            row_gap: LP::ZERO,
            column_gap: LP::ZERO,
            order: 0,
            object_fit: ObjectFit::Fill,
            counter_reset: Vec::new(),
            counter_increment: Vec::new(),
            translate: (LP::ZERO, LP::ZERO),
            transformed: false,
            transform_css: NO_CSS.with(Rc::clone),
            animation: None,
            transition: None,
        }
    }

    /// A style that inherits inherited properties from `parent` and has
    /// initial values for the rest.
    pub fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
        let init = Self::initial();
        ComputedStyle {
            color: parent.color,
            font_family: parent.font_family.clone(),
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            small_caps: parent.small_caps,
            line_height: parent.line_height,
            text_align: parent.text_align,
            text_indent: parent.text_indent.clone(),
            text_transform: parent.text_transform,
            white_space: parent.white_space,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            visibility: parent.visibility,
            list_style_type: parent.list_style_type,
            list_style_position: parent.list_style_position,
            list_style_image: parent.list_style_image.clone(),
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            caption_side: parent.caption_side,
            empty_cells_show: parent.empty_cells_show,
            cursor: parent.cursor,
            direction_rtl: parent.direction_rtl,
            color_scheme_dark: parent.color_scheme_dark,
            color_scheme_allows_dark: parent.color_scheme_allows_dark,
            custom: parent.custom.clone(),
            quotes_depth: parent.quotes_depth,
            ..init
        }
    }

    pub fn is_positioned(&self) -> bool {
        self.position != Position::Static
    }

    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed) || self.float != Float::None
    }

    /// Used line height in px given the font's "normal" line height.
    pub fn line_height_px(&self, normal: f32) -> f32 {
        match self.line_height {
            LineHeight::Normal => normal,
            LineHeight::Number(n) => n * self.font_size,
            LineHeight::Px(px) => px,
        }
    }

    /// Whether the used border on side `i` (0=top,1=right,2=bottom,3=left) is drawn.
    pub fn border_px(&self, i: usize) -> f32 {
        if self.border_style[i].is_visible() {
            self.border_width[i]
        } else {
            0.0
        }
    }

    pub fn custom_property(&self, name: &str) -> Option<&Rc<Vec<bb_css::Cv>>> {
        self.custom.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v)
    }
}

// ---- serialization (CSSOM §9 getComputedStyle) ----

/// A keyword from an enum variant's name: `InlineBlock` → `inline-block`.
fn keyword<T: std::fmt::Debug>(v: &T) -> String {
    let d = format!("{v:?}");
    let name = d.split(['(', ' ', '{']).next().unwrap_or("");
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// (Interpolated values aren't as round as those in style sheets.)
fn rounded(v: f32) -> f32 {
    let r = (v * 1000.0).round() / 1000.0;
    // No negative zero.
    r + 0.0
}

fn px(v: f32) -> String {
    let r = rounded(v);
    if r == r.trunc() {
        format!("{}px", r as i64)
    } else {
        format!("{r}px")
    }
}

/// A `display` value as CSS.
pub fn display_value(d: Display) -> String {
    keyword(&d)
}

impl ComputedStyle {
    /// Whether the color property with bit `i` of `current_colors` is `currentcolor`.
    pub(crate) fn set_current(&mut self, i: usize, current: bool) {
        self.current_colors = self.current_colors & !(1 << i) | u8::from(current) << i;
    }

    /// Fill in the colors that are `currentcolor`.
    pub(crate) fn settle_colors(&mut self) {
        for (i, c) in self.border_color.iter_mut().chain([&mut self.background_color]).enumerate() {
            if self.current_colors & 1 << i != 0 {
                *c = self.color;
            }
        }
    }
}

/// The color properties that are `currentcolor` in `s`.
pub fn current_colors(s: &ComputedStyle) -> Vec<&'static str> {
    let names = [
        "border-top-color",
        "border-right-color",
        "border-bottom-color",
        "border-left-color",
        "background-color",
    ];
    let mut v: Vec<_> = (0..5).filter(|i| s.current_colors & 1 << i != 0).map(|i| names[i]).collect();
    v.extend(s.outline_color.is_none().then_some("outline-color"));
    v.extend(s.text_decoration_color.is_none().then_some("text-decoration-color"));
    v
}

/// CSSOM §6.7.2 serialization of a color: `rgb(r, g, b)` or `rgba(r, g, b, a)`.
pub fn css_color(c: Rgba) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        // Two decimals if they stand for the same 8-bit value, else three.
        let two = (c.a as f32 / 255.0 * 100.0).round() / 100.0;
        let same = (two * 255.0).round() == f32::from(c.a);
        let a = if same { two } else { (c.a as f32 / 255.0 * 1000.0).round() / 1000.0 };
        format!("rgba({}, {}, {}, {a})", c.r, c.g, c.b)
    }
}

pub(crate) fn lp(v: &LP) -> String {
    match v {
        LP::Px(p) => px(*p),
        LP::Pct(p) => format!("{}%", rounded(*p)),
        LP::Calc(_) => match v.parts() {
            Some((Some(p), Some(pct))) => {
                format!("calc({}% {} {})", rounded(pct), if p < 0.0 { "-" } else { "+" }, px(p.abs()))
            }
            Some((Some(p), None)) => px(p),
            Some((None, Some(pct))) => format!("{}%", rounded(pct)),
            // TODO(css-values-4 §10.13): min(), max() and clamp().
            _ => "calc()".to_string(),
        },
    }
}

fn lpa(v: &LPA) -> String {
    match v {
        LPA::LP(l) => lp(l),
        LPA::Auto => "auto".to_string(),
    }
}

/// `background-image`'s computed value: `none`, or each layer's image (`url("…")`, or a
/// gradient with its angle and stops), comma-separated.
fn background_image(layers: &[BgLayer]) -> String {
    if layers.iter().all(|l| l.image.is_none()) {
        return "none".to_string();
    }
    let stops = |stops: &[GradientStop]| {
        stops
            .iter()
            .map(|st| match &st.pos {
                Some(p) => format!("{} {}", css_color(st.color), lp(p)),
                None => css_color(st.color),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    layers
        .iter()
        .map(|l| match &l.image {
            None => "none".to_string(),
            Some(Image::Url(u)) => url(u),
            Some(Image::LinearGradient { angle, stops: st, repeating }) => {
                let f = if *repeating { "repeating-linear-gradient" } else { "linear-gradient" };
                format!("{f}({angle}deg, {})", stops(st))
            }
            Some(Image::RadialGradient { stops: st, repeating }) => {
                let f = if *repeating { "repeating-radial-gradient" } else { "radial-gradient" };
                format!("{f}({})", stops(st))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn url(u: &str) -> String {
    format!("url(\"{}\")", u.replace('\\', "\\\\").replace('"', "\\\""))
}

fn shadows(all: &[Shadow]) -> String {
    let one = |s: &Shadow| {
        let inset = if s.inset { " inset" } else { "" };
        format!("{} {} {} {} {}{inset}", css_color(s.color), px(s.x), px(s.y), px(s.blur), px(s.spread))
    };
    match all {
        [] => "none".to_string(),
        all => all.iter().map(one).collect::<Vec<_>>().join(", "),
    }
}

/// Resolved values (CSSOM §9 "resolved value") of the properties a computed style holds;
/// `used` is the element's content box size from layout, for width and height.
pub fn css_values(s: &ComputedStyle, used: Option<(f32, f32)>) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, val: String| v.push((k.to_string(), val));
    put("display", keyword(&s.display));
    put("position", keyword(&s.position));
    put("float", keyword(&s.float));
    put("clear", keyword(&s.clear));
    put("visibility", keyword(&s.visibility));
    put("color", css_color(s.color));
    put("background-color", css_color(s.background_color));
    put("background-image", background_image(&s.background));
    let none = [BgLayer::default()];
    let layers = if s.background.is_empty() { &none[..] } else { &s.background[..] };
    let mut layered = |name: &str, value: &dyn Fn(&BgLayer) -> String| {
        put(name, layers.iter().map(value).collect::<Vec<_>>().join(", "));
    };
    layered("background-position", &|l| format!("{} {}", lp(&l.pos_x), lp(&l.pos_y)));
    layered("background-position-x", &|l| lp(&l.pos_x));
    layered("background-position-y", &|l| lp(&l.pos_y));
    layered("background-size", &|l| match &l.size {
        BgSize::Cover => "cover".to_string(),
        BgSize::Contain => "contain".to_string(),
        BgSize::Auto(w, LPA::Auto) => lpa(w),
        BgSize::Auto(w, h) => format!("{} {}", lpa(w), lpa(h)),
    });
    layered("background-repeat", &|l| match (l.repeat_x, l.repeat_y) {
        (x, y) if x == y => keyword(&x),
        (BgRepeat::Repeat, BgRepeat::NoRepeat) => "repeat-x".to_string(),
        (BgRepeat::NoRepeat, BgRepeat::Repeat) => "repeat-y".to_string(),
        (x, y) => format!("{} {}", keyword(&x), keyword(&y)),
    });
    layered("background-attachment", &|l| if l.fixed { "fixed" } else { "scroll" }.to_string());
    put("opacity", format!("{}", (s.opacity * 1e6).round() / 1e6));
    put("z-index", s.z_index.map_or("auto".to_string(), |z| z.to_string()));
    put("font-family", s.font_family.join(", "));
    put("font-size", px(s.font_size));
    put("font-weight", s.font_weight.to_string());
    put("font-style", keyword(&s.font_style));
    put(
        "line-height",
        match s.line_height {
            LineHeight::Normal => "normal".to_string(),
            LineHeight::Number(n) => px(n * s.font_size),
            LineHeight::Px(p) => px(p),
        },
    );
    put("text-align", keyword(&s.text_align));
    put("text-transform", keyword(&s.text_transform));
    put("white-space", keyword(&s.white_space));
    put("letter-spacing", if s.letter_spacing == 0.0 { "normal".into() } else { px(s.letter_spacing) });
    put("word-spacing", px(s.word_spacing));
    put("text-indent", lp(&s.text_indent));
    let (w, h) = match used {
        Some((w, h)) => (px(w), px(h)),
        None => (lpa(&s.width), lpa(&s.height)),
    };
    put("width", w);
    put("height", h);
    put("min-width", lpa(&s.min_width));
    put("min-height", lpa(&s.min_height));
    put("max-width", s.max_width.as_ref().map_or("none".into(), lp));
    put("max-height", s.max_height.as_ref().map_or("none".into(), lp));
    for (i, side) in ["top", "right", "bottom", "left"].iter().enumerate() {
        put(&format!("margin-{side}"), lpa(&s.margin[i]));
        put(&format!("padding-{side}"), lp(&s.padding[i]));
        put(&format!("border-{side}-width"), px(s.border_width[i]));
        put(&format!("border-{side}-style"), keyword(&s.border_style[i]));
        put(&format!("border-{side}-color"), css_color(s.border_color[i]));
    }
    put("top", lpa(&s.top));
    put("right", lpa(&s.right));
    put("bottom", lpa(&s.bottom));
    put("left", lpa(&s.left));
    put("box-sizing", keyword(&s.box_sizing));
    put("overflow-x", keyword(&s.overflow_x));
    put("overflow-y", keyword(&s.overflow_y));
    put("overflow", keyword(&s.overflow_x));
    put("flex-direction", keyword(&s.flex_direction));
    put(
        "flex-wrap",
        match s.flex_wrap {
            FlexWrap::NoWrap => "nowrap".into(),
            w => keyword(&w),
        },
    );
    put("flex-grow", format!("{}", s.flex_grow));
    put("flex-shrink", format!("{}", s.flex_shrink));
    put("flex-basis", lpa(&s.flex_basis));
    put("justify-content", keyword(&s.justify_content));
    put("align-items", keyword(&s.align_items));
    put("align-self", keyword(&s.align_self));
    put("align-content", keyword(&s.align_content));
    put("order", s.order.to_string());
    put("cursor", keyword(&s.cursor));
    put("direction", if s.direction_rtl { "rtl".into() } else { "ltr".into() });
    put(
        "vertical-align",
        match &s.vertical_align {
            VerticalAlign::Length(l) => lp(l),
            k => keyword(k),
        },
    );
    put("list-style-type", keyword(&s.list_style_type));
    put("outline-style", keyword(&s.outline_style));
    put("outline-width", px(s.outline_width));
    put("outline-color", css_color(s.outline_color.unwrap_or(s.color)));
    for (i, corner) in ["top-left", "top-right", "bottom-right", "bottom-left"].iter().enumerate() {
        put(&format!("border-{corner}-radius"), lp(&s.border_radius[i]));
    }
    put("box-shadow", shadows(&s.box_shadow));
    let TextDecorationLine { underline, overline, line_through } = s.text_decoration_line;
    let lines: Vec<&str> = [(underline, "underline"), (overline, "overline"), (line_through, "line-through")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    put("text-decoration-line", if lines.is_empty() { "none".into() } else { lines.join(" ") });
    put("text-decoration-color", css_color(s.text_decoration_color.unwrap_or(s.color)));
    put("list-style-position", keyword(&s.list_style_position));
    put("list-style-image", s.list_style_image.as_deref().map_or("none".into(), url));
    put("object-fit", keyword(&s.object_fit));
    put("table-layout", keyword(&s.table_layout));
    put("border-collapse", keyword(&s.border_collapse));
    put("caption-side", keyword(&s.caption_side));
    put("empty-cells", if s.empty_cells_show { "show".into() } else { "hide".into() });
    let (x, y) = s.border_spacing;
    put("border-spacing", if x == y { px(x) } else { format!("{} {}", px(x), px(y)) });
    crate::motion::css_values(s, &mut put);
    for (name, value) in s.custom.iter() {
        put(name, bb_css::parser::serialize_cvs(value));
    }
    v
}
