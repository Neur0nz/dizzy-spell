//! The caret and the selection of the query field, by what is on screen.
//!
//! In mixed-direction text one logical position can be drawn in two places, and a logical
//! range can be two pieces on screen. So the caret is a logical index plus the grapheme it
//! leans on: the one after it (its leading edge) or the one before it (its trailing edge).
//! Between graphemes of one direction both are the same place; where directions change they
//! are not, and every gap between two graphemes on screen (a "stop", 0 at the left end to
//! `n` at the right end) is a place the caret can be.
//!
//! The selection is everything drawn between the anchor's stop and the focus's stop: one
//! stretch on screen, any set of logical positions. Left and Right move one stop; Ctrl+Left
//! and Ctrl+Right a word on screen; Home and End to the logical start and end.

use super::value::Value;

/// A grapheme's box on the line: its left and right x and whether it runs right to left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GBox {
    pub left: f32,
    pub right: f32,
    pub rtl: bool,
}

/// The grapheme a caret leans on: the one after it or the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lean {
    Before,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caret {
    pub index: usize,
    pub lean: Lean,
}

impl Caret {
    /// Logical position `index`, drawn at the grapheme after it (at the end: the one before).
    pub fn at(index: usize) -> Self {
        Caret {
            index,
            lean: Lean::After,
        }
    }
}

/// The line as laid out: each grapheme's box, and the visual order.
#[derive(Debug, Clone, Default)]
pub struct Shape {
    boxes: Vec<GBox>,
    /// The logical index of the grapheme at each place from the left.
    order: Vec<usize>,
    /// The place from the left of each grapheme.
    place: Vec<usize>,
}

impl Shape {
    /// The shape of a line of `n` graphemes, from the boxes the text layout gave. Missing boxes
    /// (a layout behind the value) are empty, at the right end.
    pub fn new(mut boxes: Vec<GBox>, n: usize) -> Self {
        let end = boxes.iter().map(|b| b.right).fold(0.0, f32::max);
        boxes.resize(
            n,
            GBox {
                left: end,
                right: end,
                rtl: false,
            },
        );
        let mut order: Vec<usize> = (0..n).collect();
        // Stable, so empty boxes at one x keep their logical order.
        order.sort_by(|&a, &b| {
            let (a, b) = (&boxes[a], &boxes[b]);
            (a.left + a.right).total_cmp(&(b.left + b.right))
        });
        let mut place = vec![0; n];
        for (v, &g) in order.iter().enumerate() {
            place[g] = v;
        }
        Shape {
            boxes,
            order,
            place,
        }
    }

    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    /// The graphemes from left to right on screen.
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    pub fn boxes(&self) -> &[GBox] {
        &self.boxes
    }

    pub fn any_rtl(&self) -> bool {
        self.boxes.iter().any(|b| b.rtl)
    }

    /// `c` made valid for this line: in range, leaning on a grapheme that is there.
    pub fn norm(&self, c: Caret) -> Caret {
        let n = self.len();
        let index = c.index.min(n);
        let lean = if index == n && n > 0 {
            Lean::Before
        } else if index == 0 {
            Lean::After
        } else {
            c.lean
        };
        Caret { index, lean }
    }

    /// The grapheme `c` leans on, and whether it is at that grapheme's left edge.
    fn leans_on(&self, c: Caret) -> Option<(usize, bool)> {
        let c = self.norm(c);
        if self.len() == 0 {
            return None;
        }
        Some(match c.lean {
            Lean::After => (c.index, !self.boxes[c.index].rtl),
            Lean::Before => (c.index - 1, self.boxes[c.index - 1].rtl),
        })
    }

    /// The stop `c` is drawn at: 0 is the left end of the line, `len` the right end.
    pub fn stop(&self, c: Caret) -> usize {
        match self.leans_on(c) {
            None => 0,
            Some((g, true)) => self.place[g],
            Some((g, false)) => self.place[g] + 1,
        }
    }

    /// Where `c` is drawn.
    pub fn x(&self, c: Caret) -> f32 {
        match self.leans_on(c) {
            None => 0.0,
            Some((g, true)) => self.boxes[g].left,
            Some((g, false)) => self.boxes[g].right,
        }
    }

    /// Whether the text at `c` runs right to left: the direction of the grapheme it leans on.
    pub fn rtl(&self, c: Caret) -> bool {
        self.leans_on(c).is_some_and(|(g, _)| self.boxes[g].rtl)
    }

    /// The caret at grapheme `g`'s left edge.
    fn left_edge(&self, g: usize) -> Caret {
        if self.boxes[g].rtl {
            Caret {
                index: g + 1,
                lean: Lean::Before,
            }
        } else {
            Caret::at(g)
        }
    }

