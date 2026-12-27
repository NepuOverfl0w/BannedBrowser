//! What animations do to elements now: each animated element's and pseudo-element's "effect
//! stack" (Web Animations §5.4), for the cascade. The scripting side fills it in (it knows the
//! animations and their timing); style computation interpolates the values.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use bb_css::easing::Easing;
use bb_css::Declaration;

pub use bb_css::motion::Composite;

use crate::{Document, NodeId};

/// A keyframe with its longhands' values.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    /// The computed keyframe offset, from 0 to 1.
    pub offset: f64,
    pub easing: Easing,
    pub composite: Composite,
    /// Each property (a longhand or custom property) with the declaration that sets it, which
    /// may be a shorthand's.
    pub values: Vec<(String, Rc<Declaration>)>,
    /// The properties that keep the value under the effect at this keyframe.
    pub neutral: Vec<String>,
}

/// A keyframe effect that is in effect.
#[derive(Debug, Clone)]
pub struct ActiveEffect {
    /// In order of their offsets.
    pub keyframes: Rc<Vec<Keyframe>>,
    /// The transformed progress.
    pub progress: f64,
    /// Easing functions' "before flag" (CSS Easing §2.3): a step at the progress isn't taken yet.
    pub before: bool,
    /// How often the values build upon the last keyframe's: the current iteration for the
    /// iteration composite operation "accumulate", else 0.
    pub accumulations: f64,
    /// It is a transition, which goes above important declarations.
    pub transition: bool,
}

impl PartialEq for ActiveEffect {
    fn eq(&self, other: &ActiveEffect) -> bool {
        Rc::ptr_eq(&self.keyframes, &other.keyframes)
            && self.progress == other.progress
            && self.before == other.before
            && self.accumulations == other.accumulations
            && self.transition == other.transition
    }
}

/// An element, or its pseudo-element of that name (without colons).
pub type AnimationTarget = (NodeId, Option<String>);

#[derive(Debug, Clone, Default)]
pub(crate) struct AnimationState {
    stacks: HashMap<NodeId, Vec<(Option<String>, Vec<ActiveEffect>)>>,
    /// How often stacks changed, and how often where they animate `display`.
    changes: u64,
    display_changes: u64,
    /// What was detached since [`Document::take_removed`] was last called, if ever.
    removed: Option<Vec<NodeId>>,
}

impl AnimationState {
    pub(crate) fn detached(&mut self, id: NodeId) {
        if let Some(r) = &mut self.removed {
            r.push(id);
        }
    }
}

impl Document {
    /// The effect stack of element `id`, or its pseudo-element `pseudo`: lowest first.
    pub fn effect_stack(&self, id: NodeId, pseudo: Option<&str>) -> &[ActiveEffect] {
        if self.animations.stacks.is_empty() {
            return &[];
        }
        let of = self.animations.stacks.get(&id).into_iter().flatten();
        of.into_iter().find(|(p, _)| p.as_deref() == pseudo).map_or(&[], |(_, s)| s)
    }

    /// [`Document::generation`], but without the changes of effect stacks that don't animate
    /// `display`: another one means that styles can differ in more than what animations set.
    pub fn own_generation(&self) -> u64 {
        self.generation - (self.animations.changes - self.animations.display_changes)
    }

    /// Whether anything has an effect stack.
    pub fn has_effects(&self) -> bool {
        !self.animations.stacks.is_empty()
    }

    /// The nodes that have left their trees since the last call, with what is in them now. (From
    /// the first call on.)
    pub fn take_removed(&mut self) -> HashSet<NodeId> {
        let removed = self.animations.removed.replace(Vec::new()).unwrap_or_default();
        removed.into_iter().flat_map(|id| self.shadow_including_descendants(id)).collect()
    }

    /// What has an effect stack.
    pub fn animated(&self) -> Vec<AnimationTarget> {
        let stacks = self.animations.stacks.iter();
        stacks.flat_map(|(id, s)| s.iter().map(|(p, _)| (*id, p.clone()))).collect()
    }

    /// Replace an effect stack. Returns whether that changes it, which is a mutation: styles
    /// depend on it.
    pub fn set_effect_stack(&mut self, target: &AnimationTarget, stack: Vec<ActiveEffect>) -> bool {
        let (id, pseudo) = target;
        if self.effect_stack(*id, pseudo.as_deref()) == stack {
            return false;
        }
        let display = |stack: &[ActiveEffect]| {
            let frames = stack.iter().flat_map(|e| e.keyframes.iter());
            frames.into_iter().any(|k| k.values.iter().any(|(n, _)| n == "display"))
        };
        if display(&stack) || display(self.effect_stack(*id, pseudo.as_deref())) {
            self.animations.display_changes += 1;
        }
        let of = self.animations.stacks.entry(*id).or_default();
        of.retain(|(p, _)| p != pseudo);
        if !stack.is_empty() {
            of.push((pseudo.clone(), stack));
        }
        if of.is_empty() {
            self.animations.stacks.remove(id);
        }
        self.generation += 1;
        self.animations.changes += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacks_are_kept_per_pseudo_element() {
        let mut d = Document::new();
        let e = d.create_element(crate::Namespace::Html, "div", Vec::new());
        let keyframes = Rc::new(Vec::new());
        let effect = |progress| ActiveEffect {
            keyframes: keyframes.clone(),
            progress,
            before: false,
            accumulations: 0.0,
            transition: false,
        };
        let generation = d.generation;
        assert!(d.set_effect_stack(&(e, None), vec![effect(0.5)]));
        assert!(!d.set_effect_stack(&(e, None), vec![effect(0.5)]));
        assert_eq!(d.generation, generation + 1);
        assert!(d.set_effect_stack(&(e, Some("before".into())), vec![effect(0.25)]));
        assert_eq!(d.effect_stack(e, None)[0].progress, 0.5);
        assert_eq!(d.effect_stack(e, Some("before"))[0].progress, 0.25);
        assert_eq!(d.animated().len(), 2);
        assert!(d.set_effect_stack(&(e, None), Vec::new()));
        assert!(d.set_effect_stack(&(e, Some("before".into())), Vec::new()));
        assert!(d.animated().is_empty());
    }
}
