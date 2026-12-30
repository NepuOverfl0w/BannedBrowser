//! Cascade layers (CSS Cascade 5 §6.4).

use bb_css::parser::LayerName;
use rustc_hash::FxHashMap;

/// Where declarations in no layer come in the order of layers: after all of them (§6.4.3).
pub(crate) const UNLAYERED: u32 = u32::MAX - 1;
/// Where those attached to the element come, which are over all layers (§6.1 "Element-Attached Styles").
pub(crate) const ATTACHED: u32 = u32::MAX;

/// The layers that the sheets of one origin and tree declare. They are known by numbers, in the order
/// that they are declared in; 0 is what is in no layer.
pub(crate) struct Layers {
    /// The layers right in each.
    inner: Vec<Vec<u32>>,
    named: FxHashMap<(u32, String), u32>,
}

impl Default for Layers {
    fn default() -> Layers {
        Layers { inner: vec![Vec::new()], named: FxHashMap::default() }
    }
}

impl Layers {
    /// The layer that a rule in layer `at` means by `name`, declared if it isn't yet (§6.4.2). Without
    /// names it is a new one each time (§6.4.2.1).
    pub fn declare(&mut self, at: u32, name: &LayerName) -> u32 {
        if name.is_empty() {
            return self.add(at);
        }
        name.iter().fold(at, |at, name| {
            let key = (at, name.clone());
            if let Some(&known) = self.named.get(&key) {
                return known;
            }
            let new = self.add(at);
            self.named.insert(key, new);
            new
        })
    }

    fn add(&mut self, at: u32) -> u32 {
        let new = self.inner.len() as u32;
        self.inner.push(Vec::new());
        self.inner[at as usize].push(new);
        new
    }

    /// The place of each layer in the layer order (§6.4.3): in the order that they are declared in, with
    /// those in a layer before what is only in that.
    pub fn order(&self) -> Vec<u32> {
        let mut order = vec![UNLAYERED; self.inner.len()];
        let mut next = 0;
        // The layers around the one that it is at, with how many of those in them are done.
        let mut around = vec![(0u32, 0usize)];
        while let Some((layer, done)) = around.last_mut() {
            if let Some(&inner) = self.inner[*layer as usize].get(*done) {
                *done += 1;
                around.push((inner, 0));
                continue;
            }
            if *layer != 0 {
                order[*layer as usize] = next;
                next += 1;
            }
            around.pop();
        }
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_of_layers() {
        let mut l = Layers::default();
        let name = |s: &str| s.split('.').map(str::to_string).collect::<Vec<_>>();
        // The example in §6.4.3.
        let reset_type = l.declare(0, &name("reset.type"));
        let framework = l.declare(0, &name("framework"));
        let theme = l.declare(framework, &name("theme"));
        let reset = l.declare(0, &name("reset"));
        assert_eq!(l.declare(0, &name("framework.theme")), theme);
        let (a, b) = (l.declare(0, &Vec::new()), l.declare(0, &Vec::new()));
        let order = l.order();
        let of = [reset_type, reset, theme, framework, a, b, 0].map(|x| order[x as usize]);
        assert_eq!(of, [0, 1, 2, 3, 4, 5, UNLAYERED]);
        // Very many in each other.
        let deep = l.declare(0, &vec!["x".to_string(); 200_000]);
        assert_eq!(l.order()[deep as usize], 6);
    }
}
