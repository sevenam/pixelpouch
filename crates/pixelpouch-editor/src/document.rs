//! The annotations on a screenshot, and the JSON they are saved as.
//!
//! ```json
//! {
//!   "version": 1,
//!   "objects": [
//!     { "type": "arrow", "from": [40, 60], "to": [200, 90], "color": "#e5343d", "width": 4 },
//!     { "type": "box", "rect": [10, 20, 300, 120], "color": "#e5343d", "width": 4 }
//!   ]
//! }
//! ```
//!
//! An arrow may also have `"head": "open"`, and `"double": true` for a head at
//! both ends.
//!
//! A box may have `"fill"`, a colour, `"corner"`, how round its corners are, and
//! `"outline": false`. An `ellipse` is the same, without corners. `pixelate`
//! has a `"rect"` and a `"block"`, the size of its squares, and no colour.
//!
//! A `text` has `"at"`, its top left corner, `"text"`, a font `"size"` and a
//! `"color"`. It may have `"bold": true`, the colours `"outline"` and
//! `"background"`, and `"wrap"`, the width that lines are broken at.
//!
//! A `freehand` line has a `"color"`, a `"width"` and `"points"`, the places
//! it was drawn through, as in `"40,60 43.5,62"`.
//!
//! A cropped screenshot has `"crop"`, the part that is shown, as `[x, y, width,
//! height]` in whole pixels, and version 2: a build that ignored it would show
//! what was cut off. Without a crop it is still version 1.
//!
//! Objects are listed from the back to the front. What this build doesn't
//! know, such as a type or a key from a newer one, is kept as it is. A
//! change that older builds must not touch gets a new [`VERSION`]; they then
//! refuse to open it.

use serde_json::{Map, Value, json};

use crate::crop::Crop;
use crate::frame::Frame;
use crate::freehand::Freehand;
use crate::geometry::{Point, Rect};
use crate::render;
use crate::text::{Lettering, Text};

/// The newest format this build can read, which cropped screenshots have.
pub const VERSION: u64 = 2;
/// The format of those that aren't cropped, for older builds to read.
const VERSION_UNCROPPED: u64 = 1;

/// Coordinates beyond this are taken for nonsense.
const MAX_COORDINATE: f32 = 1e6;
/// Line widths beyond this too.
const MAX_WIDTH: f32 = 1e4;

/// The font sizes that can be read; the largest is well above what can be
/// chosen.
const FONT_SIZES: std::ops::RangeInclusive<f32> = 1.0..=1000.0;

/// How large the squares of [`Shape::Pixelate`] can be. Smaller ones would
/// hide too little.
pub const BLOCKS: std::ops::RangeInclusive<f32> = 8.0..=64.0;

/// Why annotations could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// They are from a newer build, in this version of the format.
    Newer(u64),
    Invalid(&'static str),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Newer(version) => write!(
                f,
                "the annotations are from a newer PixelPouch (format {version}, this version \
                 knows up to {VERSION})"
            ),
            Self::Invalid(what) => write!(f, "the annotations can't be read: {what}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// A colour with its opacity, not premultiplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    /// `#rrggbb`, or `#rrggbbaa` if it isn't opaque.
    pub(crate) fn to_hex(self) -> String {
        let Self { r, g, b, a } = self;
        if a == u8::MAX {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }

    pub(crate) fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        let [r, g, b, a] = match digits.len() {
            6 => (value << 8 | 0xff).to_be_bytes(),
            8 => value.to_be_bytes(),
            _ => return None,
        };
        Some(Self { r, g, b, a })
    }
}

/// How an object looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub color: Color,
    /// Width of its lines, in pixels of the screenshot.
    pub width: f32,
}

impl Style {
    /// The style of new objects on a screenshot of this size: red, and
    /// thick enough to see when a large one is shown small.
    #[must_use]
    pub fn for_size(width: u32, height: u32) -> Self {
        #[allow(clippy::cast_precision_loss)]
        let longest = width.max(height) as f32;
        Self {
            color: Color {
                r: 0xe5,
                g: 0x34,
                b: 0x3d,
                a: 0xff,
            },
            width: (longest / 600.0).round().clamp(4.0, 20.0),
        }
    }
}

/// What the head of an arrow looks like.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Head {
    /// A solid triangle.
    #[default]
    Filled,
    /// Two lines.
    Open,
}

