//! The longhand properties that shorthand properties set (CSS Cascade §2.1).

/// The longhands of shorthand `name`, or none if it isn't one (or `all`).
pub fn longhands(name: &str) -> &'static [&'static str] {
    macro_rules! table {
        ($($($short:literal)|+ => $($long:literal)+;)*) => {
            match name {
                $($($short)|+ => &[$($long),+],)*
                _ => &[],
            }
        };
    }
    table! {
        "animation" => "animation-name" "animation-duration" "animation-timing-function" "animation-delay"
            "animation-iteration-count" "animation-direction" "animation-fill-mode" "animation-play-state";
        "background" => "background-color" "background-image" "background-repeat" "background-attachment"
            "background-position-x" "background-position-y" "background-size" "background-origin"
            "background-clip";
        "background-position" => "background-position-x" "background-position-y";
        "border" => "border-top-width" "border-right-width" "border-bottom-width" "border-left-width"
            "border-top-style" "border-right-style" "border-bottom-style" "border-left-style"
            "border-top-color" "border-right-color" "border-bottom-color" "border-left-color";
        "border-width" => "border-top-width" "border-right-width" "border-bottom-width" "border-left-width";
        "border-style" => "border-top-style" "border-right-style" "border-bottom-style" "border-left-style";
        "border-color" => "border-top-color" "border-right-color" "border-bottom-color" "border-left-color";
        "border-top" | "border-block-start" => "border-top-width" "border-top-style" "border-top-color";
        "border-right" | "border-inline-end" => "border-right-width" "border-right-style" "border-right-color";
        "border-bottom" | "border-block-end" =>
            "border-bottom-width" "border-bottom-style" "border-bottom-color";
        "border-left" | "border-inline-start" => "border-left-width" "border-left-style" "border-left-color";
        "border-block" => "border-top-width" "border-top-style" "border-top-color"
            "border-bottom-width" "border-bottom-style" "border-bottom-color";
        "border-inline" => "border-left-width" "border-left-style" "border-left-color"
            "border-right-width" "border-right-style" "border-right-color";
        "border-radius" => "border-top-left-radius" "border-top-right-radius"
            "border-bottom-right-radius" "border-bottom-left-radius";
        "border-image" => "border-image-source" "border-image-slice" "border-image-width"
            "border-image-outset" "border-image-repeat";
        "columns" => "column-width" "column-count";
        "flex" => "flex-grow" "flex-shrink" "flex-basis";
        "flex-flow" => "flex-direction" "flex-wrap";
        "font" => "font-style" "font-variant" "font-weight" "font-stretch" "font-size" "line-height"
            "font-family";
        "gap" => "row-gap" "column-gap";
        "grid" => "grid-template-rows" "grid-template-columns" "grid-template-areas" "grid-auto-rows"
            "grid-auto-columns" "grid-auto-flow";
        "grid-area" => "grid-row-start" "grid-column-start" "grid-row-end" "grid-column-end";
        "grid-column" => "grid-column-start" "grid-column-end";
        "grid-row" => "grid-row-start" "grid-row-end";
        "grid-template" => "grid-template-rows" "grid-template-columns" "grid-template-areas";
        "inset" => "top" "right" "bottom" "left";
        "inset-block" => "top" "bottom";
        "inset-inline" => "left" "right";
        "list-style" => "list-style-position" "list-style-image" "list-style-type";
        "margin" => "margin-top" "margin-right" "margin-bottom" "margin-left";
        "margin-block" => "margin-top" "margin-bottom";
        "margin-inline" => "margin-left" "margin-right";
        "outline" => "outline-color" "outline-style" "outline-width";
        "overflow" => "overflow-x" "overflow-y";
        "padding" => "padding-top" "padding-right" "padding-bottom" "padding-left";
        "padding-block" => "padding-top" "padding-bottom";
        "padding-inline" => "padding-left" "padding-right";
        "place-content" => "align-content" "justify-content";
        "place-items" => "align-items" "justify-items";
        "place-self" => "align-self" "justify-self";
        "text-decoration" => "text-decoration-line" "text-decoration-style" "text-decoration-color";
        "transition" => "transition-property" "transition-duration" "transition-timing-function"
            "transition-delay" "transition-behavior";
    }
}

/// The physical longhand that flow-relative longhand `name` sets in horizontal left-to-right
/// text (CSS Logical Properties), the only writing mode there is so far; other names are
/// themselves.
pub fn physical(name: &str) -> &str {
    match name {
        "margin-block-start" => "margin-top",
        "margin-block-end" => "margin-bottom",
        "margin-inline-start" => "margin-left",
        "margin-inline-end" => "margin-right",
        "padding-block-start" => "padding-top",
        "padding-block-end" => "padding-bottom",
        "padding-inline-start" => "padding-left",
        "padding-inline-end" => "padding-right",
        "inline-size" => "width",
        "block-size" => "height",
        "max-inline-size" => "max-width",
        "max-block-size" => "max-height",
        "min-inline-size" => "min-width",
        "min-block-size" => "min-height",
        "inset-inline-start" => "left",
        "inset-inline-end" => "right",
        "inset-block-start" => "top",
        "inset-block-end" => "bottom",
        _ => name,
    }
}
