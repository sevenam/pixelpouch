//! Text: how it is laid out, and what of it is where.
//!
//! The bundled font (Noto Sans, regular and bold) has Latin, Greek and
//! Cyrillic, so those look the same on every computer. Whatever it lacks,
//! such as Chinese, Arabic or emoji, comes from the fonts of the system,
//! which are only looked at once something needs them.

use std::borrow::Cow;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use cosmic_text::fontdb::{Database, Language, Source};
use cosmic_text::{
    Affinity, Attrs, AttrsList, Buffer, BufferLine, CacheKey, CacheKeyFlags, Command, Cursor,
    Family, FontSystem, LayoutGlyph, LayoutRun, LineEnding, Metrics, Shaping, SubpixelBin,
    SwashCache, SwashContent, Weight, Wrap,
};
use tiny_skia::{IntSize, LineJoin, Path, PathBuilder, Pixmap, Stroke};

use crate::document::Color;
use crate::geometry::{Point, Rect};
use crate::render::premultiply;

/// The font sizes to choose from, in pixels of the screenshot.
pub const SIZES: std::ops::RangeInclusive<f32> = 8.0..=200.0;

/// The bundled font goes by a name of its own, so that another version of it
/// among the system's fonts is never used instead.
const FAMILY: &str = "PixelPouch Sans";
static REGULAR: &[u8] = include_bytes!("../fonts/NotoSans-Regular.ttf");
static BOLD: &[u8] = include_bytes!("../fonts/NotoSans-Bold.ttf");

/// These are multiples of the font size. The baseline is that of the bundled
/// font, whatever others are in a line, so lines don't jump while typing.
const LINE_HEIGHT: f32 = 1.3;
const BASELINE: f32 = 1.04;
/// How far a background reaches around the text, and how round it is.
const PADDING: f32 = 0.2;
const CORNER: f32 = 0.15;
/// How wide an outline is.
const OUTLINE: f32 = 0.08;

/// How text looks, besides its colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lettering {
    /// Font size, in pixels of the screenshot.
    pub size: f32,
    pub bold: bool,
    /// The colour of a line around each letter.
    pub outline: Option<Color>,
    /// The colour of the box behind it all.
    pub background: Option<Color>,
}

impl Lettering {
    /// How far the background reaches around the text; 0 without one.
    pub(crate) fn padding(&self) -> f32 {
        self.background
            .map_or(0.0, |_| (self.size * PADDING).round())
    }

    /// How round the corners of the background are.
    pub(crate) fn corner(&self) -> f32 {
        self.size * CORNER
    }

    fn outline_width(&self) -> f32 {
        (self.size * OUTLINE).max(1.0)
    }
}

/// Some text on a screenshot.
#[derive(Debug, Clone)]
pub struct Text {
    /// Its top left corner, without the background.
    at: Point,
    string: String,
    look: Lettering,
    /// Lines longer than this are broken.
    wrap: Option<f32>,
    /// All of the above but `at`, laid out.
    laid: Arc<Laid>,
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
            && self.look == other.look
            && self.wrap == other.wrap
            && self.string == other.string
    }
}

/// A coloured glyph, such as an emoji.
pub(crate) struct Picture {
    /// Its top left corner.
    pub x: i32,
    pub y: i32,
    pub pixels: Pixmap,
}

/// Text ready to be drawn, relative to its top left corner.
pub(crate) struct Laid {
    buffer: Buffer,
    /// As wide as its longest line.
    size: Point,
    /// The outlines of its glyphs, and those of the line around them.
    pub letters: Option<Path>,
    pub outline: Option<Path>,
    pub pictures: Vec<Picture>,
    /// What all of these cover.
    ink: Option<Rect>,
}

impl std::fmt::Debug for Laid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Laid")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

struct Fonts {
    system: FontSystem,
    cache: SwashCache,
    /// Whether the system's fonts are among them.
    complete: bool,
}

static FONTS: LazyLock<Mutex<Fonts>> = LazyLock::new(|| {
    let mut bundled = Database::new();
    for font in [REGULAR, BOLD] {
        bundled.load_font_source(Source::Binary(Arc::new(font)));
    }
    let mut db = Database::new();
    for face in bundled.faces() {
        let mut face = face.clone();
        face.families = vec![(FAMILY.to_owned(), Language::English_UnitedStates)];
        db.push_face_info(face);
    }
    // Decides between Chinese and Japanese forms, for one.
    let locale = sys_locale::get_locale().unwrap_or_else(|| "en-US".to_owned());
    Mutex::new(Fonts {
        system: FontSystem::new_with_locale_and_db(locale, db),
        cache: SwashCache::new(),
        complete: false,
    })
});

