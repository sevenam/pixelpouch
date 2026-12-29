//! What the pointer and the keys do to a [`Document`].
//!
//! The pointer goes down, moves and comes up again; positions are in pixels
//! of the screenshot, whatever the zoom. Things move by whole pixels, so
//! lines stay sharp.

use std::collections::BTreeSet;

use pixelpouch_core::settings::AnnotationLooks;

use crate::clip;
use crate::crop::{self, Crop, Grip};
use crate::document::{BLOCKS, Color, Document, Ends, Head, Look, Object, Shape, Style};
use crate::freehand::Freehand;
use crate::geometry::{Point, Rect};
use crate::history::{History, Kind, State};
use crate::text::{Lettering, SIZES, Text};
use crate::typing::{Step, Typing};

/// How much of what is moved has to stay on the screenshot, so that it
/// can't get lost.
const KEEP_VISIBLE: f32 = 8.0;
/// How far a copy is put from the original.
const DUPLICATE_OFFSET: f32 = 16.0;
/// How much room new text gets at least before its lines are broken, as a
/// multiple of its size.
const TEXT_ROOM: f32 = 4.0;

/// What pressing the pointer down does. A tool stays until another one is
/// chosen, so that several things can be drawn in a row; what was drawn last
/// is selected, and has handles to change it by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tool {
    /// Select, move and resize.
    #[default]
    Select,
    /// Draw an arrow, from its tail to its tip.
    Arrow,
    /// Draw a box, from corner to corner.
    Box,
    Ellipse,
    /// Draw by hand. What was drawn isn't selected, as its handles would be
    /// in the way of the next line.
    Freehand,
    /// Draw a see-through area without a line around it.
    Highlight,
    /// Draw an area that hides what is in it.
    Pixelate,
    /// Place text and type it, or change some that is there.
    Text,
    /// Choose the part of the screenshot to show. It is put away once that is
    /// done, which is when the pointer comes up after dragging the frame. Only
    /// for [`Editor::choose`].
    Crop,
}

/// A change to how objects look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    /// See [`main_color`].
    Color(Color),
    Width(f32),
    Ends(Ends),
    /// Fill boxes with a colour, or not. One without either would be
    /// invisible, so it gets a line around it then.
    Fill(Option<Color>),
    /// Whether boxes have a line around them; those that aren't filled keep
    /// it.
    Outline(bool),
    /// How round the corners of boxes are.
    Corner(f32),
    /// The size of the squares of pixelated areas.
    Block(f32),
    /// The font size of text.
    Size(f32),
    Bold(bool),
    /// The colour of the line around letters, or none.
    TextOutline(Option<Color>),
    /// The colour of the box behind text, or none.
    Background(Option<Color>),
}

/// The colour that an object is known by: that of its line, or its fill if
/// it has no line. `None` if it has neither.
#[must_use]
pub fn main_color(object: &Object) -> Option<Color> {
    match &object.shape {
        Shape::Box { look, .. } if !look.outline => look.fill,
        Shape::Arrow { .. } | Shape::Box { .. } | Shape::Text(_) | Shape::Freehand(_) => {
            Some(object.style.color)
        }
        Shape::Pixelate { .. } | Shape::Unknown => None,
    }
}

impl Change {
    /// Makes this change, if it is one for this kind of object.
    fn apply(self, object: &mut Object) {
        let style = &mut object.style;
        match (self, &mut object.shape) {
            (_, Shape::Unknown) => {}
            (Self::Color(color), Shape::Box { look, .. }) if !look.outline => {
                look.fill = Some(color);
            }
            (Self::Color(color), _) => style.color = color,
            (Self::Width(width), _) => style.width = width,
            (Self::Ends(new), Shape::Arrow { ends, .. }) => *ends = new,
            (Self::Fill(fill), Shape::Box { look, .. }) => {
                look.fill = fill;
                look.outline |= fill.is_none();
            }
            (Self::Outline(outline), Shape::Box { look, .. }) => {
                look.outline = outline || look.fill.is_none();
            }
            (Self::Corner(corner), Shape::Box { look, .. }) => look.corner = corner,
            (Self::Block(new), Shape::Pixelate { block, .. }) => *block = new,
            (_, Shape::Text(text)) => {
                let mut look = text.look();
                self.apply_to_text(&mut look);
                text.set_look(look);
            }
            _ => {}
        }
    }

    fn apply_to_text(self, look: &mut Lettering) {
        match self {
            Self::Size(size) => look.size = size,
            Self::Bold(bold) => look.bold = bold,
            Self::TextOutline(outline) => look.outline = outline,
            Self::Background(background) => look.background = background,
            _ => {}
        }
    }
}

/// A point of an object to drag it by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    /// The tail of an arrow.
    From,
    /// Its tip.
    To,
    /// A corner of a box, or the middle of a side; each of these is -1, 0
    /// or 1, for left, middle and right, and top, middle and bottom.
    Side(i8, i8),
}

/// What the pointer is over, for the cursor to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hover {
    Handle(Handle),
    Object,
    /// Text that can be typed into there, or would be placed.
    Text,
    Nothing,
}

/// What the pointer is doing while it is down.
#[derive(Debug, Clone)]
enum Gesture {
    Move {
        start: Point,
        /// The selected objects as they were.
        before: Vec<(usize, Object)>,
        /// What to select if this turns out to be a click; `None` leaves
        /// the selection as it is.
        clicked: Option<usize>,
        /// It went far enough not to be a click.
        moved: bool,
    },
    Resize {
        start: Point,
        index: usize,
        handle: Handle,
        before: Object,
        moved: bool,
    },
    Marquee {
        start: Point,
        now: Point,
        /// What was selected already, and stays so.
        before: BTreeSet<usize>,
    },
    /// Selecting some of the text being typed.
    SelectText,
    /// Drawing the topmost object.
    Draw { start: Point },
    /// Changing the frame of the crop, or drawing a new one if it isn't held
    /// by anything.
    Crop {
        start: Point,
        grip: Option<Grip>,
        before: Rect,
        moved: bool,
    },
}

/// How new objects look.
#[derive(Debug, Clone, Copy)]
struct Defaults {
    style: Style,
    ends: Ends,
    /// Of boxes and ellipses.
    look: Look,
    /// The colour of highlights.
    highlight: Color,
    block: f32,
    text: Lettering,
}

impl Defaults {
    /// As chosen, or else to suit a screenshot of this size, as `style` does.
    fn new(looks: &AnnotationLooks, style: Style, size: Point) -> Self {
        let color = |hex: &Option<String>| hex.as_deref().and_then(Color::from_hex);
        let longest = size.x.max(size.y);
        let block = looks.block.map_or(longest / 100.0, f32::from);
        Self {
            style: Style {
                color: color(&looks.color).unwrap_or(style.color),
                width: looks.width.map_or(style.width, |w| f32::from(w.max(1))),
            },
            ends: Ends {
                head: if looks.open_head {
                    Head::Open
                } else {
                    Head::Filled
                },
                double: looks.double_head,
            },
            look: Look {
                fill: color(&looks.fill),
                corner: f32::from(looks.corner),
                ..Look::default()
            },
            highlight: color(&looks.highlight).unwrap_or(Color {
                r: 0xff,
                g: 0xe1,
                b: 0x00,
                a: 0x66,
            }),
            block: block.round().clamp(*BLOCKS.start(), *BLOCKS.end()),
            text: Lettering {
                size: looks.text_size.map_or_else(
                    || (longest / 60.0).round().clamp(16.0, 100.0),
                    |size| f32::from(size).clamp(*SIZES.start(), *SIZES.end()),
                ),
                bold: looks.bold,
                outline: color(&looks.text_outline),
                background: color(&looks.text_background),
            },
        }
    }
}

/// The annotations of a screenshot being edited.
#[derive(Debug, Clone)]
pub struct Editor {
    document: Document,
    /// Places in the document's list of objects.
    selected: BTreeSet<usize>,
    /// The screenshot as a whole is selected, not just all that is on it.
    /// Any change to the objects or the selection ends that.
    whole: bool,
    pub tool: Tool,
    /// How new objects look.
    new: Defaults,
    /// What was chosen of that, now or earlier.
    looks: AnnotationLooks,
    /// The style that suits the size of the screenshot.
    base: Style,
    history: History,
    gesture: Option<Gesture>,
    /// The text being typed, which is all that is selected then.
    typing: Option<Typing>,
    /// The frame of the crop being chosen, while that is the tool.
    cropping: Option<Rect>,
    /// Of the screenshot, all of it.
    area: Rect,
    /// How far the pointer moves at least to drag something.
    slop: f32,
}

/// The points an object can be dragged by.
#[must_use]
pub fn handles(object: &Object) -> Vec<(Handle, Point)> {
    match &object.shape {
        Shape::Arrow { from, to, .. } => vec![(Handle::From, *from), (Handle::To, *to)],
        Shape::Box { rect, .. } | Shape::Pixelate { rect, .. } => around(rect),
        Shape::Freehand(line) => {
            let frame = line.frame();
            // There is nothing to stretch about a dot.
            if frame.min == frame.max {
                Vec::new()
            } else {
                around(&frame)
            }
        }
        Shape::Text(text) => {
            let frame = text.frame();
            let (min, max, middle) = (frame.min, frame.max, frame.center().y);
            [(-1, min.y), (0, middle), (1, max.y)]
                .into_iter()
                .flat_map(|(v, y)| [(-1, v, min.x, y), (1, v, max.x, y)])
                .map(|(h, v, x, y)| (Handle::Side(h, v), Point::new(x, y)))
                .collect()
        }
        Shape::Unknown => Vec::new(),
    }
}

/// Handles at the corners of `rect` and in the middle of its sides.
fn around(rect: &Rect) -> Vec<(Handle, Point)> {
    let c = rect.center();
    let x = [(-1, rect.min.x), (0, c.x), (1, rect.max.x)];
    let y = [(-1, rect.min.y), (0, c.y), (1, rect.max.y)];
    y.iter()
        .flat_map(|(v, y)| x.iter().map(move |(h, x)| (*h, *v, Point::new(*x, *y))))
        .filter(|(h, v, _)| (*h, *v) != (0, 0))
        .map(|(h, v, p)| (Handle::Side(h, v), p))
        .collect()
}

/// Stretches a line by a handle that moved by `by`, about the opposite one.
/// With `snap`, a corner keeps its proportions.
fn stretch(line: &mut Freehand, (h, v): (i8, i8), by: Point, snap: bool) {
    let Rect { min, max } = line.frame();
    // How much larger it gets along one direction, and what stays there.
    // Dragged past the opposite side it turns over, but never becomes so
    // flat that it couldn't be stretched again.
    let along = |side: i8, min: f32, max: f32, by: f32| {
        let size = max - min;
        if side == 0 || size <= 0.0 {
            return (1.0, min);
        }
        let new = size + by * f32::from(side);
        let new = new.abs().max(1.0).copysign(new);
        (new / size, if side < 0 { max } else { min })
    };
    let (mut across, stays_x) = along(h, min.x, max.x, by.x);
    let (mut down, stays_y) = along(v, min.y, max.y, by.y);
    if snap && h != 0 && v != 0 {
        let most = across.abs().max(down.abs());
        (across, down) = (most.copysign(across), most.copysign(down));
    }
    line.scale(Point::new(stays_x, stays_y), Point::new(across, down));
}