/// What is at the ends of an arrow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ends {
    pub head: Head,
    /// There is a head at the tail as well.
    pub double: bool,
}

/// What a box looks like, besides its [`Style`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// It is an ellipse, not a rectangle.
    pub ellipse: bool,
    /// It has a line around it. One without is only filled.
    pub outline: bool,
    pub fill: Option<Color>,
    /// The radius of a rectangle's corners.
    pub corner: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            ellipse: false,
            outline: true,
            fill: None,
            corner: 0.0,
        }
    }
}

/// What an object is, and where.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Arrow {
        from: Point,
        /// Where its tip is.
        to: Point,
        ends: Ends,
    },
    /// A rectangle or ellipse; the line around it is centred on `rect`.
    Box { rect: Rect, look: Look },
    /// Hides what is under it: that part of the screenshot in coarse
    /// squares, without the annotations below it. It has no [`Style`].
    Pixelate {
        rect: Rect,
        /// The side of a square.
        block: f32,
    },
    /// Of its [`Style`], only the colour counts.
    Text(Text),
    /// A line drawn by hand.
    Freehand(Freehand),
    /// Something from a newer build. It is kept, but not drawn, and can't
    /// be selected.
    Unknown,
}

/// An annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub shape: Shape,
    pub style: Style,
    /// What else is saved with it; all of it for [`Shape::Unknown`].
    other: Map<String, Value>,
}

impl Object {
    #[must_use]
    pub fn new(shape: Shape, style: Style) -> Self {
        Self {
            shape,
            style,
            other: Map::new(),
        }
    }

