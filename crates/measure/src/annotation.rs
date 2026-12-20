//! Annotations on a score (#401, the first part of #323): a layer that is
//! part of the [`Score`](crate::Score), each annotation an [`Address`] (where
//! it sits) and a [`Payload`] (what it says). Today the only address is the
//! start of a bar and the only payload a section mark ("A", "Verse",
//! "Fill").

use crate::{BarRange, MeasureIdx};
use serde::{Deserialize, Serialize};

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