/// What text may contain: no control characters but line breaks and tabs,
/// and just one kind of the former.
pub(crate) fn clean(text: &str) -> Cow<'_, str> {
    let is_break = |c| {
        matches!(
            c,
            '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    if !text.contains(|c: char| (c.is_control() && c != '\n' && c != '\t') || is_break(c)) {
        return Cow::Borrowed(text);
    }
    let text = text.replace("\r\n", "\n").replace(is_break, "\n");
    let allowed = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
    Cow::Owned(text.chars().filter(allowed).collect())
}

fn shape(fonts: &mut FontSystem, text: &str, look: &Lettering, wrap: Option<f32>) -> Buffer {
    let metrics = Metrics::relative(look.size, LINE_HEIGHT);
    let mut buffer = Buffer::new_empty(metrics);
    buffer.set_wrap(Wrap::WordOrGlyph);
    buffer.set_size(wrap, None);
    let weight = if look.bold {
        Weight::BOLD
    } else {
        Weight::NORMAL
    };
    let attrs = Attrs::new().family(Family::Name(FAMILY)).weight(weight);
    // `Buffer::set_text` would drop an empty line at the end.
    buffer.lines = text
        .split('\n')
        .map(|line| {
            let attrs = AttrsList::new(&attrs);
            BufferLine::new(line, LineEnding::Lf, attrs, Shaping::Advanced)
        })
        .collect();
    for line in 0..buffer.lines.len() {
        buffer.line_layout(fonts, line);
    }
    buffer
}

/// How far the glyphs of a line are moved: one that runs from right to left
/// is laid out against the far end of the room there is for it, but belongs
/// at the right edge of the text, which is `width` wide.
fn shift(run: &LayoutRun<'_>, wrap: Option<f32>, width: f32) -> f32 {
    if run.rtl {
        width - wrap.unwrap_or(run.line_w)
    } else {
        0.0
    }
}

