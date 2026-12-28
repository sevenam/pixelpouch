//! Undo and redo: the states the annotations were in, and which changes
//! count as one step.

use std::collections::BTreeSet;
use std::mem::Discriminant;

use crate::document::{Document, Object, Shape};
use crate::editor::Change;
use crate::typing::Typing;

/// How many steps can be undone; the oldest are forgotten.
const MAX_STEPS: usize = 500;

/// What to go back to.
#[derive(Debug, Clone)]
pub(crate) struct State {
    pub document: Document,
    pub selected: BTreeSet<usize>,
    pub typing: Option<Typing>,
}

impl State {
    /// The objects, without a text that is being typed and still blank: that
    /// one is removed unless something is typed.
    fn objects(&self) -> impl Iterator<Item = &Object> {
        let typed = self.typing.as_ref().map(|t| t.index);
        let objects = self.document.objects.iter().enumerate();
        objects
            .filter(move |(i, o)| {
                let blank = matches!(&o.shape, Shape::Text(t) if t.as_str().trim().is_empty());
                !(blank && typed == Some(*i))
            })
            .map(|(_, o)| o)
    }

    /// Whether there is nothing to undo between them.
    fn is_same(&self, other: &Self) -> bool {
        self.document.crop == other.document.crop && self.objects().eq(other.objects())
    }
}

/// What made a change. The same kind again continues the step, unless
/// something else happened in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Always a step of its own.
    Single,
    /// While a slider or colour is dragged.
    Restyle(Discriminant<Change>),
    /// While an arrow key is held down.
    Nudge,
    Type,
    Erase,
}

#[derive(Debug, Clone)]
pub(crate) struct History {
    undo: Vec<State>,
    redo: Vec<State>,
    now: State,
    /// The kind of the last step, while it can go on.
    last: Kind,
}

impl History {
    pub fn new(now: State) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            now,
            last: Kind::Single,
        }
    }

    /// Takes note of how things are now, after a change of this kind or
    /// after none.
    pub fn record(&mut self, now: State, kind: Kind) {
        let before = std::mem::replace(&mut self.now, now);
        if self.now.is_same(&before) {
            // Elsewhere, a new step starts.
            if self.now.selected != before.selected || self.now.typing != before.typing {
                self.last = Kind::Single;
            }
            return;
        }
        self.redo.clear();
        if kind == Kind::Single || kind != self.last {
            if self.undo.len() == MAX_STEPS {
                self.undo.remove(0);
            }
            self.undo.push(before);
        } else if self.undo.last().is_some_and(|u| u.is_same(&self.now)) {
            // Dragged back to where it began.
            self.undo.pop();
            self.last = Kind::Single;
            return;
        }
        self.last = kind;
    }

    /// Lets the next change start a new step, whatever it is.
    pub fn end_step(&mut self) {
        self.last = Kind::Single;
    }

    /// The same, if the last one was a drag or a held key.
    pub fn end_drag(&mut self) {
        if matches!(self.last, Kind::Restyle(_) | Kind::Nudge) {
            self.end_step();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Goes a step back, or forward again; returns where that leads.
    pub fn travel(&mut self, back: bool) -> Option<State> {
        let (from, to) = if back {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let state = from.pop()?;
        to.push(std::mem::replace(&mut self.now, state));
        self.end_step();
        Some(self.now.clone())
    }
}
