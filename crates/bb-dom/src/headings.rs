//! Heading levels (HTML §4.3.11.1): what `:heading()` matches.

use crate::{Document, NodeData, NodeId};

impl Document {
    /// HTML §4.3.11.1 "get an element's computed heading level": an h1–h6 element's level
    /// plus its computed heading offset, at most 9; None for any other element.
    pub fn heading_level(&self, el: NodeId) -> Option<u32> {
        let e = self.element(el).filter(|e| e.ns == crate::Namespace::Html)?;
        let level = match e.name.as_str() {
            "h1" => 1,
            "h2" => 2,
            "h3" => 3,
            "h4" => 4,
            "h5" => 5,
            "h6" => 6,
            _ => return None,
        };
        Some((level + self.heading_offset(el)).min(9))
    }

    /// HTML §4.3.11.1 "get an element's computed heading offset": the sum of the headingoffset
    /// values of its inclusive ancestors (crossing from a shadow root to its host), up to and
    /// including the first one with headingreset.
    fn heading_offset(&self, el: NodeId) -> u32 {
        let mut offset: u32 = 0;
        let mut cur = Some(el);
        while let Some(x) = cur {
            let html = self.element(x).is_some_and(|e| e.ns == crate::Namespace::Html);
            if html {
                if let Some(v) =
                    self.attr(x, "headingoffset").and_then(crate::select::parse_non_negative_integer)
                {
                    offset = offset.saturating_add(u32::try_from(v).unwrap_or(u32::MAX));
                }
                if self.attr(x, "headingreset").is_some() {
                    return offset;
                }
            }
            cur = match self.parent(x) {
                Some(p) if matches!(self.node(p).data, NodeData::Element(_)) => Some(p),
                Some(p) => self.shadow_host(p),
                None => None,
            };
        }
        offset
    }
}