fn lay(text: &str, look: &Lettering, wrap: Option<f32>) -> Laid {
    let mut fonts = FONTS.lock().unwrap_or_else(PoisonError::into_inner);
    let Fonts {
        system,
        cache,
        complete,
    } = &mut *fonts;
    let mut buffer = shape(system, text, look, wrap);
    let lacks_any = |b: &Buffer| {
        b.layout_runs()
            .any(|run| run.glyphs.iter().any(|g| g.glyph_id == 0))
    };
    if !*complete && lacks_any(&buffer) {
        system.db_mut().load_system_fonts();
        *complete = true;
        buffer = shape(system, text, look, wrap);
    }

    let (width, lines) = buffer
        .layout_runs()
        .fold((0.0_f32, 0.0), |(w, n), run| (w.max(run.line_w), n + 1.0));
    let size = Point::new(width.ceil(), (lines * look.size * LINE_HEIGHT).ceil());
    let mut path = PathBuilder::new();
    let mut pictures = Vec::new();
    for run in buffer.layout_runs() {
        let shift = shift(&run, wrap, size.x);
        // On a whole pixel, for sharp feet.
        let baseline = (run.line_top + look.size * BASELINE).round();
        for glyph in run.glyphs {
            let at = Point::new(
                shift + glyph.x + glyph.x_offset * glyph.font_size,
                baseline + glyph.y - glyph.y_offset * glyph.font_size,
            );
            match picture(system, cache, glyph, at) {
                Some(picture) => pictures.push(picture),
                None => push_glyph(&mut path, system, cache, glyph, at),
            }
        }
    }
    let letters = path.finish();
    let outline = look.outline.and_then(|_| {
        let stroke = Stroke {
            width: look.outline_width() * 2.0,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        letters.as_ref()?.stroke(&stroke, 1.0)
    });
    let paths = [&letters, &outline].into_iter().flatten().map(|path| {
        let b = path.bounds();
        Rect::from_corners(
            Point::new(b.left(), b.top()),
            Point::new(b.right(), b.bottom()),
        )
    });
    #[allow(clippy::cast_precision_loss)] // they are far smaller
    let images = pictures.iter().map(|p| {
        let min = Point::new(p.x as f32, p.y as f32);
        let size = Point::new(p.pixels.width() as f32, p.pixels.height() as f32);
        Rect::from_corners(min, min + size)
    });
    let ink = paths.chain(images).reduce(|a, b| a.union(&b));
    Laid {
        buffer,
        size,
        letters,
        outline,
        pictures,
        ink,
    }
}

fn cache_key(glyph: &LayoutGlyph) -> CacheKey {
    CacheKey {
        font_id: glyph.font_id,
        glyph_id: glyph.glyph_id,
        font_size_bits: glyph.font_size.to_bits(),
        x_bin: SubpixelBin::Zero,
        y_bin: SubpixelBin::Zero,
        font_weight: glyph.font_weight,
        // Hinting would make letters of other shapes at each size.
        flags: glyph.cache_key_flags | CacheKeyFlags::DISABLE_HINTING,
    }
}

/// The glyph as an image, if it has colours of its own.
fn picture(
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    glyph: &LayoutGlyph,
    at: Point,
) -> Option<Picture> {
    // The bundled fonts have none, so there is no need to look.
    let face = fonts.db().face(glyph.font_id)?;
    if face.families.iter().any(|(name, _)| name == FAMILY) {
        return None;
    }
    let image = cache.get_image_uncached(fonts, cache_key(glyph))?;
    if image.content != SwashContent::Color {
        return None;
    }
    let mut data = image.data;
    for pixel in data.as_chunks_mut().0 {
        *pixel = premultiply(*pixel);
    }
    let size = IntSize::from_wh(image.placement.width, image.placement.height)?;
    #[allow(clippy::cast_possible_truncation)] // far smaller
    let (x, y) = (at.x.round() as i32, at.y.round() as i32);
    Some(Picture {
        x: x + image.placement.left,
        y: y - image.placement.top,
        pixels: Pixmap::from_vec(data, size)?,
    })
}

fn push_glyph(
    path: &mut PathBuilder,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    glyph: &LayoutGlyph,
    at: Point,
) {
    let commands = cache.get_outline_commands_uncached(fonts, cache_key(glyph));
    // Fonts have the y axis pointing up.
    let place = |x: f32, y: f32| Point::new(at.x + x, at.y - y);
    for command in commands.iter().flatten() {
        match command {
            Command::MoveTo(to) => {
                let to = place(to.x, to.y);
                path.move_to(to.x, to.y);
            }
            Command::LineTo(to) => {
                let to = place(to.x, to.y);
                path.line_to(to.x, to.y);
            }
            Command::QuadTo(by, to) => {
                let (by, to) = (place(by.x, by.y), place(to.x, to.y));
                path.quad_to(by.x, by.y, to.x, to.y);
            }
            Command::CurveTo(from, by, to) => {
                let (from, by) = (place(from.x, from.y), place(by.x, by.y));
                let to = place(to.x, to.y);
                path.cubic_to(from.x, from.y, by.x, by.y, to.x, to.y);
            }
            Command::Close => path.close(),
        }
    }
}

impl Text {
    #[must_use]
    pub fn new(at: Point, text: &str, look: Lettering, wrap: Option<f32>) -> Self {
        let string = clean(text).into_owned();
        let laid = Arc::new(lay(&string, &look, wrap));
        Self {
            at,
            string,
            look,
            wrap,
            laid,
        }
    }

    #[must_use]
    pub fn at(&self) -> Point {
        self.at
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.string
    }

    #[must_use]
    pub fn look(&self) -> Lettering {
        self.look
    }

    #[must_use]
    pub fn wrap(&self) -> Option<f32> {
        self.wrap
    }

    pub(crate) fn laid(&self) -> &Laid {
        &self.laid
    }

    fn relay(&mut self) {
        self.laid = Arc::new(lay(&self.string, &self.look, self.wrap));
    }

    pub(crate) fn set_look(&mut self, look: Lettering) {
        if self.look != look {
            self.look = look;
            self.relay();
        }
    }

    /// Puts `new` in place of a part of the text; returns where that ends.
    pub(crate) fn replace(&mut self, range: std::ops::Range<usize>, new: &str) -> usize {
        let new = clean(new);
        let end = range.start + new.len();
        if !(range.is_empty() && new.is_empty()) {
            self.string.replace_range(range, &new);
            self.relay();
        }
        end
    }

    pub(crate) fn translate(&mut self, by: Point) {
        self.at = self.at + by;
    }

    /// The box it is in, with its background if it has one.
    #[must_use]
    pub fn frame(&self) -> Rect {
        let text = Rect::from_corners(self.at, self.at + self.laid.size);
        text.expand(self.look.padding())
    }

    /// All that is drawn of it.
    pub(crate) fn bounds(&self) -> Rect {
        let frame = self.frame();
        let ink = self.laid.ink.map(|ink| ink.translate(self.at));
        ink.map_or(frame, |ink| ink.union(&frame))
    }

    /// Drags a corner or side of `before`, which this is a copy of, by `by`:
    /// a corner changes the font size, and a side where lines are broken.
    /// The opposite one stays. `h` and `v` are as in
    /// [`Handle::Side`](crate::Handle::Side).
    pub(crate) fn resize(&mut self, before: &Self, h: i8, v: i8, by: Point) {
        let old = before.frame();
        let (h, v) = (f32::from(h), f32::from(v));
        if v == 0.0 {
            let room = old.width() + by.x * h - 2.0 * self.look.padding();
            self.wrap = Some(room.round().max(self.look.size));
        } else {
            // How far along the diagonal it was dragged.
            let (w, t) = (old.width(), old.height());
            let scale = 1.0 + (by.x * h * w + by.y * v * t) / (w * w + t * t).max(1.0);
            let size = (before.look.size * scale).round();
            self.look.size = size.clamp(*SIZES.start(), *SIZES.end());
            let scale = self.look.size / before.look.size;
            self.wrap = before.wrap.map(|w| (w * scale).ceil());
        }
        self.relay();
        let new = self.frame();
        let stays =
            |before: f32, after: f32, side: f32| if side < 0.0 { before - after } else { 0.0 };
        let padding = Point::new(
            self.look.padding() - before.look.padding(),
            self.look.padding() - before.look.padding(),
        );
        // First the top left corner of the frame, then the opposite one.
        self.at = before.at
            + padding
            + Point::new(
                stays(old.width(), new.width(), h),
                stays(old.height(), new.height(), v),
            );
    }

    /// Where in the text a cursor is, in bytes.
    pub(crate) fn offset(&self, cursor: Cursor) -> usize {
        let before = self.string.split('\n').take(cursor.line);
        before.map(|line| line.len() + 1).sum::<usize>() + cursor.index
    }

    /// The other way around.
    pub(crate) fn cursor(&self, offset: usize) -> Cursor {
        let before = &self.string[..offset];
        let line = before.matches('\n').count();
        let index = offset - before.rfind('\n').map_or(0, |i| i + 1);
        Cursor::new(line, index)
    }

    /// The lines as they are broken, each with how far it is moved.
    fn runs(&self) -> impl Iterator<Item = (LayoutRun<'_>, f32)> {
        let place = |run| {
            let by = shift(&run, self.wrap, self.laid.size.x);
            (run, by)
        };
        self.laid.buffer.layout_runs().map(place)
    }

    /// The line a cursor is in, as they are broken. Where one ends and the
    /// next begins, its affinity says which.
    pub(crate) fn run_of(&self, cursor: Cursor) -> Option<(LayoutRun<'_>, f32)> {
        let mut found = None;
        for (run, by) in self.runs() {
            if run.cursor_position(&cursor).is_some() {
                let starts = run.glyphs.iter().map(|g| g.start).min() == Some(cursor.index);
                if found.is_none() || (starts && cursor.affinity == Affinity::After) {
                    found = Some((run, by));
                }
            }
        }
        found
    }

    /// The line to draw for a cursor; it has no width.
    pub(crate) fn caret(&self, cursor: Cursor) -> Rect {
        let (x, top) = self.run_of(cursor).map_or((0.0, 0.0), |(run, by)| {
            let x = run.cursor_position(&cursor).unwrap_or_default();
            (x + by, run.line_top)
        });
        let min = self.at + Point::new(x, top);
        Rect {
            min,
            max: min + Point::new(0.0, self.look.size * LINE_HEIGHT),
        }
    }

    /// The bottom of the last line.
    pub(crate) fn last_line(&self) -> f32 {
        let top = self.runs().last().map_or(0.0, |(run, _)| run.line_top);
        self.at.y + top + self.look.size * LINE_HEIGHT
    }

    /// The cursor nearest to a point.
    pub(crate) fn hit(&self, p: Point) -> Cursor {
        let p = p - self.at;
        let line = self.look.size * LINE_HEIGHT;
        let last = self.runs().last().map_or(0.0, |(run, _)| run.line_top);
        // Beyond the first and last line, those count.
        let y = p.y.clamp(line / 2.0, last + line / 2.0);
        let by = self
            .runs()
            .find(|(run, _)| y < run.line_top + line)
            .map_or(0.0, |(_, by)| by);
        self.laid.buffer.hit(p.x - by, y).unwrap_or_default()
    }

    /// The boxes behind the text between two cursors, the first of which
    /// comes first.
    pub(crate) fn boxes(&self, from: Cursor, to: Cursor) -> Vec<Rect> {
        let height = self.look.size * LINE_HEIGHT;
        self.runs()
            .filter(|(run, _)| (from.line..=to.line).contains(&run.line_i))
            .flat_map(|(run, by)| {
                let top = run.line_top;
                let spans: Vec<_> = run.highlight(from, to).collect();
                spans.into_iter().map(move |(x, width)| {
                    let min = self.at + Point::new(x + by, top);
                    Rect::from_corners(min, min + Point::new(width, height))
                })
            })
            .collect()
    }

    /// Moves a cursor by a grapheme or word.
    pub(crate) fn step(&self, cursor: Cursor, motion: cosmic_text::Motion) -> Cursor {
        let mut fonts = FONTS.lock().unwrap_or_else(PoisonError::into_inner);
        let mut buffer = self.laid.buffer.clone();
        buffer
            .cursor_motion(&mut fonts.system, cursor, None, motion)
            .map_or(cursor, |(cursor, _)| cursor)
    }
}