    /// The caret at grapheme `g`'s right edge.
    fn right_edge(&self, g: usize) -> Caret {
        if self.boxes[g].rtl {
            Caret::at(g)
        } else {
            Caret {
                index: g + 1,
                lean: Lean::Before,
            }
        }
    }

    /// The caret at `stop`, leaning on the grapheme left of it when `on_left` (and there is
    /// one), else on the one right of it.
    pub fn at_stop(&self, stop: usize, on_left: bool) -> Caret {
        let n = self.len();
        if n == 0 {
            return Caret::at(0);
        }
        let stop = stop.min(n);
        if (on_left && stop > 0) || stop == n {
            self.right_edge(self.order[stop - 1])
        } else {
            self.left_edge(self.order[stop])
        }
    }

    /// One stop to the left, leaning on the grapheme it passed.
    pub fn left(&self, c: Caret) -> Caret {
        match self.stop(c) {
            0 => self.norm(c),
            k => self.left_edge(self.order[k - 1]),
        }
    }

    /// One stop to the right, leaning on the grapheme it passed.
    pub fn right(&self, c: Caret) -> Caret {
        let k = self.stop(c);
        if k >= self.len() {
            self.norm(c)
        } else {
            self.right_edge(self.order[k])
        }
    }

    /// To the left past any spaces and then one word, as drawn.
    pub fn word_left(&self, c: Caret, value: &Value) -> Caret {
        if !self.any_rtl() {
            let c = self.norm(c);
            return Caret::at(value.previous_start_of_word(c.index));
        }
        let words = value.words();
        let word = |k: usize| {
            words
                .get(self.order[k])
                .copied()
                .unwrap_or((usize::MAX, false))
        };
        let mut k = self.stop(c);
        while k > 0 && word(k - 1).1 {
            k -= 1;
        }
        if k > 0 {
            let id = word(k - 1).0;
            while k > 0 && word(k - 1).0 == id {
                k -= 1;
            }
        }
        self.at_stop(k, false)
    }

    /// To the right past any spaces and then one word, as drawn.
    pub fn word_right(&self, c: Caret, value: &Value) -> Caret {
        if !self.any_rtl() {
            let c = self.norm(c);
            return self.norm(Caret {
                index: value.next_end_of_word(c.index),
                lean: Lean::Before,
            });
        }
        let words = value.words();
        let n = self.len();
        let word = |k: usize| {
            words
                .get(self.order[k])
                .copied()
                .unwrap_or((usize::MAX, false))
        };
        let mut k = self.stop(c);
        while k < n && word(k).1 {
            k += 1;
        }
        if k < n {
            let id = word(k).0;
            while k < n && word(k).0 == id {
                k += 1;
            }
        }
        self.at_stop(k, true)
    }

    /// The caret nearest to `x` on the line: at the near edge of the grapheme under `x`.
    pub fn hit(&self, x: f32) -> Caret {
        let n = self.len();
        if n == 0 {
            return Caret::at(0);
        }
        for &g in &self.order {
            let b = self.boxes[g];
            if x < b.right {
                return if x < (b.left + b.right) / 2.0 {
                    self.left_edge(g)
                } else {
                    self.right_edge(g)
                };
            }
        }
        self.right_edge(self.order[n - 1])
    }

    /// Whether grapheme `g` is drawn between stops `a` and `b`.
    fn between(&self, g: usize, a: usize, b: usize) -> bool {
        (a.min(b)..a.max(b)).contains(&self.place[g])
    }
}

/// The anchor and the focus (where the caret is drawn) of the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub anchor: Caret,
    pub focus: Caret,
}

impl Default for Cursor {
    fn default() -> Self {
        Cursor::at(Caret::at(0))
    }
}

impl Cursor {
    pub fn at(c: Caret) -> Self {
        Cursor {
            anchor: c,
            focus: c,
        }
    }

    /// The selected graphemes in logical order, or `None` when nothing is drawn between the
    /// anchor and the focus.
    pub fn selection(&self, shape: &Shape) -> Option<Vec<usize>> {
        let (a, b) = (shape.stop(self.anchor), shape.stop(self.focus));
        if a == b {
            return None;
        }
        Some(
            (0..shape.len())
                .filter(|&g| shape.between(g, a, b))
                .collect(),
        )
    }

    /// Plain Left or Right (with Shift: select). Without Shift a selection collapses to its
    /// end on that side.
    pub fn step(&mut self, shape: &Shape, right: bool, select: bool) {
        if !select && self.selection(shape).is_some() {
            *self = Cursor::at(self.side(shape, right));
            return;
        }
        let to = if right {
            shape.right(self.focus)
        } else {
            shape.left(self.focus)
        };
        self.go(shape.norm(to), select);
    }