    /// The area it is drawn in; `None` if it isn't.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        match &self.shape {
            Shape::Arrow { from, to, ends } => {
                let reach = render::arrow_reach(self.style.width, *ends);
                Some(Rect::from_corners(*from, *to).expand(reach))
            }
            Shape::Box { rect, look } => Some(Frame::new(rect, self.style.width, look).outer.rect),
            Shape::Pixelate { rect, .. } => Some(*rect),
            Shape::Text(text) => Some(text.bounds()),
            Shape::Freehand(line) => Some(line.frame().expand(self.style.width / 2.0)),
            Shape::Unknown => None,
        }
    }

    /// Whether anything of it may be drawn in `area`. Errs on the side of
    /// yes, but not for the inside of a box that isn't filled.
    #[must_use]
    pub fn may_draw_in(&self, area: &Rect) -> bool {
        // Smooth edges reach into the next pixel.
        let area = area.expand(1.0);
        match &self.shape {
            Shape::Arrow { from, to, ends } => area
                .expand(render::arrow_reach(self.style.width, *ends))
                .meets_segment(*from, *to),
            Shape::Text(text) => text.bounds().meets(&area),
            Shape::Freehand(line) => line.may_meet(&area.expand(self.style.width / 2.0)),
            _ => self.meets(&area),
        }
    }

    /// Whether some of it is in `area`, for selecting with a marquee.
    #[must_use]
    pub fn meets(&self, area: &Rect) -> bool {
        match &self.shape {
            Shape::Arrow { from, to, .. } => area
                .expand(self.style.width / 2.0)
                .meets_segment(*from, *to),
            Shape::Box { rect, look } => {
                let frame = Frame::new(rect, self.style.width, look);
                let hollow = look.fill.is_none() && frame.inner.contains_rect(area);
                frame.outer.meets(area) && !hollow
            }
            Shape::Pixelate { rect, .. } => rect.meets(area),
            Shape::Text(text) => text.frame().meets(area),
            Shape::Freehand(line) => line.meets(&area.expand(self.style.width / 2.0)),
            Shape::Unknown => false,
        }
    }

    /// Whether a click at `p` is on it, or no more than `reach` beside it.
    /// Only the outline of a box counts if it isn't filled, so what is in it
    /// can be clicked.
    #[must_use]
    pub fn is_at(&self, p: Point, reach: f32) -> bool {
        match &self.shape {
            Shape::Arrow { from, to, ends } => {
                p.distance_to_segment(*from, *to) <= self.style.width / 2.0 + reach
                    || render::in_arrow_head(p, *from, *to, self.style.width, *ends)
            }
            Shape::Box { rect, look } => {
                let frame = Frame::new(rect, self.style.width, look);
                let hollow = look.fill.is_none() && frame.inner.expand(-reach).contains(p);
                frame.outer.expand(reach).contains(p) && !hollow
            }
            Shape::Pixelate { rect, .. } => rect.expand(reach).contains(p),
            Shape::Text(text) => text.frame().expand(reach).contains(p),
            Shape::Freehand(line) => line.is_near(p, self.style.width / 2.0 + reach),
            Shape::Unknown => false,
        }
    }

    pub(crate) fn translate(&mut self, by: Point) {
        match &mut self.shape {
            Shape::Arrow { from, to, .. } => {
                *from = *from + by;
                *to = *to + by;
            }
            Shape::Box { rect, .. } | Shape::Pixelate { rect, .. } => *rect = rect.translate(by),
            Shape::Text(text) => text.translate(by),
            Shape::Freehand(line) => line.translate(by),
            Shape::Unknown => {}
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        let mut map = self.other.clone();
        let mut set = |key: &str, value: Value| {
            map.insert(key.to_owned(), value);
        };
        match &self.shape {
            Shape::Arrow { from, to, ends } => {
                set("type", json!("arrow"));
                set("from", numbers(&[from.x, from.y]));
                set("to", numbers(&[to.x, to.y]));
                if ends.head == Head::Open {
                    set("head", json!("open"));
                }
                if ends.double {
                    set("double", json!(true));
                }
            }
            Shape::Box { rect, look } => {
                set("type", json!(if look.ellipse { "ellipse" } else { "box" }));
                set("rect", rect_numbers(rect));
                if let Some(fill) = look.fill {
                    set("fill", json!(fill.to_hex()));
                }
                if look.corner > 0.0 {
                    set("corner", number(look.corner));
                }
                if !look.outline {
                    set("outline", json!(false));
                }
            }
            Shape::Pixelate { rect, block } => {
                set("type", json!("pixelate"));
                set("rect", rect_numbers(rect));
                set("block", number(*block));
                return Value::Object(map);
            }
            Shape::Text(text) => {
                let Lettering {
                    size,
                    bold,
                    outline,
                    background,
                } = text.look();
                set("type", json!("text"));
                set("at", numbers(&[text.at().x, text.at().y]));
                set("text", json!(text.as_str()));
                set("size", number(size));
                set("color", json!(self.style.color.to_hex()));
                if bold {
                    set("bold", json!(true));
                }
                for (key, color) in [("outline", outline), ("background", background)] {
                    if let Some(color) = color {
                        set(key, json!(color.to_hex()));
                    }
                }
                if let Some(wrap) = text.wrap() {
                    set("wrap", number(wrap));
                }
                return Value::Object(map);
            }
            Shape::Freehand(line) => {
                set("type", json!("freehand"));
                set("points", json!(line.to_text()));
            }
            Shape::Unknown => return Value::Object(map),
        }
        set("color", json!(self.style.color.to_hex()));
        set("width", number(self.style.width));
        Value::Object(map)
    }

    fn from_json(mut map: Map<String, Value>) -> Self {
        let known = parse(&map);
        if let Some((_, _, keys)) = &known {
            for key in ["type", "color", "width"].iter().chain(*keys) {
                map.remove(*key);
            }
        }
        let (shape, style) = known.map_or_else(
            || (Shape::Unknown, Style::for_size(1, 1)),
            |(shape, style, _)| (shape, style),
        );
        Self {
            shape,
            style,
            other: map,
        }
    }
}

