//! The properties whose declarations are parsed and serialized as CSSOM §6.7 says ("serialize a CSS
//! value"): those of animations and transitions, and those that transform boxes. Others are kept as
//! they were written.

use crate::{motion, transform, Cv, Token};

/// Property `name` without its legacy prefix, if it is one of these.
pub fn property(name: &str) -> Option<&str> {
    motion::property(name).or_else(|| transform::property(name))
}

/// What the declaration `name: v` sets, each with its specified value; None if it is invalid. `name`
/// comes from [`property`].
pub fn specified(name: &str, v: &[Cv]) -> Option<Vec<(&'static str, String)>> {
    let Some(name) = transform::property(name) else { return motion::specified(name, v) };
    let mut items = v.iter().filter(|c| !c.is_ws());
    let wide = match (items.next(), items.next()) {
        (Some(Cv::Token(Token::Ident(w))), None) => motion::WIDE.iter().find(|k| w.eq_ignore_ascii_case(k)),
        _ => None,
    };
    let value = wide.map(|w| w.to_string()).or_else(|| transform::specified(name, v))?;
    Some(vec![(name, value)])
}
