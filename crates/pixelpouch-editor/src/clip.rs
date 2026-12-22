//! Copied objects, as text for the clipboard.
//!
//! It is what a [`Document`] with just those is saved as, and a mark to tell
//! it from other text by.

use serde_json::{Value, json};

use crate::document::{Document, Object, Shape};

const MARK: &str = "pixelpouch";
const MARKED_AS: &str = "annotations";

pub(crate) fn write<'a>(objects: impl Iterator<Item = &'a Object>) -> String {
    let mut document = Document::default();
    document.objects.extend(objects.cloned());
    let mut value = document.to_json();
    value[MARK] = json!(MARKED_AS);
    value.to_string()
}

/// The objects in [`write`]'s output that this build knows. `None` if `text`
/// is something else, or has none.
pub(crate) fn read(text: &str) -> Option<Document> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get(MARK)? != MARKED_AS {
        return None;
    }
    let mut document = Document::from_json(value).ok()?;
    document.objects.retain(|o| o.shape != Shape::Unknown);
    (!document.is_empty()).then_some(document)
}