/// Reads an object's shape and style, and names the keys the shape is in.
#[allow(clippy::too_many_lines)] // one short part for each kind
fn parse(map: &Map<String, Value>) -> Option<(Shape, Style, &'static [&'static str])> {
    let (shape, keys): (_, &[&str]) = match map.get("type")?.as_str()? {
        "arrow" => {
            let [from_x, from_y] = read_numbers(map.get("from")?)?;
            let [to_x, to_y] = read_numbers(map.get("to")?)?;
            let ends = Ends {
                head: match map.get("head").map(Value::as_str) {
                    None | Some(Some("filled")) => Head::Filled,
                    Some(Some("open")) => Head::Open,
                    Some(_) => return None,
                },
                double: map.get("double").map_or(Some(false), Value::as_bool)?,
            };
            let shape = Shape::Arrow {
                from: Point::new(from_x, from_y),
                to: Point::new(to_x, to_y),
                ends,
            };
            (shape, &["from", "to", "head", "double"])
        }
        kind @ ("box" | "ellipse") => {
            let look = Look {
                ellipse: kind == "ellipse",
                outline: map.get("outline").map_or(Some(true), Value::as_bool)?,
                fill: read_color(map, "fill")?,
                corner: map.get("corner").map_or(Some(0.0), read_number)?.max(0.0),
            };
            let rect = read_rect(map)?;
            let shape = Shape::Box { rect, look };
            (shape, &["rect", "fill", "corner", "outline"])
        }
        "pixelate" => {
            let block = read_number(map.get("block")?).filter(|b| BLOCKS.contains(b))?;
            let rect = read_rect(map)?;
            let shape = Shape::Pixelate { rect, block };
            return Some((shape, Style::for_size(1, 1), &["rect", "block"]));
        }
        "text" => {
            let [x, y] = read_numbers(map.get("at")?)?;
            let look = Lettering {
                size: read_number(map.get("size")?).filter(|s| FONT_SIZES.contains(s))?,
                bold: map.get("bold").map_or(Some(false), Value::as_bool)?,
                outline: read_color(map, "outline")?,
                background: read_color(map, "background")?,
            };
            let wrap = match map.get("wrap") {
                Some(wrap) => Some(read_number(wrap).filter(|w| *w > 0.0)?),
                None => None,
            };
            let text = map.get("text")?.as_str()?;
            let style = Style {
                color: Color::from_hex(map.get("color")?.as_str()?)?,
                ..Style::for_size(1, 1)
            };
            let shape = Shape::Text(Text::new(Point::new(x, y), text, look, wrap));
            let keys = &[
                "at",
                "text",
                "size",
                "bold",
                "outline",
                "background",
                "wrap",
            ];
            return Some((shape, style, keys));
        }
        "freehand" => {
            let line = Freehand::from_text(map.get("points")?.as_str()?, MAX_COORDINATE)?;
            (Shape::Freehand(line), &["points"])
        }
        _ => return None,
    };
    let style = Style {
        color: Color::from_hex(map.get("color")?.as_str()?)?,
        width: read_number(map.get("width")?).filter(|w| *w > 0.0 && *w <= MAX_WIDTH)?,
    };
    Some((shape, style, keys))
}

/// A colour that may be left out; `None` if it is there but broken.
#[allow(clippy::option_option)]
fn read_color(map: &Map<String, Value>, key: &str) -> Option<Option<Color>> {
    match map.get(key) {
        Some(color) => Some(Some(Color::from_hex(color.as_str()?)?)),
        None => Some(None),
    }
}

/// A number, without decimals it doesn't need.
fn number(n: f32) -> Value {
    #[allow(clippy::cast_possible_truncation)]
    if n.fract() == 0.0 {
        json!(n as i64)
    } else {
        json!((f64::from(n) * 100.0).round() / 100.0)
    }
}

fn numbers(all: &[f32]) -> Value {
    all.iter().copied().map(number).collect()
}

fn rect_numbers(rect: &Rect) -> Value {
    numbers(&[rect.min.x, rect.min.y, rect.width(), rect.height()])
}

fn read_rect(map: &Map<String, Value>) -> Option<Rect> {
    let [x, y, w, h] = read_numbers(map.get("rect")?)?;
    let min = Point::new(x, y);
    Some(Rect::from_corners(min, min + Point::new(w, h)))
}

fn read_number(value: &Value) -> Option<f32> {
    #[allow(clippy::cast_possible_truncation)]
    let n = value.as_f64()? as f32;
    (n.abs() <= MAX_COORDINATE).then_some(n)
}

fn read_numbers<const N: usize>(value: &Value) -> Option<[f32; N]> {
    let all: Option<Vec<f32>> = value.as_array()?.iter().map(read_number).collect();
    all?.try_into().ok()
}

fn read_crop(value: &Value) -> Option<Crop> {
    let all = value.as_array()?.iter();
    let all: Option<Vec<u32>> = all.map(|n| n.as_u64()?.try_into().ok()).collect();
    let [x, y, width, height] = all?.try_into().ok()?;
    (width > 0 && height > 0).then_some(Crop {
        x,
        y,
        width,
        height,
    })
}