    /// Ctrl+Left or Ctrl+Right (with Shift: select).
    pub fn word(&mut self, shape: &Shape, value: &Value, right: bool, select: bool) {
        let from = if select {
            self.focus
        } else {
            self.side(shape, right)
        };
        let to = if right {
            shape.word_right(from, value)
        } else {
            shape.word_left(from, value)
        };
        self.go(shape.norm(to), select);
    }

    /// Home (start) or End: the logical start or end of the line.
    pub fn home_end(&mut self, shape: &Shape, end: bool, select: bool) {
        let to = if end {
            shape.norm(Caret {
                index: shape.len(),
                lean: Lean::Before,
            })
        } else {
            Caret::at(0)
        };
        self.go(to, select);
    }

    /// The focus to `to`, keeping the anchor when selecting.
    pub fn go(&mut self, to: Caret, select: bool) {
        self.focus = to;
        if !select {
            self.anchor = to;
        }
    }

    /// The anchor or the focus, whichever is drawn further left (or right).
    fn side(&self, shape: &Shape, right: bool) -> Caret {
        let (a, f) = (shape.stop(self.anchor), shape.stop(self.focus));
        if (f >= a) == right {
            self.focus
        } else {
            self.anchor
        }
    }

    /// Selects what is drawn from the first to the last of logical positions `start..end`,
    /// focus at the end where the text there runs.
    pub fn select_logical(&mut self, shape: &Shape, start: usize, end: usize) {
        let n = shape.len();
        let (start, end) = (start.min(n), end.min(n));
        let (start, end) = (start.min(end), start.max(end));
        if start == end {
            *self = Cursor::at(shape.norm(Caret::at(start)));
            return;
        }
        let lo = (start..end).map(|g| shape.place[g]).min().unwrap_or(0);
        let hi = (start..end).map(|g| shape.place[g]).max().unwrap_or(0) + 1;
        let (left, right) = (shape.at_stop(lo, false), shape.at_stop(hi, true));
        *self = if shape.boxes[end - 1].rtl {
            Cursor {
                anchor: right,
                focus: left,
            }
        } else {
            Cursor {
                anchor: left,
                focus: right,
            }
        };
    }

    pub fn select_all(&mut self, shape: &Shape) {
        self.select_logical(shape, 0, shape.len());
    }

    /// The logical position the caret is at, for an input method and the like.
    pub fn index(&self, shape: &Shape) -> usize {
        shape.norm(self.focus).index
    }
}

/// Edits of the value at the cursor. Each leaves the cursor at its place in the new value;
/// the shape is the one of the value before the edit.
pub struct Editor<'a> {
    pub value: &'a mut Value,
    pub cursor: &'a mut Cursor,
    pub shape: &'a Shape,
}

impl Editor<'_> {
    /// Removes what is selected. Returns whether there was a selection.
    fn remove_selection(&mut self) -> bool {
        let Some(set) = self.cursor.selection(self.shape) else {
            return false;
        };
        self.value.remove_set(&set);
        *self.cursor = Cursor::at(Caret::at(set[0]));
        true
    }

    /// Types `text` over the selection or at the caret; the caret ends after what was typed,
    /// leaning on it.
    pub fn insert(&mut self, text: &str) {
        self.remove_selection();
        let at = if self.cursor.focus.index > self.value.len() {
            self.value.len()
        } else {
            self.cursor.focus.index
        };
        let lean = self.cursor.focus.lean;
        let grown = self.value.insert(at, text);
        *self.cursor = Cursor::at(if grown > 0 {
            Caret {
                index: at + grown,
                lean: Lean::Before,
            }
        } else {
            Caret { index: at, lean }
        });
    }

    pub fn backspace(&mut self) {
        if self.remove_selection() {
            return;
        }
        let c = self.shape.norm(self.cursor.focus);
        if c.index > 0 {
            self.value.remove(c.index - 1);
            *self.cursor = Cursor::at(Caret {
                index: c.index - 1,
                lean: c.lean,
            });
        } else {
            *self.cursor = Cursor::at(c);
        }
    }

    pub fn delete(&mut self) {
        if self.remove_selection() {
            return;
        }
        let c = self.shape.norm(self.cursor.focus);
        if c.index < self.value.len() {
            self.value.remove(c.index);
        }
        *self.cursor = Cursor::at(c);
    }

    /// Removes logical positions `start..end` (Ctrl+Backspace, Ctrl+Delete), or the
    /// selection when there is one.
    pub fn remove_range(&mut self, start: usize, end: usize) {
        if self.remove_selection() {
            return;
        }
        let set: Vec<usize> = (start.min(end)..start.max(end).min(self.value.len())).collect();
        if set.is_empty() {
            return;
        }
        self.value.remove_set(&set);
        *self.cursor = Cursor::at(Caret::at(set[0]));
    }
}