/// The whole pixel nearest to `p`, or with `snap` nearest to it of those in
/// steps of 45 degrees from `anchor`.
fn line_end(anchor: Point, p: Point, snap: bool) -> Point {
    let by = p - anchor;
    if !snap {
        return p.round();
    }
    let (across, down) = (by.x.abs(), by.y.abs());
    // Where the nearest step changes, at 22.5 degrees from each axis.
    let limit = std::f32::consts::FRAC_PI_8.tan();
    let by = if down < across * limit {
        Point::new(by.x, 0.0)
    } else if across < down * limit {
        Point::new(0.0, by.y)
    } else {
        // Rounded first, so that it is exactly diagonal.
        let side = across.midpoint(down).round();
        Point::new(side.copysign(by.x), side.copysign(by.y))
    };
    (anchor + by).round()
}

/// The corner of a box opposite to `anchor`: the whole pixel nearest to `p`,
/// or with `snap` one that makes it square.
fn box_corner(anchor: Point, p: Point, snap: bool) -> Point {
    if !snap {
        return p.round();
    }
    let by = p - anchor;
    let side = by.x.abs().max(by.y.abs()).round();
    anchor + Point::new(side.copysign(by.x), side.copysign(by.y))
}

/// Moves a handle of `object` by `by`. With `snap`, an arrow keeps to steps
/// of 45 degrees, and a box dragged by a corner becomes square.
/// A line drawn by hand is stretched, and keeps its proportions with `snap`.
/// Text changes its size, or where its lines are broken.
fn resize(object: &mut Object, handle: Handle, by: Point, snap: bool) {
    match (&mut object.shape, handle) {
        (Shape::Arrow { from, to, .. }, Handle::From) => *from = line_end(*to, *from + by, snap),
        (Shape::Arrow { from, to, .. }, Handle::To) => *to = line_end(*from, *to + by, snap),
        (Shape::Box { rect, .. } | Shape::Pixelate { rect, .. }, Handle::Side(h, v)) => {
            let Rect { min, max } = *rect;
            // The sides that move, and those that stay.
            let (x, stays_x) = if h < 0 {
                (min.x, max.x)
            } else {
                (max.x, min.x)
            };
            let (y, stays_y) = if v < 0 {
                (min.y, max.y)
            } else {
                (max.y, min.y)
            };
            let stays = Point::new(stays_x, stays_y);
            let mut corner = Point::new(x, y);
            if h != 0 && v != 0 {
                corner = box_corner(stays, corner + by, snap);
            } else if h != 0 {
                corner.x = (x + by.x).round();
            } else {
                corner.y = (y + by.y).round();
            }
            // Dragged past the opposite side, it turns over.
            *rect = Rect::from_corners(stays, corner);
        }
        (Shape::Text(text), Handle::Side(h, v)) => {
            let before = text.clone();
            text.resize(&before, h, v, by);
        }
        (Shape::Freehand(line), Handle::Side(h, v)) => stretch(line, (h, v), by, snap),
        _ => {}
    }
}

impl Editor {
    /// Edits `document`, on a screenshot of this size.
    #[must_use]
    pub fn new(document: Document, width: u32, height: u32) -> Self {
        #[allow(clippy::cast_precision_loss)] // images are far smaller
        let size = Point::new(width as f32, height as f32);
        let looks = AnnotationLooks::default();
        let base = Style::for_size(width, height);
        let state = State {
            document: document.clone(),
            selected: BTreeSet::new(),
            typing: None,
        };
        Self {
            document,
            selected: BTreeSet::new(),
            whole: false,
            tool: Tool::default(),
            new: Defaults::new(&looks, base, size),
            looks,
            base,
            history: History::new(state),
            gesture: None,
            typing: None,
            cropping: None,
            area: Rect::from_corners(Point::default(), size),
            slop: 0.0,
        }
    }

    #[must_use]
    pub fn document(&self) -> &Document {
        &self.document
    }

    #[must_use]
    pub fn objects(&self) -> &[Object] {
        &self.document.objects
    }

    /// The selected objects, from the back to the front.
    pub fn selection(&self) -> impl Iterator<Item = &Object> {
        self.selected.iter().map(|&i| &self.document.objects[i])
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        !self.selected.is_empty()
    }

    /// Whether the screenshot as a whole is selected, with all that is on it.
    #[must_use]
    pub fn is_whole_selected(&self) -> bool {
        self.whole
    }

    /// The part of the screenshot that isn't cut off.
    fn kept(&self) -> Rect {
        self.crop().map_or(self.area, Crop::rect)
    }

    /// How the screenshot is cropped, if it is.
    #[must_use]
    pub fn crop(&self) -> Option<Crop> {
        let Crop { width, height, .. } = Crop::from_rect(&self.area);
        self.document.crop?.on(width, height)
    }

    /// The part of the screenshot to show: all of it while the crop is being
    /// chosen.
    #[must_use]
    pub fn shown(&self) -> Rect {
        self.cropping.map_or_else(|| self.kept(), |_| self.area)
    }

    /// The frame of the crop being chosen, if that is what is being done.
    #[must_use]
    pub fn cropping(&self) -> Option<Rect> {
        self.cropping
    }

    /// Whether that frame is all of the screenshot.
    #[must_use]
    pub fn is_uncropped(&self) -> bool {
        self.cropping == Some(self.area)
    }

    /// While the crop is chosen, goes back to showing all of the screenshot.
    /// If it isn't cropped, that only makes the frame as large as it again.
    pub fn uncrop(&mut self) {
        if self.cropping.is_none() {
            return;
        }
        self.gesture = None;
        self.cropping = Some(self.area);
        if self.is_crop_changed() {
            self.finish();
        }
    }

    /// Whether that frame was changed since cropping began.
    fn is_crop_changed(&self) -> bool {
        self.cropping.is_some_and(|frame| frame != self.kept())
    }

    /// Chooses a tool. One that draws lets go of the selection, so that the
    /// looks shown and changed are those of what it draws.
    pub fn choose(&mut self, tool: Tool) {
        if tool == Tool::Crop && self.cropping.is_some() {
            return;
        }
        self.finish();
        self.tool = tool;
        self.cropping = (tool == Tool::Crop).then(|| self.kept());
        if tool != Tool::Select {
            self.selected.clear();
        }
        self.record(Kind::Single);
    }

    /// The object whose looks to show: the first selected one, else what the
    /// tool would draw.
    #[must_use]
    pub fn subject(&self) -> Option<Object> {
        let selected = self.selection().next().cloned();
        selected.or_else(|| self.new_object(Point::default()))
    }

    /// The colour and line width of new objects.
    #[must_use]
    pub fn style(&self) -> Style {
        self.new.style
    }

    /// What was chosen for new objects, to be kept for the next screenshot.
    #[must_use]
    pub fn looks(&self) -> &AnnotationLooks {
        &self.looks
    }

    /// Lets new objects look like this from now on.
    pub fn set_looks(&mut self, looks: AnnotationLooks) {
        self.new = Defaults::new(&looks, self.base, self.area.max);
        self.looks = looks;
    }

    /// Takes note of what was changed, for undoing it. Called by everything
    /// that changes objects, the selection or the cursor, once it is done.
    fn record(&mut self, kind: Kind) {
        self.whole = false;
        if self.typing.as_ref().is_some_and(Typing::is_composing) {
            // Not done yet.
            return;
        }
        let now = State {
            document: self.document.clone(),
            selected: self.selected.clone(),
            typing: self.typing.clone(),
        };
        self.history.record(now, kind);
    }

    /// No slider, colour or arrow key is held down any more: what comes
    /// next is another step to undo.
    pub fn settle(&mut self) {
        self.history.end_drag();
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.is_crop_changed() || self.history.can_undo()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.is_crop_changed() && self.history.can_redo()
    }

    /// Takes back the last change, or the drag under way, or what was done to
    /// the crop being chosen.
    pub fn undo(&mut self) {
        if self.is_busy() {
            self.cancel();
        } else if self.is_crop_changed() {
            self.cropping = Some(self.kept());
        } else {
            self.travel(true);
        }
    }

    /// Makes the change again that was undone last.
    pub fn redo(&mut self) {
        if !self.is_busy() && !self.is_crop_changed() {
            self.travel(false);
        }
    }

    fn travel(&mut self, back: bool) {
        // What is being composed isn't a step yet.
        self.compose("");
        let was_typing = self.is_typing();
        let had_selection = self.has_selection();
        let Some(state) = self.history.travel(back) else {
            return;
        };
        let is_cropping = self.cropping.take().is_some();
        self.document = state.document;
        self.selected = state.selected;
        self.typing = state.typing;
        if !was_typing {
            // Typing doesn't start again by itself.
            self.finish();
        }
        if self.tool != Tool::Select && !had_selection {
            // The looks shown are still those of what the tool draws.
            self.selected.clear();
        }
        self.cropping = is_cropping.then(|| self.kept());
        self.record(Kind::Single);
    }

    /// Changes how the selected objects look, and new ones like them from
    /// now on.
    pub fn restyle(&mut self, change: Change) {
        // A drag under way would bring the old looks back.
        self.pointer_up();
        let highlight = self
            .subject()
            .is_some_and(|o| matches!(o.shape, Shape::Box { look, .. } if !look.outline));
        let hex = |color: Option<Color>| color.map(Color::to_hex);
        // They are whole numbers, and not large.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = |pixels: f32| pixels.round() as u16;
        let looks = &mut self.looks;
        match change {
            Change::Color(color) | Change::Fill(Some(color)) if highlight => {
                looks.highlight = hex(Some(color));
            }
            Change::Color(color) => looks.color = hex(Some(color)),
            Change::Width(width) => looks.width = Some(whole(width)),
            Change::Ends(Ends { head, double }) => {
                looks.open_head = head == Head::Open;
                looks.double_head = double;
            }
            Change::Fill(fill) if !highlight => looks.fill = hex(fill),
            Change::Corner(corner) if !highlight => looks.corner = whole(corner),
            Change::Block(block) => looks.block = Some(whole(block)),
            Change::Size(size) => looks.text_size = Some(whole(size)),
            Change::Bold(bold) => looks.bold = bold,
            Change::TextOutline(outline) => looks.text_outline = hex(outline),
            Change::Background(background) => looks.text_background = hex(background),
            // Only for what is selected: a tool either draws lines or not.
            Change::Fill(_) | Change::Corner(_) | Change::Outline(_) => {}
        }
        self.new = Defaults::new(&self.looks, self.base, self.area.max);
        for &i in &self.selected {
            change.apply(&mut self.document.objects[i]);
        }
        self.record(Kind::Restyle(std::mem::discriminant(&change)));
    }

    /// What the tool draws, starting at `p`.
    fn new_object(&self, p: Point) -> Option<Object> {
        let rect = Rect::from_corners(p, p);
        let Defaults {
            style,
            ends,
            look,
            highlight,
            block,
            text,
        } = self.new;
        let shape = match self.tool {
            Tool::Select | Tool::Crop => return None,
            Tool::Arrow => Shape::Arrow {
                from: p,
                to: p,
                ends,
            },
            Tool::Box => Shape::Box { rect, look },
            Tool::Ellipse => Shape::Box {
                rect,
                look: Look {
                    ellipse: true,
                    corner: 0.0,
                    ..look
                },
            },
            Tool::Freehand => Shape::Freehand(Freehand::new(p)),
            Tool::Highlight => Shape::Box {
                rect,
                look: Look {
                    outline: false,
                    fill: Some(highlight),
                    ..Look::default()
                },
            },
            Tool::Pixelate => Shape::Pixelate { rect, block },
            Tool::Text => Shape::Text(Text::new(p, "", text, None)),
        };
        Some(Object::new(shape, style))
    }

