//! What `animation-*` and `transition-*` declarations do to styles. What they start is
//! scripting's matter (`bb-webapi`'s `animation::css`).

use std::rc::Rc;

pub use bb_css::motion::{at, composition, Animations, Composite, TransitionProperty, Transitions};
use bb_css::Cv;

use crate::ComputedStyle;

/// Change a field that is None while it is initial.
fn change<T: Default + Clone + PartialEq, R>(field: &mut Option<Rc<T>>, f: impl FnOnce(&mut T) -> R) -> R {
    let mut v = field.as_deref().cloned().unwrap_or_default();
    let r = f(&mut v);
    *field = (v != T::default()).then(|| Rc::new(v));
    r
}

/// Apply declaration `name: v`, with a name from [`bb_css::motion::property`].
pub(crate) fn apply(s: &mut ComputedStyle, name: &str, v: &[Cv]) -> Option<()> {
    if name.starts_with("transition") {
        change(&mut s.transition, |t| t.set(name, v))
    } else {
        change(&mut s.animation, |a| a.set(name, v))
    }
}

/// Copy what property `name` (from [`bb_css::motion::property`]) sets from `src`.
pub(crate) fn copy(name: &str, dst: &mut ComputedStyle, src: &ComputedStyle) {
    if name.starts_with("transition") {
        change(&mut dst.transition, |t| {
            t.copy(name, &src.transition.as_deref().cloned().unwrap_or_default())
        });
    } else {
        change(&mut dst.animation, |a| a.copy(name, &src.animation.as_deref().cloned().unwrap_or_default()));
    }
}

/// The computed values of all these properties, the shorthands' too.
pub(crate) fn css_values(s: &ComputedStyle, put: &mut dyn FnMut(&str, String)) {
    s.animation.as_deref().unwrap_or(&Animations::default()).values(false, &mut |n, v| put(n, v));
    s.transition.as_deref().unwrap_or(&Transitions::default()).values(&mut |n, v| put(n, v));
}

#[cfg(test)]
mod tests {
    use bb_css::motion::property;

    use super::*;

    fn value(declarations: &str, name: &str) -> String {
        let mut s = ComputedStyle::initial();
        for d in bb_css::parse_declaration_list(declarations) {
            let _ = apply(&mut s, property(&d.name).unwrap_or(""), &d.value);
        }
        let mut out = String::new();
        css_values(&s, &mut |n, v| {
            if n == name {
                out = v;
            }
        });
        out
    }

    #[test]
    fn animation_shorthand() {
        let all = "animation: anim paused both reverse, 4 1s -3s cubic-bezier(0, -2, 1, 3)";
        assert_eq!(value(all, "animation"), "reverse both paused anim, 1s cubic-bezier(0, -2, 1, 3) -3s 4");
        assert_eq!(value(all, "animation-name"), "anim, none");
        assert_eq!(value(all, "animation-delay"), "0s, -3s");
        for bad in ["1s 2s 3s", "-1s -2s", "1 2", "one two", "both backwards forwards x", "a,", ""] {
            assert_eq!(value(&format!("animation: 7s x; animation: {bad}"), "animation"), "7s x", "{bad}");
        }
        assert_eq!(value("animation: none none", "animation"), "none");
        assert_eq!(value("animation: \"none\" 1s", "animation"), "1s \"none\"");
        assert_eq!(value("-webkit-animation: x calc(2 * 500ms) infinite", "animation"), "1s infinite x");
        assert_eq!(value("animation: x; animation-delay: 1s, 2s", "animation"), "");
    }

    #[test]
    fn transition_shorthand() {
        let all = "transition: 1s -3s, cubic-bezier(0, -2, 1, 3) top allow-discrete";
        assert_eq!(value(all, "transition"), "1s -3s, top cubic-bezier(0, -2, 1, 3) allow-discrete");
        assert_eq!(value(all, "transition-duration"), "1s, 0s");
        assert_eq!(value("transition: none", "transition-property"), "none");
        for bad in ["none, top 1s", "top left", "initial 1s", "-1s -2s"] {
            assert_eq!(value(&format!("transition: 7s; transition: {bad}"), "transition"), "7s", "{bad}");
        }
        assert_eq!(value("transition-property: ALL, SRC", "transition-property"), "all, SRC");
    }
}