/// The annotations on a screenshot, and how it is cropped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    /// From the back to the front.
    pub objects: Vec<Object>,
    /// The part that is shown, if not all. Objects may be outside of it.
    pub crop: Option<Crop>,
    /// What else is saved with them.
    other: Map<String, Value>,
}

impl Document {
    /// Whether the screenshot looks as it was taken.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.crop.is_none()
    }

    /// Whether some of it can't be shown, being from a newer build.
    #[must_use]
    pub fn has_unknown(&self) -> bool {
        self.objects.iter().any(|o| o.shape == Shape::Unknown)
    }

    /// The text in it, for searching; `None` if there is none. What was cut
    /// off isn't found.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        let texts: Vec<&str> = self
            .objects
            .iter()
            .filter_map(|o| match &o.shape {
                Shape::Text(text) if self.crop.is_none_or(|c| o.meets(&c.rect())) => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .filter(|text| !text.trim().is_empty())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n"))
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut map = self.other.clone();
        let version = if let Some(crop) = self.crop {
            let Crop {
                x,
                y,
                width,
                height,
            } = crop;
            map.insert("crop".into(), json!([x, y, width, height]));
            VERSION
        } else {
            VERSION_UNCROPPED
        };
        map.insert("version".into(), json!(version));
        map.insert(
            "objects".into(),
            self.objects.iter().map(Object::to_json).collect(),
        );
        Value::Object(map)
    }

    /// Reads [`Document::to_json`]'s output.
    pub fn from_json(value: Value) -> Result<Self, ReadError> {
        let Value::Object(mut map) = value else {
            return Err(ReadError::Invalid("they are not an object"));
        };
        let version = map
            .remove("version")
            .and_then(|v| v.as_u64())
            .ok_or(ReadError::Invalid("the version is missing"))?;
        if version > VERSION {
            return Err(ReadError::Newer(version));
        }
        // Before version 2, it was nothing this build knows.
        let crop = (version > VERSION_UNCROPPED)
            .then(|| map.remove("crop"))
            .flatten()
            .map(|crop| read_crop(&crop).ok_or(ReadError::Invalid("the crop is broken")))
            .transpose()?;
        let Some(Value::Array(objects)) = map.remove("objects") else {
            return Err(ReadError::Invalid("the list of objects is missing"));
        };
        let objects = objects
            .into_iter()
            .map(|o| match o {
                Value::Object(map) => Ok(Object::from_json(map)),
                _ => Err(ReadError::Invalid("an object is broken")),
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            objects,
            crop,
            other: map,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Style {
        Style::for_size(1920, 1080)
    }

    fn boxed(x: f32, y: f32, w: f32, h: f32) -> Object {
        let min = Point::new(x, y);
        Object::new(
            Shape::Box {
                rect: Rect::from_corners(min, min + Point::new(w, h)),
                look: Look::default(),
            },
            style(),
        )
    }

    fn arrow(from: (f32, f32), to: (f32, f32)) -> Object {
        Object::new(
            Shape::Arrow {
                from: Point::new(from.0, from.1),
                to: Point::new(to.0, to.1),
                ends: Ends::default(),
            },
            style(),
        )
    }

    #[test]
    fn json_round_trips() {
        let mut doc = Document {
            objects: vec![
                arrow((40.0, 60.0), (200.5, 90.0)),
                boxed(1.0, 2.0, 3.0, 4.0),
            ],
            ..Document::default()
        };
        doc.objects[1].style.color.a = 0x80;
        let json = doc.to_json();
        assert_eq!(
            json,
            json!({"version": 1, "objects": [
                {"type": "arrow", "from": [40, 60], "to": [200.5, 90], "color": "#e5343d", "width": 4},
                {"type": "box", "rect": [1, 2, 3, 4], "color": "#e5343d80", "width": 4},
            ]})
        );
        assert_eq!(Document::from_json(json), Ok(doc));
    }

    #[test]
    fn arrow_ends_are_saved_when_they_are_special() {
        let json = json!({"version": 1, "objects": [
            {"type": "arrow", "from": [1, 2], "to": [30, 40], "head": "open", "double": true,
             "color": "#e5343d", "width": 4},
            {"type": "arrow", "from": [1, 2], "to": [30, 40], "head": "dot",
             "color": "#e5343d", "width": 4},
        ]});
        let doc = Document::from_json(json.clone()).expect("read");
        let ends = Ends {
            head: Head::Open,
            double: true,
        };
        assert!(matches!(doc.objects[0].shape, Shape::Arrow { ends: e, .. } if e == ends));
        // A head from a newer build isn't replaced by one of these.
        assert_eq!(doc.objects[1].shape, Shape::Unknown);
        assert_eq!(doc.to_json(), json);
    }

    #[test]
    fn looks_and_pixelated_areas_are_saved() {
        let json = json!({"version": 1, "objects": [
            {"type": "box", "rect": [1, 2, 30, 40], "color": "#e5343d", "width": 4,
             "fill": "#ffe10066", "corner": 8, "outline": false},
            {"type": "ellipse", "rect": [1, 2, 30, 40], "color": "#e5343d", "width": 4},
            {"type": "pixelate", "rect": [1, 2, 30, 40], "block": 16},
            {"type": "pixelate", "rect": [1, 2, 30, 40], "block": 0},
        ]});
        let doc = Document::from_json(json.clone()).expect("read");
        let Shape::Box { look, .. } = doc.objects[0].shape else {
            panic!("not a box");
        };
        assert!(!look.outline && !look.ellipse && look.fill.is_some());
        assert!(matches!(doc.objects[1].shape, Shape::Box { look, .. } if look.ellipse));
        assert!(matches!(doc.objects[2].shape, Shape::Pixelate { .. }));
        assert_eq!(doc.objects[3].shape, Shape::Unknown);
        assert_eq!(doc.to_json(), json);
    }

    #[test]
    fn text_is_saved() {
        let json = json!({"version": 1, "objects": [
            {"type": "text", "at": [5, 6], "text": "Größe\nдва 三", "size": 24,
             "color": "#e5343d", "bold": true, "outline": "#ffffff", "background": "#00000080",
             "wrap": 300, "tilt": 3},
            {"type": "text", "at": [5, 6], "text": "x", "size": 24, "color": "#e5343d"},
            {"type": "text", "at": [5, 6], "text": "x", "size": 0, "color": "#e5343d"},
            {"type": "text", "at": [5, 6], "text": " ", "size": 9, "color": "#e5343d"},
        ]});
        let doc = Document::from_json(json.clone()).expect("read");
        assert!(matches!(doc.objects[0].shape, Shape::Text(_)));
        assert_eq!(doc.objects[2].shape, Shape::Unknown);
        assert_eq!(doc.to_json(), json);
        assert_eq!(doc.text().as_deref(), Some("Größe\nдва 三\nx"));
        assert_eq!(Document::default().text(), None);
    }

    #[test]
    fn freehand_lines_are_saved() {
        let line = |points: &str| json!({"type": "freehand", "points": points, "color": "#e5343d", "width": 4});
        let json = json!({"version": 1, "objects": [
            line("1,2 30.3,-4.7 100,0.1"),
            line("5,6"),
            line(""),
            line("5,6 7"),
            line("5,6 NaN,7"),
            line("5,6 1e30,7"),
        ]});
        let doc = Document::from_json(json.clone()).expect("read");
        let known = |o: &Object| matches!(o.shape, Shape::Freehand(_));
        let known: Vec<bool> = doc.objects.iter().map(known).collect();
        assert_eq!(known, [true, true, false, false, false, false]);
        assert_eq!(doc.to_json(), json);
        // Moving it doesn't make its numbers longer.
        let mut moved = doc.objects[0].clone();
        moved.translate(Point::new(7.0, 1000.0));
        assert_eq!(moved.to_json()["points"], "8,1002 37.3,995.3 107,1000.1");
    }

    #[test]
    fn a_filled_box_is_hit_inside() {
        let mut b = boxed(10.0, 10.0, 100.0, 50.0);
        let middle = Point::new(60.0, 35.0);
        let within = Rect::from_corners(middle, Point::new(70.0, 40.0));
        assert!(!b.is_at(middle, 4.0) && !b.meets(&within) && !b.may_draw_in(&within));
        if let Shape::Box { look, .. } = &mut b.shape {
            look.fill = Some(style().color);
        }
        assert!(b.is_at(middle, 4.0) && b.meets(&within) && b.may_draw_in(&within));
    }

    #[test]
    fn what_a_newer_build_wrote_is_kept() {
        let json = json!({"version": 1, "crop": [0, 0, 5, 5], "objects": [
            {"type": "star", "points": 5},
            {"type": "box", "rect": [1, 2, 3, 4], "color": "#e5343d", "width": 4, "shadow": 3},
            {"type": "arrow", "from": "somewhere", "to": [1, 2], "color": "#e5343d", "width": 4},
        ]});
        let doc = Document::from_json(json.clone()).expect("read");
        assert!(doc.has_unknown());
        assert_eq!(doc.objects[0].bounds(), None);
        assert!(matches!(doc.objects[1].shape, Shape::Box { .. }));
        assert_eq!(doc.objects[2].shape, Shape::Unknown);
        assert_eq!(doc.to_json(), json);
    }

    #[test]
    fn a_crop_is_saved_in_a_format_older_builds_refuse() {
        let json = json!({"version": 2, "crop": [10, 20, 300, 200], "objects": [
            {"type": "text", "at": [5, 400], "text": "cut off", "size": 24, "color": "#e5343d"},
            {"type": "text", "at": [50, 60], "text": "shown", "size": 24, "color": "#e5343d"},
        ]});
        let mut doc = Document::from_json(json.clone()).expect("read");
        assert_eq!(doc.crop.map(|c| (c.x, c.height)), Some((10, 200)));
        assert_eq!(doc.to_json(), json);
        assert_eq!(doc.text().as_deref(), Some("shown"));
        doc.crop = None;
        assert_eq!(doc.to_json()["version"], 1);
        assert_eq!(doc.to_json().get("crop"), None);
        assert_eq!(doc.text().as_deref(), Some("cut off\nshown"));

        for broken in [
            json!([0, 0, 0, 5]),
            json!([1, 2, 3]),
            json!([-1, 0, 5, 5]),
            json!("all"),
        ] {
            let json = json!({"version": 2, "crop": broken, "objects": []});
            assert_eq!(
                Document::from_json(json),
                Err(ReadError::Invalid("the crop is broken"))
            );
        }
    }

    #[test]
    fn a_newer_format_is_refused() {
        let newer = json!({"version": 3, "objects": []});
        assert_eq!(Document::from_json(newer), Err(ReadError::Newer(3)));
        for broken in [json!([]), json!({"version": 1}), json!({"objects": []})] {
            assert!(matches!(
                Document::from_json(broken),
                Err(ReadError::Invalid(_))
            ));
        }
    }

    #[test]
    fn nonsense_values_are_not_drawn() {
        for (rect, width) in [(json!([0, 0, 1e30, 4]), 4), (json!([0, 0, 4, 4]), 0)] {
            let json = json!({"version": 1, "objects": [
                {"type": "box", "rect": rect, "color": "#e5343d", "width": width}
            ]});
            let doc = Document::from_json(json).expect("read");
            assert_eq!(doc.objects[0].shape, Shape::Unknown);
        }
    }

    #[test]
    fn an_arrow_is_hit_near_its_line_only() {
        let a = arrow((0.0, 0.0), (100.0, 100.0));
        assert!(a.is_at(Point::new(50.0, 50.0), 0.0));
        assert!(a.is_at(Point::new(50.0, 56.0), 3.0));
        // Well inside its bounds.
        assert!(!a.is_at(Point::new(80.0, 20.0), 3.0));
        // The head is wider than the line.
        assert!(a.is_at(Point::new(94.0, 86.0), 0.0));
        assert!(!a.is_at(Point::new(54.0, 46.0), 0.0));
    }

    #[test]
    fn a_box_is_hit_on_its_outline_only() {
        let b = boxed(10.0, 10.0, 100.0, 50.0);
        assert!(b.is_at(Point::new(10.0, 30.0), 0.0));
        assert!(b.is_at(Point::new(60.0, 65.0), 4.0));
        assert!(!b.is_at(Point::new(60.0, 35.0), 4.0));
        // One too small to have an inside is hit anywhere.
        assert!(boxed(10.0, 10.0, 6.0, 6.0).is_at(Point::new(13.0, 13.0), 4.0));
    }
}