    /// The handles to show: those of the crop being chosen, or of the selected
    /// object, if it is one and not being typed.
    #[must_use]
    pub fn handles(&self) -> Vec<(Handle, Point)> {
        if let Some(frame) = &self.cropping {
            return around(frame);
        }
        self.only_selected()
            .filter(|_| self.typing.is_none())
            .map(|i| handles(&self.document.objects[i]))
            .unwrap_or_default()
    }

    fn only_selected(&self) -> Option<usize> {
        self.selected
            .first()
            .copied()
            .filter(|_| self.selected.len() == 1)
    }

    /// The area being selected by dragging.
    #[must_use]
    pub fn marquee(&self) -> Option<Rect> {
        match &self.gesture {
            Some(Gesture::Marquee { start, now, .. }) => Some(Rect::from_corners(*start, *now)),
            _ => None,
        }
    }

    /// Whether the pointer is down and doing something.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.gesture.is_some()
    }

    /// Whether what there is now is only for a moment, and not to be saved:
    /// something is being dragged or composed, or text has yet to be typed.
    #[must_use]
    pub fn is_unfinished(&self) -> bool {
        let typing = self
            .typed()
            .is_some_and(|(typing, text)| typing.is_composing() || text.as_str().trim().is_empty());
        self.is_busy() || typing
    }

    fn object_at(&self, p: Point, reach: f32) -> Option<usize> {
        // What was cut off can't be seen, so it isn't there to be clicked.
        if self.crop().is_some() && !self.kept().expand(reach).contains(p) {
            return None;
        }
        // An object right under the pointer goes before one next to it.
        [0.0, reach].into_iter().find_map(|reach| {
            self.document
                .objects
                .iter()
                .rposition(|o| o.is_at(p, reach))
        })
    }

    fn handle_at(&self, p: Point, reach: f32) -> Option<Handle> {
        self.handles()
            .into_iter()
            .map(|(handle, at)| (handle, at.distance(p)))
            .filter(|(_, d)| *d <= reach)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(handle, _)| handle)
    }

    /// What pressing at `p` takes hold of the crop's `frame` by. There is no
    /// use in moving one that is all of the screenshot.
    fn crop_grip(&self, frame: &Rect, p: Point, reach: f32) -> Option<Grip> {
        crop::grip_at(frame, p, reach).filter(|g| *g != (0, 0) || *frame != self.area)
    }

    /// What pressing at `p` would take hold of.
    #[must_use]
    pub fn hover(&self, p: Point, reach: f32) -> Hover {
        if let Some(frame) = &self.cropping {
            return match self.crop_grip(frame, p, reach) {
                Some((0, 0)) => Hover::Object,
                Some((h, v)) => Hover::Handle(Handle::Side(h, v)),
                None => Hover::Nothing,
            };
        }
        let on_text = self.typed().is_some_and(|(_, t)| t.frame().contains(p));
        if on_text {
            Hover::Text
        } else if let Some(handle) = self.handle_at(p, reach) {
            Hover::Handle(handle)
        } else if self.tool == Tool::Text {
            Hover::Text
        } else if self.tool != Tool::Select {
            Hover::Nothing
        } else if self.object_at(p, reach).is_some() {
            Hover::Object
        } else {
            Hover::Nothing
        }
    }

    /// The pointer went down at `p`. `add` is whether to add to the
    /// selection (Shift). Things up to `reach` away are hit, and moving less
    /// than `slop` is a click. Text being typed is finished, unless it is
    /// what was pressed. A tool that draws leaves what is there alone, except
    /// for the handles shown.
    pub fn pointer_down(&mut self, p: Point, add: bool, reach: f32, slop: f32) {
        self.pointer_up();
        self.slop = slop;
        if let Some(before) = self.cropping {
            self.gesture = Some(Gesture::Crop {
                start: p,
                grip: self.crop_grip(&before, p, reach),
                before,
                moved: false,
            });
            return;
        }
        if let Some((typing, text)) = self.typed_mut() {
            if text.frame().contains(p) {
                typing.point(text, p, add);
                self.gesture = Some(Gesture::SelectText);
                return;
            }
            self.finish();
            if self.tool == Tool::Text {
                // Clicking elsewhere is how to be done with a text, and not
                // to start the next one.
                return;
            }
        }
        if self.handle_at(p, reach).is_some() {
            return self.select_down(p, add, reach);
        }
        if self.tool == Tool::Text {
            return self.text_down(p, reach);
        }
        let start = if self.tool == Tool::Freehand {
            p
        } else {
            p.round()
        };
        let Some(object) = self.new_object(start) else {
            return self.select_down(p, add, reach);
        };
        self.document.objects.push(object);
        self.gesture = Some(Gesture::Draw { start });
        if self.tool == Tool::Freehand {
            self.selected.clear();
            return;
        }
        self.selected = BTreeSet::from([self.document.objects.len() - 1]);
    }

    /// Starts typing at `p`: in the text there, or new text.
    fn text_down(&mut self, p: Point, reach: f32) {
        if self.edit_text_at(p, reach) {
            return;
        }
        let Defaults { style, text, .. } = self.new;
        let area = self.kept();
        // Broken at the edge of the screenshot, but not right away.
        let least = text.size * TEXT_ROOM;
        let edge = area.max.x - text.padding();
        let x = p.x.min(edge - least).max(area.min.x).round();
        let wrap = (edge - x).max(least).round();
        let mut text = Text::new(Point::new(x, 0.0), "", text, Some(wrap));
        // The cursor is where the click was.
        let middle = text.frame().center().y;
        text.translate(Point::new(0.0, (p.y - middle).round()));
        let objects = &mut self.document.objects;
        objects.push(Object::new(Shape::Text(text), style));
        self.edit(self.document.objects.len() - 1, p);
    }

    /// Starts typing in the text at `p`, if it is there.
    fn edit_text_at(&mut self, p: Point, reach: f32) -> bool {
        let is_text = |i: &usize| matches!(self.document.objects[*i].shape, Shape::Text(_));
        let found = self.object_at(p, reach).filter(is_text);
        if let Some(index) = found {
            self.edit(index, p);
        }
        found.is_some()
    }

    /// Starts typing in a text, with the cursor nearest to `p`.
    fn edit(&mut self, index: usize, p: Point) {
        if let Shape::Text(text) = &self.document.objects[index].shape {
            self.typing = Some(Typing::new(index, text.hit(p)));
            self.selected = BTreeSet::from([index]);
        }
        self.record(Kind::Single);
    }

    /// The pointer was clicked twice at `p`: types in the text there, or
    /// selects a word if it is being typed already.
    pub fn double_click(&mut self, p: Point, reach: f32) {
        self.pointer_up();
        if let Some((typing, text)) = self.typed_mut() {
            typing.select_word(text);
        } else if self.tool == Tool::Select {
            self.edit_text_at(p, reach);
        }
        self.record(Kind::Single);
    }

    /// Crops to the frame, if that is being chosen; else starts typing at the
    /// end of the selected object, if it is a text (Enter).
    pub fn confirm(&mut self) {
        self.finish();
        if let Some(index) = self.only_selected()
            && let Shape::Text(text) = &self.document.objects[index].shape
        {
            let end = text.frame().max;
            self.edit(index, end);
        }
    }

    /// The text being typed.
    fn typed(&self) -> Option<(&Typing, &Text)> {
        let typing = self.typing.as_ref()?;
        match &self.document.objects.get(typing.index)?.shape {
            Shape::Text(text) => Some((typing, text)),
            _ => None,
        }
    }

    fn typed_mut(&mut self) -> Option<(&mut Typing, &mut Text)> {
        let typing = self.typing.as_mut()?;
        match &mut self.document.objects.get_mut(typing.index)?.shape {
            Shape::Text(text) => Some((typing, text)),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_typing(&self) -> bool {
        self.typing.is_some()
    }

    /// Types this in place of what is selected.
    pub fn insert(&mut self, new: &str) {
        let Some((typing, text)) = self.typed_mut() else {
            return;
        };
        let mut chars = new.chars();
        let composed = typing.is_composing();
        // Characters are undone by the word, and what is pasted at once. So
        // is what was composed, as many scripts that need it have no spaces,
        // but not a mere accent (of two bytes).
        let kind = match (chars.next(), chars.next()) {
            (Some(c), None) if !composed || c.len_utf8() <= 2 => Kind::Type,
            _ => Kind::Single,
        };
        let new_word = typing.is_after_space(text) && !new.starts_with(char::is_whitespace);
        typing.insert(text, new);
        if new_word {
            self.history.end_step();
        }
        self.record(kind);
    }

    /// Shows what an input method is composing, instead of what it was.
    pub fn compose(&mut self, new: &str) {
        if let Some((typing, text)) = self.typed_mut() {
            typing.compose(text, new);
        }
        self.record(Kind::Single);
    }

    /// Removes the selected text, or else that up to where `step` leads.
    pub fn erase(&mut self, step: Step) {
        if let Some((typing, text)) = self.typed_mut() {
            typing.erase(text, step);
        }
        self.record(Kind::Erase);
    }

    /// Moves the cursor; with `extend`, what it passes is selected.
    pub fn go(&mut self, step: Step, extend: bool) {
        if let Some((typing, text)) = self.typed_mut() {
            typing.go(text, step, extend);
        }
        self.record(Kind::Single);
    }

    pub fn select_all_text(&mut self) {
        if let Some((typing, text)) = self.typed_mut() {
            typing.select_all(text);
        }
        self.record(Kind::Single);
    }

    /// What is selected of the text being typed.
    #[must_use]
    pub fn selected_text(&self) -> &str {
        self.typed()
            .map_or("", |(typing, text)| typing.selected(text))
    }

    /// Where the cursor is while typing; it has no width.
    #[must_use]
    pub fn caret(&self) -> Option<Rect> {
        self.typed().map(|(typing, text)| typing.caret(text))
    }

    /// The boxes behind the selected text.
    #[must_use]
    pub fn selected_text_boxes(&self) -> Vec<Rect> {
        self.typed()
            .map(|(typing, text)| typing.selected_boxes(text))
            .unwrap_or_default()
    }

    /// The boxes behind what an input method is composing.
    #[must_use]
    pub fn composing_boxes(&self) -> Vec<Rect> {
        self.typed()
            .map(|(typing, text)| typing.composing_boxes(text))
            .unwrap_or_default()
    }

    /// Ends what is being done: a drag as if the pointer came up, and
    /// typing. Text with nothing in it is removed. A crop being chosen is
    /// made, and that tool put away.
    pub fn finish(&mut self) {
        self.pointer_up();
        let blank = self
            .typed()
            .is_some_and(|(_, text)| text.as_str().trim().is_empty());
        if let Some(typing) = self.typing.take()
            && blank
        {
            self.document.objects.remove(typing.index);
            self.selected.clear();
        }
        self.make_crop();
        self.record(Kind::Single);
    }

    /// Crops to the frame, if that is being chosen, and puts the tool away.
    fn make_crop(&mut self) {
        let Some(frame) = self.cropping else {
            return;
        };
        if self.is_crop_changed() {
            let crop = (frame != self.area).then(|| Crop::from_rect(&frame));
            self.document.crop = crop;
        }
        self.cropping = None;
        self.tool = Tool::Select;
    }

    fn select_down(&mut self, p: Point, add: bool, reach: f32) {
        if let (Some(handle), Some(index)) = (self.handle_at(p, reach), self.only_selected()) {
            self.gesture = Some(Gesture::Resize {
                start: p,
                index,
                handle,
                before: self.document.objects[index].clone(),
                moved: false,
            });
        } else if let Some(clicked) = self.object_at(p, reach) {
            if add {
                if !self.selected.remove(&clicked) {
                    self.selected.insert(clicked);
                }
            } else if !self.selected.contains(&clicked) {
                self.selected = BTreeSet::from([clicked]);
            }
            // Not when Shift just took it out of the selection.
            if self.selected.contains(&clicked) {
                let before = self
                    .selected
                    .iter()
                    .map(|&i| (i, self.document.objects[i].clone()))
                    .collect();
                self.gesture = Some(Gesture::Move {
                    start: p,
                    before,
                    clicked: (!add).then_some(clicked),
                    moved: false,
                });
            }
        } else {
            if !add {
                self.selected.clear();
            }
            self.gesture = Some(Gesture::Marquee {
                start: p,
                now: p,
                before: self.selected.clone(),
            });
        }
    }

    /// The pointer moved to `p`, and is still down. With `snap` (Shift), an
    /// arrow being drawn or changed keeps to steps of 45 degrees, and a box
    /// is square.
    pub fn pointer_move(&mut self, p: Point, snap: bool) {
        if matches!(self.gesture, Some(Gesture::SelectText)) {
            if let Some((typing, text)) = self.typed_mut() {
                typing.point(text, p, true);
            }
            return;
        }
        let kept = self.kept();
        let is_cropped = self.crop().is_some();
        let objects = &mut self.document.objects;
        match &mut self.gesture {
            None | Some(Gesture::SelectText) => {}
            Some(Gesture::Move {
                start,
                before,
                moved,
                ..
            }) => {
                *moved |= start.distance(p) > self.slop;
                if *moved {
                    let by = keep_visible((p - *start).round(), before, &kept);
                    for (i, object) in before {
                        objects[*i].clone_from(object);
                        objects[*i].translate(by);
                    }
                }
            }
            Some(Gesture::Resize {
                start,
                index,
                handle,
                before,
                moved,
            }) => {
                *moved |= start.distance(p) > self.slop;
                if *moved {
                    objects[*index].clone_from(before);
                    resize(&mut objects[*index], *handle, p - *start, snap);
                }
            }
            Some(Gesture::Marquee { start, now, before }) => {
                *now = p;
                let area = Rect::from_corners(*start, p);
                self.selected.clone_from(before);
                // Not what was cut off.
                let area = if is_cropped {
                    area.intersection(&kept)
                } else {
                    Some(area)
                };
                let objects = objects.iter().enumerate();
                let inside = objects.filter(|(_, o)| area.is_some_and(|area| o.meets(&area)));
                self.selected.extend(inside.map(|(i, _)| i));
            }
            Some(Gesture::Crop {
                start,
                grip,
                before,
                moved,
            }) => {
                *moved |= start.distance(p) > self.slop;
                if *moved {
                    self.cropping = Some(match grip {
                        Some(grip) => crop::drag(before, *grip, p - *start, &self.area),
                        None => crop::draw(*start, p, &self.area),
                    });
                }
            }
            Some(Gesture::Draw { start }) => {
                if let Some(object) = objects.last_mut() {
                    match &mut object.shape {
                        Shape::Arrow { to, .. } => *to = line_end(*start, p, snap),
                        Shape::Box { rect, .. } | Shape::Pixelate { rect, .. } => {
                            *rect = Rect::from_corners(*start, box_corner(*start, p, snap));
                        }
                        Shape::Freehand(line) => line.draw_to(p, self.slop.max(1.0)),
                        Shape::Text(_) | Shape::Unknown => {}
                    }
                }
            }
        }
    }

    /// The pointer came up again, where it was last. If it changed the frame
    /// of the crop, that is made.
    pub fn pointer_up(&mut self) {
        match self.gesture.take() {
            // A click on one of several selected objects selects that one.
            Some(Gesture::Move {
                clicked: Some(clicked),
                moved: false,
                ..
            }) => self.selected = BTreeSet::from([clicked]),
            Some(Gesture::Draw { .. }) => {
                let kept = self.kept();
                // Only a click draws nothing, except for a dot by hand. That
                // has to be on the screenshot, or it couldn't be found again.
                let keep = self
                    .document
                    .objects
                    .last()
                    .is_some_and(|o| match &o.shape {
                        Shape::Freehand(_) => o.meets(&kept),
                        _ => length(o) > self.slop,
                    });
                if !keep {
                    self.document.objects.pop();
                    self.selected.clear();
                }
            }
            // Not after a click, or if it is back where it was.
            Some(Gesture::Crop { moved: true, .. }) if self.is_crop_changed() => self.make_crop(),
            _ => {}
        }
        self.record(Kind::Single);
    }

    /// Steps back from what is being done (Esc): the drag under way, else
    /// typing, the crop being chosen, the drawing tool, or the selection. `false` if there was nothing.
    pub fn cancel(&mut self) -> bool {
        let objects = &mut self.document.objects;
        match self.gesture.take() {
            Some(Gesture::Move { before, .. }) => {
                for (i, object) in before {
                    objects[i] = object;
                }
            }
            Some(Gesture::Resize { index, before, .. }) => objects[index] = before,
            Some(Gesture::Marquee { before, .. }) => self.selected = before,
            Some(Gesture::Draw { .. }) => {
                objects.pop();
                self.selected.clear();
            }
            Some(Gesture::SelectText) => {}
            Some(Gesture::Crop { before, .. }) => self.cropping = Some(before),
            None if self.is_typing() => self.finish(),
            None if self.cropping.take().is_some() => self.tool = Tool::Select,
            None if self.tool != Tool::Select => self.tool = Tool::Select,
            None if self.whole || self.has_selection() => self.selected.clear(),
            None => return false,
        }
        self.record(Kind::Single);
        true
    }

    /// Selects the screenshot as a whole, and all objects that can be seen on
    /// it. While the crop is chosen, it is [`Self::uncrop`] instead.
    pub fn select_all(&mut self) {
        if self.cropping.is_some() {
            return self.uncrop();
        }
        self.finish();
        let kept = self.crop().map(Crop::rect);
        let is_kept = |o: &Object| kept.is_none_or(|kept| o.may_draw_in(&kept));
        self.tool = Tool::Select;
        let objects = self.document.objects.iter().enumerate();
        self.selected = objects
            .filter(|(_, o)| o.shape != Shape::Unknown && is_kept(o))
            .map(|(i, _)| i)
            .collect();
        self.record(Kind::Single);
        self.whole = true;
    }

    /// Removes the selected objects.
    pub fn delete(&mut self) {
        self.finish();
        let selected = std::mem::take(&mut self.selected);
        let mut index = 0;
        self.document.objects.retain(|_| {
            index += 1;
            !selected.contains(&(index - 1))
        });
        self.record(Kind::Single);
    }

    /// Puts copies of the selected objects on top, and selects those.
    pub fn duplicate(&mut self) {
        self.finish();
        let mut copies: Vec<(usize, Object)> = self.selection().cloned().enumerate().collect();
        let offset = Point::new(DUPLICATE_OFFSET, DUPLICATE_OFFSET);
        let by = keep_visible(offset, &copies, &self.kept());
        shift(&mut copies, by);
        self.add(copies);
    }

    /// The selected objects as text for the clipboard, for [`Self::paste`].
    /// `None` if there are none, or the screenshot as a whole is selected.
    #[must_use]
    pub fn copy(&self) -> Option<String> {
        (self.has_selection() && !self.whole).then(|| clip::write(self.selection()))
    }

    /// Puts copied objects on top, and selects those. They go where they were
    /// copied from, or beside what is there already. While typing, `text` is
    /// typed instead; if it is copied objects, then the text in them.
    /// Otherwise, text that isn't copied objects does nothing.
    pub fn paste(&mut self, text: &str) {
        let copied = clip::read(text);
        if self.is_typing() {
            let within = copied.map(|c| c.text().unwrap_or_default());
            let typed = within.as_deref().unwrap_or(text);
            if !typed.is_empty() {
                self.insert(typed);
            }
            return;
        }
        let Some(copied) = copied else {
            return;
        };
        self.finish();
        let mut new_ones: Vec<(usize, Object)> = copied.objects.into_iter().enumerate().collect();
        let by = bring_inside(&new_ones, &self.kept());
        shift(&mut new_ones, by);
        // As JSON, since that rounds, and the copies were.
        let there: Vec<_> = self.objects().iter().map(Object::to_json).collect();
        while new_ones.iter().any(|(_, c)| there.contains(&c.to_json())) {
            let offset = Point::new(DUPLICATE_OFFSET, DUPLICATE_OFFSET);
            let by = keep_visible(offset, &new_ones, &self.kept());
            if by == Point::default() {
                break;
            }
            shift(&mut new_ones, by);
        }
        self.add(new_ones);
    }

    /// Puts these on top, and selects them, to be moved where they belong.
    fn add(&mut self, new: Vec<(usize, Object)>) {
        self.tool = Tool::Select;
        let objects = &mut self.document.objects;
        let first = objects.len();
        objects.extend(new.into_iter().map(|(_, object)| object));
        self.selected = (first..objects.len()).collect();
        self.record(Kind::Single);
    }

    /// Moves the selected objects by this many pixels, or the frame of the crop
    /// being chosen.
    pub fn nudge(&mut self, x: f32, y: f32) {
        if let Some(frame) = &self.cropping {
            self.cropping = Some(crop::drag(frame, (0, 0), Point::new(x, y), &self.area));
            return;
        }
        self.finish();
        let before: Vec<(usize, Object)> = self
            .selected
            .iter()
            .map(|&i| (i, self.document.objects[i].clone()))
            .collect();
        let by = keep_visible(Point::new(x, y), &before, &self.kept());
        for (i, _) in before {
            self.document.objects[i].translate(by);
        }
        self.record(Kind::Nudge);
    }

    /// Moves the selected objects one place up in the order.
    pub fn bring_forward(&mut self) {
        self.finish();
        for i in (1..self.document.objects.len()).rev() {
            self.swap_up(i - 1, i - 1);
        }
        self.record(Kind::Single);
    }

    /// Moves the selected objects one place down in the order.
    pub fn send_backward(&mut self) {
        self.finish();
        for i in 1..self.document.objects.len() {
            self.swap_up(i, i - 1);
        }
        self.record(Kind::Single);
    }

    /// Swaps the objects at `lower` and the place above it, if `selected`
    /// is and the other one isn't.
    fn swap_up(&mut self, selected: usize, lower: usize) {
        let other = if selected == lower { lower + 1 } else { lower };
        if self.selected.contains(&selected) && !self.selected.contains(&other) {
            self.document.objects.swap(selected, other);
            self.selected.remove(&selected);
            self.selected.insert(other);
        }
    }

    /// Moves the selected objects above all others.
    pub fn bring_to_front(&mut self) {
        self.reorder(true);
    }

    /// Moves the selected objects below all others.
    pub fn send_to_back(&mut self) {
        self.reorder(false);
    }

    fn reorder(&mut self, front: bool) {
        self.finish();
        let objects = std::mem::take(&mut self.document.objects);
        let (chosen, others): (Vec<_>, Vec<_>) = objects
            .into_iter()
            .enumerate()
            .partition(|(i, _)| self.selected.contains(i));
        let count = chosen.len();
        let first = if front { others.len() } else { 0 };
        let (below, above) = if front {
            (others, chosen)
        } else {
            (chosen, others)
        };
        self.document.objects = below.into_iter().chain(above).map(|(_, o)| o).collect();
        self.selected = (first..first + count).collect();
        self.record(Kind::Single);
    }
}

/// How long an object is, or its longer side.
fn length(object: &Object) -> f32 {
    match &object.shape {
        Shape::Arrow { from, to, .. } => from.distance(*to),
        Shape::Box { rect, .. } | Shape::Pixelate { rect, .. } => rect.width().max(rect.height()),
        Shape::Text(text) => text.frame().width(),
        Shape::Freehand(line) => line.frame().width().max(line.frame().height()),
        Shape::Unknown => 0.0,
    }
}

fn shift(objects: &mut [(usize, Object)], by: Point) {
    for (_, object) in objects {
        object.translate(by);
    }
}

/// How far to move these objects so that they are on the screenshot, if the
/// middle of them isn't. If they don't fit, their top left is.
fn bring_inside(objects: &[(usize, Object)], area: &Rect) -> Point {
    let bounds = objects.iter().filter_map(|(_, o)| o.bounds());
    let Some(bounds) = bounds.reduce(|a, b| a.union(&b)) else {
        return Point::default();
    };
    let along = |min: f32, middle: f32, max: f32, from: f32, to: f32| {
        if (from..=to).contains(&middle) {
            0.0
        } else {
            (to - max).min(0.0).max(from - min).round()
        }
    };
    let middle = bounds.center();
    Point::new(
        along(bounds.min.x, middle.x, bounds.max.x, area.min.x, area.max.x),
        along(bounds.min.y, middle.y, bounds.max.y, area.min.y, area.max.y),
    )
}

/// `by`, or as much of it as leaves some of these objects on the screenshot.
fn keep_visible(by: Point, objects: &[(usize, Object)], area: &Rect) -> Point {
    let bounds = objects.iter().filter_map(|(_, o)| o.bounds());
    let Some(bounds) = bounds.reduce(|a, b| a.union(&b)) else {
        return by;
    };
    let limit = |by: f32, min: f32, max: f32, from: f32, to: f32| {
        // Zero is always allowed, wherever they are now.
        let least = (from + KEEP_VISIBLE - max).ceil().min(0.0);
        let most = (to - KEEP_VISIBLE - min).floor().max(0.0);
        by.clamp(least, most)
    };
    Point::new(
        limit(by.x, bounds.min.x, bounds.max.x, area.min.x, area.max.x),
        limit(by.y, bounds.min.y, bounds.max.y, area.min.y, area.max.y),
    )
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // of whole numbers
mod tests {
    use super::*;

    const REACH: f32 = 4.0;
    const SLOP: f32 = 3.0;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    fn editor() -> Editor {
        Editor::new(Document::default(), 800, 600)
    }

    fn drag(e: &mut Editor, from: Point, to: Point, add: bool) {
        e.pointer_down(from, add, REACH, SLOP);
        e.pointer_move((from + to) * 0.5, false);
        e.pointer_move(to, false);
        e.pointer_up();
    }

    fn click(e: &mut Editor, at: Point, add: bool) {
        e.pointer_down(at, add, REACH, SLOP);
        e.pointer_up();
    }

    fn draw(e: &mut Editor, tool: Tool, from: Point, to: Point) {
        e.tool = tool;
        drag(e, from, to, false);
        e.tool = Tool::Select;
    }

    /// An arrow at the top and two boxes, side by side.
    fn three() -> Editor {
        let mut e = editor();
        draw(&mut e, Tool::Arrow, p(100.0, 50.0), p(300.0, 50.0));
        draw(&mut e, Tool::Box, p(100.0, 100.0), p(200.0, 200.0));
        draw(&mut e, Tool::Box, p(300.0, 100.0), p(400.0, 200.0));
        e.cancel();
        e
    }

    fn rect(o: &Object) -> Rect {
        match o.shape {
            Shape::Box { rect, .. } | Shape::Pixelate { rect, .. } => rect,
            _ => panic!("not a box: {o:?}"),
        }
    }

    fn selected(e: &Editor) -> Vec<usize> {
        e.selected.iter().copied().collect()
    }

    #[test]
    fn drawing_makes_one_selected_object() {
        let mut e = editor();
        e.choose(Tool::Box);
        drag(&mut e, p(50.4, 60.6), p(10.0, 20.0), false);
        assert_eq!(e.objects().len(), 1);
        assert_eq!(
            rect(&e.objects()[0]),
            Rect::from_corners(p(10.0, 20.0), p(50.0, 61.0))
        );
        assert_eq!(selected(&e), [0]);
        // A click draws nothing, but lets go of it.
        click(&mut e, p(100.0, 100.0), false);
        assert_eq!(e.objects().len(), 1);
        assert!(!e.has_selection() && e.tool == Tool::Box);
    }

    #[test]
    fn a_crop_is_chosen_changed_and_undone() {
        let mut e = three();
        let whole = Rect::from_corners(p(0.0, 0.0), p(800.0, 600.0));
        e.choose(Tool::Crop);
        assert_eq!(e.cropping(), Some(whole));
        assert!(e.is_uncropped() && !e.has_selection());
        // A click does nothing.
        click(&mut e, p(90.0, 90.0), false);
        assert_eq!(e.cropping(), Some(whole));
        // Inside, it draws a frame; nothing is cropped before it is let go.
        e.pointer_down(p(90.0, 90.0), false, REACH, SLOP);
        e.pointer_move(p(250.4, 300.0), false);
        let first = Rect::from_corners(p(90.0, 90.0), p(250.0, 300.0));
        assert_eq!(e.cropping(), Some(first));
        assert_eq!((e.crop(), e.shown()), (None, whole));
        e.pointer_up();
        assert_eq!((e.crop().map(Crop::rect), e.shown()), (Some(first), first));
        assert_eq!((e.tool, e.cropping()), (Tool::Select, None));

        // Again, it starts with that, and can be made larger.
        e.choose(Tool::Crop);
        assert_eq!((e.cropping(), e.shown()), (Some(first), whole));
        assert_eq!(
            e.hover(p(250.0, 200.0), REACH),
            Hover::Handle(Handle::Side(1, 0))
        );
        drag(&mut e, p(250.0, 200.0), p(350.0, 200.0), false);
        let wider = Rect::from_corners(first.min, p(350.0, 300.0));
        assert_eq!((e.cropping(), e.shown()), (None, wider));
        // The arrow keys only move it, as more of them may follow.
        e.choose(Tool::Crop);
        e.nudge(-9.0, 10.0);
        let second = Rect::from_corners(p(81.0, 100.0), p(341.0, 310.0));
        assert_eq!(e.cropping(), Some(second));
        click(&mut e, p(150.0, 150.0), false);
        assert_eq!((e.cropping(), e.shown()), (Some(second), whole));
        e.choose(Tool::Arrow);
        assert_eq!((e.shown(), e.tool), (second, Tool::Arrow));

        e.undo();
        assert_eq!(e.shown(), wider);
        e.undo();
        assert_eq!(e.shown(), first);
        e.undo();
        assert_eq!(e.shown(), whole);
        e.redo();
        assert_eq!(e.shown(), first);

        // Cancelled, or taken back before it was made.
        e.choose(Tool::Crop);
        e.nudge(5.0, 0.0);
        assert!(e.cancel());
        assert_eq!((e.shown(), e.tool), (first, Tool::Select));
        e.choose(Tool::Crop);
        e.nudge(5.0, 0.0);
        e.undo();
        assert_eq!((e.cropping(), e.tool), (Some(first), Tool::Crop));
        // Then what was done before.
        e.undo();
        assert_eq!((e.cropping(), e.document().crop), (Some(whole), None));
        e.redo();
        e.uncrop();
        assert_eq!((e.document().crop, e.shown()), (None, whole));
        assert_eq!((e.cropping(), e.tool), (None, Tool::Select));
        assert_eq!(e.objects().len(), 3);
    }

    #[test]
    fn a_crop_being_dragged_can_be_left() {
        let mut e = editor();
        let whole = e.shown();
        e.choose(Tool::Crop);
        // Esc, and then the button comes up.
        e.pointer_down(p(90.0, 90.0), false, REACH, SLOP);
        e.pointer_move(p(250.0, 300.0), false);
        assert!(e.cancel());
        e.pointer_up();
        assert_eq!((e.cropping(), e.crop()), (Some(whole), None));
        // Back to where it was: nothing to crop.
        drag(&mut e, p(0.0, 200.0), p(-50.0, 200.0), false);
        assert_eq!((e.cropping(), e.crop()), (Some(whole), None));
        // All of it again, before anything was cropped.
        e.nudge(5.0, 0.0);
        e.uncrop();
        assert_eq!((e.cropping(), e.tool), (Some(whole), Tool::Crop));
        assert!(!e.can_undo());
    }

    #[test]
    fn what_was_cut_off_is_left_alone() {
        let mut e = three();
        // Only the first box is in it, and all stay where they are.
        let before = e.objects().to_vec();
        e.choose(Tool::Crop);
        drag(&mut e, p(90.0, 90.0), p(250.0, 300.0), false);
        assert_eq!(e.objects(), before);
        click(&mut e, p(300.0, 150.0), false);
        assert!(!e.has_selection());
        drag(&mut e, p(95.0, 95.0), p(700.0, 500.0), false);
        assert_eq!(selected(&e), [1]);
        e.select_all();
        assert_eq!(selected(&e), [1]);
        // It can't be moved out of sight.
        e.nudge(999.0, -999.0);
        assert_eq!(rect(&e.objects()[1]).min, p(244.0, -4.0));
    }

    #[test]
    fn a_crop_larger_than_the_screenshot_is_no_crop() {
        let mut document = Document::default();
        document.crop = Some(Crop {
            x: 0,
            y: 0,
            width: 900,
            height: 900,
        });
        let e = Editor::new(document.clone(), 800, 600);
        assert_eq!((e.crop(), e.document()), (None, &document));
        assert_eq!(e.shown().max, p(800.0, 600.0));
    }

    #[test]
    fn the_tool_stays_to_draw_more() {
        let mut e = editor();
        e.choose(Tool::Arrow);
        drag(&mut e, p(100.0, 100.0), p(200.0, 100.0), false);
        // Also across what is there.
        drag(&mut e, p(150.0, 100.0), p(150.0, 300.0), false);
        assert_eq!(e.objects().len(), 2);
        assert_eq!(selected(&e), [1]);
        assert_eq!(e.tool, Tool::Arrow);
        // What was drawn last can be changed by its handles.
        let tip = p(150.0, 300.0);
        assert_eq!(e.hover(tip, REACH), Hover::Handle(Handle::To));
        assert_eq!(e.hover(p(150.0, 200.0), REACH), Hover::Nothing);
        drag(&mut e, tip, p(250.0, 300.0), false);
        assert_eq!(e.objects().len(), 2);
        assert!(matches!(e.objects()[1].shape, Shape::Arrow { to, .. } if to == p(250.0, 300.0)));
        // Undoing that keeps it at hand.
        e.undo();
        assert_eq!(selected(&e), [1]);
        assert_eq!(e.handles()[1].1, tip);
        // Esc puts the tool away, then lets go.
        e.cancel();
        assert!(e.has_selection() && e.tool == Tool::Select);
        e.cancel();
        assert!(!e.has_selection());
    }

    #[test]
    fn the_text_tool_stays_to_write_more() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "one");
        // While typing, a click elsewhere only ends that.
        click(&mut e, p(100.0, 300.0), false);
        assert!(!e.is_typing() && e.tool == Tool::Text);
        assert_eq!(e.objects().len(), 1);
        click(&mut e, p(100.0, 300.0), false);
        assert!(e.is_typing());
        e.insert("two");
        assert_eq!(text(&e, 1).as_str(), "two");
        // Undoing what is typed goes on typing.
        e.undo();
        assert!(e.is_typing() && e.has_selection());
    }

    /// The places a line drawn by hand goes through.
    fn points(e: &Editor, i: usize) -> Vec<Point> {
        match &e.objects()[i].shape {
            Shape::Freehand(line) => line.points().to_vec(),
            other => panic!("not drawn by hand: {other:?}"),
        }
    }

    #[test]
    fn drawing_by_hand_follows_the_pointer() {
        let mut e = editor();
        e.choose(Tool::Freehand);
        e.pointer_down(p(100.0, 100.0), false, REACH, SLOP);
        for to in [p(120.0, 110.0), p(121.0, 110.0), p(140.0, 90.0)] {
            e.pointer_move(to, false);
        }
        assert!(e.is_unfinished() && e.handles().is_empty());
        e.pointer_up();
        // The small step in between didn't stay.
        let first = [p(100.0, 100.0), p(120.0, 110.0), p(140.0, 90.0)];
        assert_eq!(points(&e, 0), first);
        // The next one can start right where that has its handles.
        assert!(!e.has_selection() && e.tool == Tool::Freehand);
        drag(&mut e, p(140.0, 90.0), p(160.0, 150.0), false);
        assert_eq!(e.objects().len(), 2);
        assert_eq!(points(&e, 0), first);
        // A click makes a dot, as on an i.
        click(&mut e, p(200.0, 200.0), false);
        assert_eq!(points(&e, 2), [p(200.0, 200.0)]);
        // But not beside the screenshot.
        click(&mut e, p(-50.0, 200.0), false);
        assert_eq!(e.objects().len(), 3);
        there_and_back(&mut e, 3);
        // Esc takes back the line being drawn, then puts the pen away.
        e.pointer_down(p(10.0, 10.0), false, REACH, SLOP);
        e.pointer_move(p(90.0, 90.0), false);
        e.cancel();
        assert!(e.objects().len() == 3 && e.tool == Tool::Freehand);
        e.cancel();
        assert_eq!(e.tool, Tool::Select);
    }

    #[test]
    fn what_was_drawn_by_hand_can_be_moved_and_stretched() {
        let mut e = editor();
        e.choose(Tool::Freehand);
        e.pointer_down(p(100.0, 100.0), false, REACH, SLOP);
        for to in [p(150.0, 100.0), p(200.0, 150.0)] {
            e.pointer_move(to, false);
        }
        e.pointer_up();
        e.choose(Tool::Select);
        drag(&mut e, p(110.0, 100.0), p(120.0, 110.0), false);
        assert_eq!(
            points(&e, 0),
            [p(110.0, 110.0), p(160.0, 110.0), p(210.0, 160.0)]
        );
        assert_eq!(e.handles().len(), 8);
        // By a corner, then by a side past the opposite one.
        drag(&mut e, p(210.0, 160.0), p(310.0, 135.0), false);
        assert_eq!(
            points(&e, 0),
            [p(110.0, 110.0), p(210.0, 110.0), p(310.0, 135.0)]
        );
        drag(&mut e, p(310.0, 122.0), p(60.0, 122.0), false);
        assert_eq!(
            points(&e, 0),
            [p(110.0, 110.0), p(85.0, 110.0), p(60.0, 135.0)]
        );
        // With Shift it keeps its proportions.
        e.pointer_down(p(110.0, 135.0), false, REACH, SLOP);
        e.pointer_move(p(160.0, 135.0), true);
        e.pointer_up();
        assert_eq!(
            points(&e, 0),
            [p(160.0, 110.0), p(110.0, 110.0), p(60.0, 160.0)]
        );
        // Pressed flat, it can still be stretched again.
        drag(&mut e, p(160.0, 160.0), p(60.0, 110.0), false);
        assert_eq!(
            points(&e, 0),
            [p(61.0, 110.0), p(60.5, 110.0), p(60.0, 111.0)]
        );
        // A dot can only be moved.
        e.choose(Tool::Freehand);
        click(&mut e, p(300.0, 300.0), false);
        e.choose(Tool::Select);
        drag(&mut e, p(300.0, 300.0), p(320.0, 300.0), false);
        assert_eq!(points(&e, 1), [p(320.0, 300.0)]);
        assert!(e.handles().is_empty());
    }

    #[test]
    fn copies_can_be_moved_right_away() {
        let mut e = editor();
        e.choose(Tool::Box);
        drag(&mut e, p(100.0, 100.0), p(200.0, 200.0), false);
        e.duplicate();
        assert_eq!(e.tool, Tool::Select);
        drag(&mut e, p(116.0, 140.0), p(316.0, 140.0), false);
        assert_eq!(rect(&e.objects()[1]).min, p(316.0, 116.0));
    }

    #[test]
    fn clicks_select_what_is_under_them() {
        let mut e = three();
        click(&mut e, p(200.0, 52.0), false);
        assert_eq!(selected(&e), [0]);
        click(&mut e, p(100.0, 150.0), true);
        assert_eq!(selected(&e), [0, 1]);
        click(&mut e, p(200.0, 52.0), true);
        assert_eq!(selected(&e), [1]);
        // The inside of a box is not the box.
        click(&mut e, p(150.0, 150.0), false);
        assert!(!e.has_selection());
        // One of several.
        e.select_all();
        click(&mut e, p(300.0, 150.0), false);
        assert_eq!(selected(&e), [2]);
    }

    #[test]
    fn a_marquee_selects_what_it_meets() {
        let mut e = three();
        drag(&mut e, p(150.0, 150.0), p(350.0, 160.0), false);
        assert_eq!(selected(&e), [1, 2]);
        drag(&mut e, p(180.0, 30.0), p(190.0, 70.0), true);
        assert_eq!(selected(&e), [0, 1, 2]);
        // Within a box is not on it.
        drag(&mut e, p(120.0, 120.0), p(180.0, 180.0), false);
        assert!(!e.has_selection());
        assert_eq!(e.marquee(), None);
    }

    #[test]
    fn dragging_moves_the_whole_selection_by_whole_pixels() {
        let mut e = three();
        let before = e.objects().to_vec();
        e.select_all();
        drag(&mut e, p(100.0, 150.0), p(110.6, 141.2), false);
        assert_eq!(selected(&e), [0, 1, 2]);
        for (old, new) in before.iter().zip(e.objects()) {
            let mut moved = old.clone();
            moved.translate(p(11.0, -9.0));
            assert_eq!(*new, moved);
        }
        // An unsteady click moves nothing.
        let before = e.objects().to_vec();
        drag(&mut e, p(111.0, 150.0), p(112.0, 151.0), false);
        assert_eq!(e.objects(), before);
    }

    #[test]
    fn copied_objects_are_pasted_beside_the_originals() {
        let mut e = three();
        assert_eq!(e.copy(), None);
        click(&mut e, p(100.0, 150.0), false);
        let copied = e.copy().expect("a selection");
        for i in 1..=3_u8 {
            e.paste(&copied);
            let by = f32::from(i) * DUPLICATE_OFFSET;
            let mut expected = e.objects()[1].clone();
            expected.translate(p(by, by));
            assert_eq!(*e.objects().last().expect("objects"), expected);
            assert_eq!(selected(&e), [2 + usize::from(i)]);
        }
        e.undo();
        assert_eq!(e.objects().len(), 5);
        // Several keep their order and how they are placed.
        let mut e = three();
        drag(&mut e, p(150.0, 150.0), p(350.0, 160.0), false);
        e.paste(&e.copy().expect("a selection"));
        assert_eq!(selected(&e), [3, 4]);
        assert_eq!(rect(&e.objects()[3]).min, p(116.0, 116.0));
        assert_eq!(rect(&e.objects()[4]).min, p(316.0, 116.0));
    }

    #[test]
    fn pastes_into_another_screenshot() {
        let mut e = three();
        click(&mut e, p(300.0, 150.0), false);
        let copied = e.copy().expect("a selection");
        let original = e.objects()[2].clone();
        let mut same = editor();
        same.tool = Tool::Arrow;
        same.paste(&copied);
        assert_eq!(same.objects(), [original]);
        assert_eq!(same.tool, Tool::Select);
        // Smaller, so that it would be out of sight.
        let mut small = Editor::new(Document::default(), 200, 120);
        for _ in 0..50 {
            small.paste(&copied);
        }
        for object in small.objects() {
            let bounds = object.bounds().expect("bounds");
            assert!(bounds.min.x <= 192.0 && bounds.min.y <= 112.0, "{bounds:?}");
        }
        assert!(small.objects()[0].bounds().expect("bounds").max.x <= 200.0);
    }

    #[test]
    fn pastes_only_copied_objects() {
        let mut e = three();
        let before = e.objects().to_vec();
        for text in [
            "",
            "hello",
            "[1]",
            r#"{"version": 1, "objects": []}"#,
            r#"{"pixelpouch": "annotations", "version": 1, "objects": []}"#,
            r#"{"pixelpouch": "annotations", "version": 1, "objects": [{"type": "new"}]}"#,
            r#"{"pixelpouch": "annotations", "version": 99, "objects": [{"type": "box"}]}"#,
        ] {
            e.paste(text);
            assert_eq!(e.objects(), before, "{text}");
        }
    }

    #[test]
    fn pasting_while_typing_types() {
        let mut e = editor();
        e.tool = Tool::Text;
        click(&mut e, p(100.0, 100.0), false);
        e.paste("one ");
        e.finish();
        e.select_all();
        e.nudge(1.0, 0.0);
        let copied = e.copy().expect("a selection");
        e.confirm();
        e.paste(&copied);
        assert_eq!(e.document().text().as_deref(), Some("one one "));
        let mut boxes = three();
        click(&mut boxes, p(100.0, 150.0), false);
        e.paste(&boxes.copy().expect("a selection"));
        assert_eq!(e.document().text().as_deref(), Some("one one "));
        assert_eq!(e.objects().len(), 1);
    }

    #[test]
    fn selecting_all_selects_the_screenshot_as_a_whole() {
        let mut e = three();
        e.select_all();
        assert!(e.is_whole_selected());
        assert_eq!(selected(&e), [0, 1, 2]);
        // It is the image that is copied then.
        assert_eq!(e.copy(), None);
        // One of them again.
        click(&mut e, p(300.0, 150.0), false);
        assert!(!e.is_whole_selected());
        assert!(e.copy().is_some());
        // Also with nothing on it.
        let mut e = editor();
        e.select_all();
        assert!(e.is_whole_selected());
        assert!(e.cancel());
        assert!(!e.is_whole_selected());
        assert!(!e.cancel());
    }

    #[test]
    fn handles_resize() {
        let mut e = three();
        click(&mut e, p(100.0, 150.0), false);
        assert_eq!(e.handles().len(), 8);
        // Grabbed a little beside the corner; it doesn't jump.
        drag(&mut e, p(201.0, 201.0), p(251.0, 221.0), false);
        assert_eq!(
            rect(&e.objects()[1]),
            Rect::from_corners(p(100.0, 100.0), p(250.0, 220.0))
        );
        // A side moves in one direction, and may pass the other.
        drag(&mut e, p(100.0, 160.0), p(280.0, 300.0), false);
        assert_eq!(
            rect(&e.objects()[1]),
            Rect::from_corners(p(250.0, 100.0), p(280.0, 220.0))
        );
        click(&mut e, p(200.0, 50.0), false);
        drag(&mut e, p(300.0, 50.0), p(320.0, 90.0), false);
        assert_eq!(
            e.objects()[0].shape,
            Shape::Arrow {
                from: p(100.0, 50.0),
                to: p(320.0, 90.0),
                ends: Ends::default(),
            }
        );
    }

    #[test]
    fn shift_keeps_arrows_to_steps_of_45_degrees() {
        let ends = |e: &Editor| match e.objects()[0].shape {
            Shape::Arrow { from, to, .. } => (from, to),
            _ => panic!("not an arrow"),
        };
        let start = p(100.0, 100.0);
        for (to, snapped) in [
            (p(200.0, 130.0), p(200.0, 100.0)),
            (p(200.0, 151.0), p(176.0, 176.0)),
            (p(40.0, 171.0), p(34.0, 166.0)),
            (p(90.0, 20.0), p(100.0, 20.0)),
        ] {
            let mut e = editor();
            e.tool = Tool::Arrow;
            e.pointer_down(start, true, REACH, SLOP);
            e.pointer_move(to, true);
            assert_eq!(ends(&e), (start, snapped));
            // Letting go of Shift follows the pointer again.
            e.pointer_move(to, false);
            assert_eq!(ends(&e), (start, to));
            e.pointer_up();
            // Either end turns about the other one.
            e.pointer_down(start, true, REACH, SLOP);
            e.pointer_move(to + p(3.0, 50.0), true);
            assert_eq!(ends(&e), (to + p(0.0, 50.0), to));
        }
    }

    #[test]
    fn a_style_goes_to_the_selection_and_to_new_objects() {
        let blue = Color {
            r: 0,
            g: 0,
            b: 255,
            a: 255,
        };
        let open = Ends {
            head: crate::Head::Open,
            double: true,
        };
        let mut e = three();
        let before = e.objects().to_vec();
        e.selected = BTreeSet::from([0, 1]);
        assert_eq!(e.subject().as_ref(), Some(&before[0]));
        e.restyle(Change::Color(blue));
        e.restyle(Change::Width(9.0));
        e.restyle(Change::Ends(open));
        let style = Style {
            color: blue,
            width: 9.0,
        };
        assert_eq!(e.objects()[0].style, style);
        assert_eq!(e.objects()[1].style, style);
        assert_eq!(e.objects()[2], before[2]);
        // The looks of an object are shown while that is selected.
        e.selected = BTreeSet::from([2]);
        assert_eq!(e.subject().as_ref(), Some(&before[2]));
        draw(&mut e, Tool::Arrow, p(10.0, 10.0), p(90.0, 10.0));
        let new = &e.objects()[3];
        assert_eq!(new.style, style);
        assert!(matches!(new.shape, Shape::Arrow { ends, .. } if ends == open));
    }

    #[test]
    fn shift_makes_squares() {
        let mut e = editor();
        for tool in [Tool::Box, Tool::Ellipse, Tool::Highlight, Tool::Pixelate] {
            e.tool = tool;
            e.pointer_down(p(100.0, 100.0), true, REACH, SLOP);
            e.pointer_move(p(60.0, 170.0), true);
            let drawn = rect(e.objects().last().expect("drawn"));
            assert_eq!(drawn, Rect::from_corners(p(30.0, 100.0), p(100.0, 170.0)));
            e.pointer_up();
            // By a corner, about the opposite one.
            e.pointer_down(p(30.0, 170.0), true, REACH, SLOP);
            e.pointer_move(p(80.0, 110.0), true);
            let drawn = rect(e.objects().last().expect("drawn"));
            assert_eq!(drawn, Rect::from_corners(p(80.0, 100.0), p(100.0, 120.0)));
            // A side alone can't.
            e.cancel();
            e.pointer_down(p(100.0, 135.0), true, REACH, SLOP);
            e.pointer_move(p(150.0, 300.0), true);
            let drawn = rect(e.objects().last().expect("drawn"));
            assert_eq!(drawn, Rect::from_corners(p(30.0, 100.0), p(150.0, 170.0)));
            e.delete();
        }
    }

    #[test]
    fn choosing_a_tool_shows_what_it_draws() {
        let mut e = editor();
        draw(&mut e, Tool::Highlight, p(10.0, 10.0), p(90.0, 90.0));
        let before = e.objects().to_vec();
        e.choose(Tool::Ellipse);
        let subject = e.subject().expect("an ellipse");
        assert!(matches!(subject.shape, Shape::Box { look, .. } if look.ellipse && look.outline));
        e.restyle(Change::Width(11.0));
        assert_eq!(e.objects(), before);
        assert_eq!(e.subject().map(|o| o.style.width), Some(11.0));
    }

    #[test]
    fn a_box_is_never_without_line_and_fill() {
        let look = |e: &Editor| match e.objects()[0].shape {
            Shape::Box { look, .. } => look,
            _ => panic!("not a box"),
        };
        let mut e = editor();
        let blue = Color {
            r: 0,
            g: 0,
            b: 255,
            a: 99,
        };
        draw(&mut e, Tool::Box, p(10.0, 10.0), p(90.0, 90.0));
        e.restyle(Change::Outline(false));
        assert!(look(&e).outline);
        e.restyle(Change::Fill(Some(blue)));
        e.restyle(Change::Outline(false));
        assert!(!look(&e).outline);
        e.restyle(Change::Fill(None));
        assert_eq!(look(&e), Look::default());
    }

    #[test]
    fn highlights_have_a_colour_of_their_own() {
        let mut e = editor();
        let red = e.style().color;
        draw(&mut e, Tool::Highlight, p(10.0, 10.0), p(90.0, 90.0));
        let yellow = main_color(&e.objects()[0]).expect("colour");
        assert!(yellow != red && yellow.a < 255);
        let green = Color {
            r: 0,
            g: 200,
            ..yellow
        };
        e.restyle(Change::Color(green));
        assert_eq!(main_color(&e.objects()[0]), Some(green));
        draw(&mut e, Tool::Highlight, p(10.0, 110.0), p(90.0, 190.0));
        assert_eq!(main_color(&e.objects()[1]), Some(green));
        draw(&mut e, Tool::Box, p(110.0, 110.0), p(190.0, 190.0));
        assert_eq!(main_color(&e.objects()[2]), Some(red));
        assert!(matches!(e.objects()[2].shape, Shape::Box { look, .. } if look == Look::default()));
    }

    #[test]
    fn escape_undoes_the_drag_then_lets_go() {
        let mut e = three();
        let before = e.objects().to_vec();
        click(&mut e, p(100.0, 150.0), false);
        e.pointer_down(p(100.0, 150.0), false, REACH, SLOP);
        e.pointer_move(p(300.0, 300.0), false);
        assert_ne!(e.objects(), before);
        assert!(e.cancel());
        assert_eq!(e.objects(), before);
        assert_eq!(selected(&e), [1]);
        assert!(e.cancel());
        assert!(!e.has_selection());
        assert!(!e.cancel());
        e.tool = Tool::Box;
        e.pointer_down(p(1.0, 1.0), false, REACH, SLOP);
        e.pointer_move(p(90.0, 90.0), false);
        assert!(e.cancel());
        assert_eq!(e.objects(), before);
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn reordering_keeps_the_selection_and_its_order() {
        let mut e = three();
        draw(&mut e, Tool::Box, p(500.0, 100.0), p(600.0, 200.0));
        let [a, b, c, d] = <[Object; 4]>::try_from(e.objects().to_vec()).expect("four");
        let order = |all: [&Object; 4]| all.map(Clone::clone).to_vec();
        e.selected = BTreeSet::from([0, 1]);
        e.bring_forward();
        assert_eq!(e.objects(), order([&c, &a, &b, &d]));
        assert_eq!(selected(&e), [1, 2]);
        e.bring_forward();
        e.bring_forward();
        assert_eq!(e.objects(), order([&c, &d, &a, &b]));
        e.send_backward();
        assert_eq!(e.objects(), order([&c, &a, &b, &d]));
        e.bring_to_front();
        assert_eq!(e.objects(), order([&c, &d, &a, &b]));
        assert_eq!(selected(&e), [2, 3]);
        e.send_to_back();
        assert_eq!(e.objects(), order([&a, &b, &c, &d]));
        assert_eq!(selected(&e), [0, 1]);
        e.send_backward();
        assert_eq!(e.objects(), order([&a, &b, &c, &d]));
    }

    #[test]
    fn delete_and_duplicate_take_the_selection() {
        let mut e = three();
        let before = e.objects().to_vec();
        e.selected = BTreeSet::from([0, 2]);
        e.duplicate();
        assert_eq!(e.objects().len(), 5);
        assert_eq!(selected(&e), [3, 4]);
        assert_eq!(
            rect(&e.objects()[4]),
            Rect::from_corners(p(316.0, 116.0), p(416.0, 216.0))
        );
        e.delete();
        assert_eq!(e.objects(), before);
        assert!(!e.has_selection());
        e.delete();
        assert_eq!(e.objects(), before);
    }

    #[test]
    fn things_can_not_be_moved_out_of_sight() {
        let mut e = three();
        click(&mut e, p(100.0, 150.0), false);
        for _ in 0..200 {
            e.nudge(10.0, 0.0);
        }
        let bounds = e.objects()[1].bounds().expect("bounds");
        assert!((bounds.min.x - (800.0 - KEEP_VISIBLE)).abs() < 1.0);
        e.nudge(-1.0, 0.0);
        assert!((e.objects()[1].bounds().expect("bounds").min.x - bounds.min.x + 1.0).abs() < 1e-3);
    }

    #[test]
    fn unknown_objects_are_left_alone() {
        let json = serde_json::json!({"version": 1, "objects": [{"type": "star"}]});
        let mut e = Editor::new(Document::from_json(json.clone()).expect("read"), 100, 100);
        e.select_all();
        e.delete();
        drag(&mut e, p(0.0, 0.0), p(100.0, 100.0), false);
        assert!(!e.has_selection());
        assert_eq!(e.document().to_json(), json);
    }

    /// A click with the text tool, and this typed.
    fn typed(e: &mut Editor, at: Point, text: &str) {
        e.choose(Tool::Text);
        click(e, at, false);
        e.insert(text);
    }

    fn text(e: &Editor, i: usize) -> &Text {
        match &e.objects()[i].shape {
            Shape::Text(text) => text,
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn a_click_places_text_to_type() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "");
        assert!(e.is_typing() && e.is_unfinished() && e.tool == Tool::Text);
        let caret = e.caret().expect("caret");
        assert!((caret.center().y - 100.0).abs() <= 1.0 && caret.min.x == 100.0);
        e.insert("one\n");
        e.insert("two");
        assert!(!e.is_unfinished());
        assert_eq!(text(&e, 0).as_str(), "one\ntwo");
        assert!(e.caret().expect("caret").min.y > caret.max.y - 2.0);
        // Esc ends typing, then puts the tool away, then lets go.
        e.cancel();
        assert!(!e.is_typing() && e.handles().len() == 6);
        e.cancel();
        assert!(e.has_selection() && e.tool == Tool::Select);
        e.cancel();
        assert!(!e.has_selection() && e.objects().len() == 1);
        // It is an object like others.
        drag(&mut e, p(105.0, 105.0), p(125.0, 115.0), false);
        assert_eq!(text(&e, 0).at().x, 120.0);
        e.delete();
        assert!(e.objects().is_empty());
    }

    #[test]
    fn text_left_blank_is_removed() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), " \n");
        assert!(e.is_unfinished());
        click(&mut e, p(300.0, 300.0), false);
        assert!(e.objects().is_empty() && !e.is_typing() && !e.has_selection());
        typed(&mut e, p(100.0, 100.0), "x");
        e.erase(Step::Previous);
        e.choose(Tool::Box);
        assert!(e.objects().is_empty());
    }

    #[test]
    fn text_is_changed_by_double_click_enter_or_the_tool() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "good morning");
        click(&mut e, p(400.0, 400.0), false);
        assert!(!e.is_typing());
        e.choose(Tool::Select);
        let at = p(105.0, 100.0);
        click(&mut e, at, false);
        assert!(!e.is_typing());
        e.double_click(at, REACH);
        assert!(e.is_typing());
        e.double_click(at, REACH);
        assert_eq!(e.selected_text(), "good");
        e.insert("nice");
        assert_eq!(text(&e, 0).as_str(), "nice morning");
        e.finish();
        e.confirm();
        e.insert("!");
        e.choose(Tool::Text);
        click(&mut e, at, false);
        assert_eq!(e.objects().len(), 1);
        e.go(Step::End, false);
        e.insert("!");
        assert_eq!(text(&e, 0).as_str(), "nice morning!!");
        // Dragging in it selects.
        e.pointer_down(p(0.0, 100.0), false, REACH, SLOP);
        e.edit_text_at(at, REACH);
        drag(&mut e, p(101.0, 100.0), p(700.0, 100.0), false);
        assert_eq!(e.selected_text(), "nice morning!!");
    }

    #[test]
    fn text_handles_change_its_size_and_width() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "some words in a row");
        e.finish();
        let before = text(&e, 0).clone();
        let frame = before.frame();
        // The right side: lines are broken there, and it isn't larger.
        let right = p(frame.max.x, frame.center().y);
        drag(&mut e, right, right - p(60.0, 0.0), false);
        let narrow = text(&e, 0).frame();
        assert!(narrow.width() <= frame.width() - 60.0 && narrow.height() > frame.height());
        assert_eq!(narrow.min, frame.min);
        drag(
            &mut e,
            p(narrow.max.x, narrow.center().y),
            right + p(9.0, 0.0),
            false,
        );
        assert_eq!(text(&e, 0).frame(), frame);
        // A corner, with the opposite one staying.
        drag(
            &mut e,
            frame.min,
            frame.min - (frame.max - frame.min),
            false,
        );
        let large = text(&e, 0);
        assert_eq!(large.look().size, before.look().size * 2.0);
        assert_eq!(large.frame().max, frame.max);
    }

    #[test]
    fn text_is_restyled_while_typing() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "a");
        e.restyle(Change::Size(40.0));
        e.restyle(Change::Bold(true));
        let black = Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        };
        e.restyle(Change::Background(Some(black)));
        assert!(e.is_typing());
        e.insert("b");
        let look = text(&e, 0).look();
        assert!(look.bold && look.size == 40.0 && look.background == Some(black));
        // New text looks the same.
        typed(&mut e, p(300.0, 300.0), "c");
        assert_eq!(text(&e, 1).look(), look);
    }

    /// Undoes `steps` steps, expecting exactly that many, and does them
    /// again.
    fn there_and_back(e: &mut Editor, steps: usize) {
        let after = e.objects().to_vec();
        let mut seen = vec![after.clone()];
        while e.can_undo() {
            e.undo();
            assert_ne!(Some(e.objects()), seen.last().map(Vec::as_slice));
            seen.push(e.objects().to_vec());
        }
        assert_eq!(seen.len() - 1, steps);
        e.undo();
        while let Some(objects) = seen.pop() {
            assert_eq!(e.objects(), objects);
            e.redo();
        }
        assert!(!e.can_redo());
        assert_eq!(e.objects(), after);
    }

    #[test]
    fn every_action_is_one_step_to_undo() {
        let mut e = three();
        let mut steps = 3;
        let mut check = |e: &mut Editor| {
            steps += 1;
            there_and_back(e, steps);
        };
        // Not by a handle.
        drag(&mut e, p(100.0, 130.0), p(120.0, 150.0), false);
        assert_eq!(rect(&e.objects()[1]).min, p(120.0, 120.0));
        check(&mut e);
        drag(&mut e, p(220.0, 220.0), p(250.0, 260.0), false);
        check(&mut e);
        e.duplicate();
        check(&mut e);
        e.nudge(5.0, 0.0);
        check(&mut e);
        e.send_backward();
        check(&mut e);
        e.bring_forward();
        check(&mut e);
        e.send_to_back();
        check(&mut e);
        e.bring_to_front();
        check(&mut e);
        e.select_all();
        e.restyle(Change::Width(17.0));
        check(&mut e);
        e.selected = BTreeSet::from([1, 2]);
        e.delete();
        check(&mut e);
        typed(&mut e, p(500.0, 500.0), "word");
        e.finish();
        steps += 1;
        there_and_back(&mut e, steps);
    }

    #[test]
    fn what_changes_nothing_is_no_step() {
        let mut e = three();
        e.undo();
        assert!(e.can_redo());
        // Nor does it take away what can be redone.
        click(&mut e, p(100.0, 150.0), false);
        e.restyle(Change::Width(e.style().width));
        e.bring_to_front();
        e.select_all();
        e.choose(Tool::Text);
        click(&mut e, p(500.0, 500.0), false);
        e.cancel();
        e.choose(Tool::Box);
        click(&mut e, p(500.0, 500.0), false);
        e.pointer_down(p(500.0, 500.0), false, REACH, SLOP);
        e.pointer_move(p(600.0, 600.0), false);
        e.cancel();
        assert!(e.can_redo());
        e.redo();
        there_and_back(&mut e, 3);
        // A change does.
        e.undo();
        e.select_all();
        e.nudge(1.0, 0.0);
        assert!(!e.can_redo());
    }

    #[test]
    fn a_drag_is_one_step() {
        let mut e = three();
        e.select_all();
        for width in [5.0, 6.0, 7.0] {
            e.restyle(Change::Width(width));
        }
        e.settle();
        there_and_back(&mut e, 4);
        e.select_all();
        for width in [8.0, 9.0] {
            e.restyle(Change::Width(width));
        }
        e.settle();
        e.nudge(1.0, 0.0);
        e.nudge(1.0, 0.0);
        there_and_back(&mut e, 6);
        // Dragged back to where it was.
        e.select_all();
        e.restyle(Change::Width(10.0));
        e.restyle(Change::Width(9.0));
        assert!(!e.can_redo());
        there_and_back(&mut e, 6);
    }

    #[test]
    fn undo_during_a_drag_takes_that_back() {
        let mut e = three();
        let before = e.objects().to_vec();
        click(&mut e, p(100.0, 150.0), false);
        e.pointer_down(p(100.0, 150.0), false, REACH, SLOP);
        e.pointer_move(p(300.0, 300.0), false);
        e.redo();
        assert_ne!(e.objects(), before);
        e.undo();
        assert_eq!(e.objects(), before);
        assert!(!e.is_busy());
        there_and_back(&mut e, 3);
    }

    #[test]
    fn undo_brings_the_selection_back() {
        let mut e = three();
        e.selected = BTreeSet::from([0, 2]);
        e.delete();
        e.undo();
        assert_eq!(selected(&e), [0, 2]);
        // Not while a tool shows what it draws.
        e.redo();
        e.choose(Tool::Arrow);
        e.undo();
        assert!(!e.has_selection() && e.tool == Tool::Arrow);
    }

    #[test]
    fn typing_is_undone_by_the_word() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "");
        for c in "one two".chars() {
            e.insert(&c.to_string());
        }
        e.insert(" pasted text");
        e.erase(Step::Previous);
        e.erase(Step::Previous);
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(text(&e, 0).as_str().to_owned());
            e.undo();
        }
        assert_eq!(
            seen,
            [
                "one two pasted te",
                "one two pasted text",
                "one two",
                "one "
            ]
        );
        // Still typing, in what is empty again.
        assert!(e.is_typing() && !e.can_undo());
        assert_eq!(text(&e, 0).as_str(), "");
        e.redo();
        e.insert("more");
        assert_eq!(text(&e, 0).as_str(), "one more");
        e.finish();
        // Afterwards, it doesn't start again.
        e.undo();
        assert_eq!(text(&e, 0).as_str(), "one ");
        assert!(!e.is_typing());
        e.undo();
        assert!(e.objects().is_empty() && !e.can_undo() && !e.has_selection());
        e.redo();
        e.redo();
        assert_eq!(text(&e, 0).as_str(), "one more");
        assert!(!e.is_typing());
    }

    #[test]
    fn moving_the_cursor_starts_a_new_step() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "");
        e.insert("a");
        e.insert("b");
        e.go(Step::Start, false);
        e.insert("c");
        assert_eq!(text(&e, 0).as_str(), "cab");
        e.undo();
        assert_eq!(text(&e, 0).as_str(), "ab");
        // Where it was before.
        e.insert("d");
        assert_eq!(text(&e, 0).as_str(), "dab");
    }

    #[test]
    fn text_emptied_and_removed_comes_back_in_one_step() {
        let mut e = three();
        typed(&mut e, p(500.0, 500.0), "word");
        e.finish();
        e.send_to_back();
        e.confirm();
        e.select_all_text();
        e.erase(Step::Previous);
        e.finish();
        assert_eq!(e.objects().len(), 3);
        e.undo();
        assert_eq!(text(&e, 0).as_str(), "word");
        e.redo();
        there_and_back(&mut e, 6);
    }

    #[test]
    fn what_was_composed_is_one_step() {
        let mut e = editor();
        typed(&mut e, p(100.0, 100.0), "a");
        for part in ["n", "ni", "你"] {
            e.compose(part);
        }
        e.insert("你");
        assert_eq!(text(&e, 0).as_str(), "a你");
        e.undo();
        assert_eq!(text(&e, 0).as_str(), "a");
        // Undone halfway, it goes away with the step before it.
        e.compose("ni");
        e.undo();
        assert_eq!(text(&e, 0).as_str(), "");
        e.redo();
        assert_eq!(text(&e, 0).as_str(), "a");
        // An accent belongs to its word.
        e.insert("b");
        e.compose("´");
        e.insert("é");
        e.insert("c");
        assert_eq!(text(&e, 0).as_str(), "abéc");
        e.undo();
        assert_eq!(text(&e, 0).as_str(), "a");
    }

    #[test]
    fn chosen_looks_go_to_the_next_screenshot() {
        let blue = Color {
            r: 0,
            g: 0,
            b: 255,
            a: 128,
        };
        let mut e = editor();
        let untouched = e.looks().clone();
        assert_eq!(untouched, AnnotationLooks::default());
        for (tool, changes) in [
            (
                Tool::Arrow,
                vec![
                    Change::Color(blue),
                    Change::Width(9.0),
                    Change::Ends(Ends {
                        head: Head::Open,
                        double: true,
                    }),
                ],
            ),
            (
                Tool::Box,
                vec![Change::Fill(Some(blue)), Change::Corner(12.0)],
            ),
            (Tool::Highlight, vec![Change::Color(blue)]),
            (Tool::Pixelate, vec![Change::Block(20.0)]),
            (
                Tool::Text,
                vec![
                    Change::Size(33.0),
                    Change::Bold(true),
                    Change::TextOutline(Some(blue)),
                    Change::Background(Some(blue)),
                ],
            ),
        ] {
            e.choose(tool);
            for change in changes {
                e.restyle(change);
            }
        }
        // Choosing looks for later is nothing to undo.
        assert!(!e.can_undo());
        let mut next = Editor::new(Document::default(), 4000, 3000);
        next.set_looks(e.looks().clone());
        for tool in [
            Tool::Arrow,
            Tool::Box,
            Tool::Highlight,
            Tool::Pixelate,
            Tool::Text,
        ] {
            e.choose(tool);
            next.choose(tool);
            assert_eq!(
                e.subject().map(|o| o.shape),
                next.subject().map(|o| o.shape)
            );
            assert_eq!(e.style(), next.style());
        }
        // What wasn't chosen still suits the size of the screenshot.
        next.set_looks(untouched);
        assert_eq!(next.style(), Style::for_size(4000, 3000));
    }
}
