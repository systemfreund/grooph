//! Annotations on a score (#401, the first part of #323): a layer that is
//! part of the [`Score`](crate::Score), each annotation an [`Address`] (where
//! it sits) and a [`Payload`] (what it says). Today the only address is the
//! start of a bar and the only payload a section mark ("A", "Verse",
//! "Fill").

use crate::bar_range::{bar_after_insert, bar_after_remove};
use crate::{BarRange, MeasureIdx};
use ron::value::RawValue;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Where an annotation sits. One variant for now; later ones (a note, a
/// span of ticks, a run of bars) are added as new variants, so a saved
/// `Bar(3)` keeps reading as it does. A build that does not know a variant
/// keeps that annotation as it was saved and writes it back unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Address {
    /// The start of a bar.
    Bar(MeasureIdx),
}

impl Address {
    /// The bar the address lies in.
    pub fn bar(&self) -> MeasureIdx {
        match self {
            Self::Bar(bar) => *bar,
        }
    }
}

/// What an annotation says. Same rule as [`Address`]: `Section("A")` keeps
/// its saved form when other payloads come.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Payload {
    /// A rehearsal mark: the section that starts here. Trimmed, never empty.
    Section(String),
}

/// One annotation of a score.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Annotation {
    pub at: Address,
    pub payload: Payload,
}

/// Why a section mark was not set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkError {
    /// The bar is not in the score.
    NoSuchBar,
    /// The text is empty once trimmed.
    Empty,
}

impl std::fmt::Display for MarkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSuchBar => f.write_str("the bar is not in the score"),
            Self::Empty => f.write_str("a section mark needs a name"),
        }
    }
}

impl std::error::Error for MarkError {}

/// A section of a score: its mark and the bars it runs over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionSpan<'a> {
    pub mark: &'a str,
    pub bars: BarRange,
}

/// `text` as a section mark: trimmed, not empty. No length limit: that is
/// the editor's to set.
fn section_text(text: &str) -> Result<String, MarkError> {
    let text = text.trim();
    if text.is_empty() { Err(MarkError::Empty) } else { Ok(text.to_owned()) }
}

/// An annotation as saved: one this build reads, or one of a newer build
/// (an address or payload it does not know), kept as its saved RON.
pub(crate) enum SavedAnnotation {
    Known(Annotation),
    Foreign(Box<RawValue>),
}

impl<'de> Deserialize<'de> for SavedAnnotation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Ok(match raw.into_rust::<Annotation>() {
            Ok(annotation) => Self::Known(annotation),
            Err(_) => Self::Foreign(raw),
        })
    }
}

/// The annotation layer of a [`Score`](crate::Score): the annotations this
/// build knows, sorted by bar, at most one section mark per bar and each in
/// the score; and the ones of a newer build, kept as saved and written back
/// unchanged. Bar edits do not move those: this build cannot tell where
/// they point, and the build that knows them checks them again on load.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Annotations {
    known: Vec<Annotation>,
    foreign: Vec<Box<RawValue>>,
}

impl Serialize for Annotations {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Entry<'a> {
            Known(&'a Annotation),
            Foreign(&'a RawValue),
        }
        let known = self.known.iter().map(Entry::Known);
        serializer.collect_seq(known.chain(self.foreign.iter().map(|raw| Entry::Foreign(raw))))
    }
}

impl Annotations {
    /// The layer as saved, for a score of `len` bars: the marks past the
    /// end and the empty ones dropped, the others trimmed and sorted, the
    /// first of a bar kept; a newer build's annotations kept as they are.
    pub(crate) fn load(saved: Vec<SavedAnnotation>, len: usize) -> Self {
        let mut layer = Self::default();
        for entry in saved {
            match entry {
                SavedAnnotation::Foreign(raw) => layer.foreign.push(raw),
                SavedAnnotation::Known(Annotation { at, payload: Payload::Section(text) }) => {
                    let bar = at.bar();
                    if let Ok(text) = section_text(&text)
                        && bar < len
                        && !layer.known.iter().any(|a| a.at.bar() == bar)
                    {
                        layer.known.push(Annotation { at, payload: Payload::Section(text) });
                    }
                }
            }
        }
        // Unsorted until here: one mark per bar is checked by scanning.
        layer.known.sort_by_key(|a| a.at.bar());
        layer
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.known.is_empty() && self.foreign.is_empty()
    }

    pub(crate) fn known(&self) -> &[Annotation] {
        &self.known
    }

    /// Where the section mark of `bar` is, or would go.
    fn position(&self, bar: MeasureIdx) -> Result<usize, usize> {
        self.known.binary_search_by_key(&bar, |a| a.at.bar())
    }

    /// The section mark on exactly `bar`.
    pub(crate) fn mark(&self, bar: MeasureIdx) -> Option<&str> {
        let Payload::Section(text) = &self.known[self.position(bar).ok()?].payload;
        Some(text)
    }

    /// Mark `bar` (in the score) as section `text`, in place of its mark.
    pub(crate) fn set_section(&mut self, bar: MeasureIdx, text: &str) -> Result<(), MarkError> {
        let annotation =
            Annotation { at: Address::Bar(bar), payload: Payload::Section(section_text(text)?) };
        match self.position(bar) {
            Ok(i) => self.known[i] = annotation,
            Err(i) => self.known.insert(i, annotation),
        }
        Ok(())
    }

    /// Take the mark off `bar`; its text, if it had one.
    pub(crate) fn clear_section(&mut self, bar: MeasureIdx) -> Option<String> {
        let Payload::Section(text) = self.known.remove(self.position(bar).ok()?).payload;
        Some(text)
    }

    /// The section `bar` is in, in a score of `len` bars.
    pub(crate) fn section_at(&self, bar: MeasureIdx, len: usize) -> Option<SectionSpan<'_>> {
        if bar >= len {
            return None;
        }
        let i = self.known.partition_point(|a| a.at.bar() <= bar).checked_sub(1)?;
        let Payload::Section(mark) = &self.known[i].payload;
        let last = self.known.get(i + 1).map_or(len - 1, |next| next.at.bar() - 1);
        Some(SectionSpan { mark, bars: BarRange::new(self.known[i].at.bar(), last)? })
    }

    /// A bar was inserted at `idx`: the marks from `idx` on move back.
    pub(crate) fn after_insert(&mut self, idx: MeasureIdx) {
        for annotation in &mut self.known {
            let Address::Bar(bar) = &mut annotation.at;
            *bar = bar_after_insert(*bar, idx);
        }
    }

    /// Bar `idx` was removed, leaving `len` bars: the marks after it move
    /// forward, and its own mark onto the bar that took its place, unless
    /// there is none or it has its own mark.
    pub(crate) fn after_remove(&mut self, idx: MeasureIdx, len: usize) {
        let mut orphan = None;
        self.known.retain_mut(|annotation| {
            let Address::Bar(bar) = &mut annotation.at;
            match bar_after_remove(*bar, idx) {
                Some(moved) => {
                    *bar = moved;
                    true
                }
                None => {
                    orphan = Some(annotation.payload.clone());
                    false
                }
            }
        });
        if let Some(payload) = orphan
            && idx < len
            && let Err(i) = self.position(idx)
        {
            self.known.insert(i, Annotation { at: Address::Bar(idx), payload });
        }
    }

    /// The score was cut to `len` bars: the marks past it go.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.known.retain(|a| a.at.bar() < len);
    }
}
