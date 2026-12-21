//! Multi-measure layout layer.
//!
//! Sits above [`crate::pixel_layout::build_measure_layout`] and arranges the
//! [`Measure`]s of a score top-to-bottom, one measure per row ("system") —
//! the app targets phones, where a predictable one-bar-per-line layout reads
//! best. Cross-measure concerns (per-measure width allocation, clef/time-
//! signature repeat rules, grow/shrink policy, total size for the host's
//! scroll area) live here; per-measure pixel geometry stays in `MeasureLayout`.
//!
//! A measure can have a second voice (see [`grooph_measure::Measure::voices`]):
//! on the same line, below it with stems down, while the first voice keeps
//! above it; on the one line beamed rests of both are stemlets (the kit's
//! stay rests), and both are spaced together so notes at the same time line
//! up — like the feet under the hands of a drum part.
//!
//! Each measure grows to fill the row. If a measure doesn't fit, glyphs shrink
//! toward [`LEGIBILITY_FLOOR_EM`]; a measure that doesn't fit even at the floor
//! overflows its row — the caller is expected to host the result in a
//! horizontally scrollable area for that case.

use crate::PlacedGlyph;
use crate::chords::{PlacedChord, chord_slots, fit_chords, place_chords};
use crate::pixel_layout::{
    LayoutOpts, MeasureLayout, NoteLayout, build_measure_layout_at, build_measure_layout_with_plan,
    clef_width, min_note_area_width, move_rest, note_advances, note_area_offset, note_lead,
    time_sig_width,
};
use crate::render_plan::{RenderPlan, RestDisplay, plan_measure_with, rests_only};
use crate::staff::{Staff, Voicing};
use crate::text_rows::{PlacedTextRow, TEXT_MARGIN_EM, TEXT_SIZE_EM, TextRows};
use crate::tick_map::TickMap;
use crate::{calculate_shared_x_centers, shared_min_width};
use egui::{FontId, Pos2, Rect, Vec2, pos2, vec2};
use grooph_measure::chord::ChordProgression;
use grooph_measure::duration::s;
use grooph_measure::grid::DEFAULT_GRID;
use grooph_measure::{
    Beat, BeatIdx, BeatKind, Instrument, MeasureIdx, Score, StaffKind, TimeSignature, VoiceBar,
    VoiceIdx,
};
use std::ops::Range;

/// Configuration for laying out an entire [`Score`].
///
/// Mirrors the per-measure fields of [`LayoutOpts`], plus the cross-measure
/// knobs (`min_measure_width_em`, `note_width_em`, `system_spacing_em`,
/// `layout_clef_first`, `time_signature_first`). The per-measure `rect`, `layout_clef` and
/// `layout_time_signature` are derived per measure during layout.
#[derive(Clone, PartialEq)]
pub struct StaffOpts {
    pub rect: Rect,
    pub font_id: FontId,
    pub pixels_per_point: f32,
    pub em: f32,
    pub y_offset: f32,

    pub stem_length_factor: f32,
    pub stem_thickness_factor: f32,
    pub accent_displacement: f32,

    /// Minimum width of a measure in em, before per-beat additions.
    pub min_measure_width_em: f32,
    /// Width added per beat in em, to grow dense measures.
    pub note_width_em: f32,
    /// Vertical spacing between systems (rows) in em.
    pub system_spacing_em: f32,
    /// Whether to show the clef on the first measure of each system.
    pub layout_clef_first: bool,
    /// Whether the first measure shows its time signature even when the
    /// score has only one meter (a preview standing on its own). Mixed
    /// meters show it on the first measure and every change regardless.
    pub time_signature_first: bool,
    /// Room below the staff line in em, at least: rests, accents and timing
    /// marks need [`ROOM_BELOW_EM`].
    pub room_below_em: f32,
    /// The rows of text along the staff (count labels, stickings) and
    /// their sides; each row of the staff gets their room.
    pub text_rows: TextRows,
    /// Draw a voice of rests only as one whole rest (see
    /// [`RenderPlan::bar_rest`]), unless another voice shares its line. Off
    /// in the metronome, where every click is its own to tap.
    pub bar_rests: bool,
    /// Draw the rests the score leaves out ([`Score::hidden_rests`]) faintly
    /// instead of not at all: in the editor, where they are still picked
    /// and replaced.
    pub veil_hidden_rests: bool,
    /// The chord progression of the score: its symbols are drawn above each
    /// bar, at their ticks, in a row of their own. `None` leaves the layout
    /// as it is without chords.
    pub chords: Option<ChordProgression>,
    /// The progression's bar that the score's first measure plays: measure
    /// `i` takes the chords of bar `chords_from + i`, wrapping round the
    /// progression. The playing bar's, so the symbols follow the loop
    /// played (0 when nothing plays).
    pub chords_from: isize,
}

impl StaffOpts {
    /// Per-measure [`LayoutOpts`] of `voice` of a placed measure (renderer
    /// entry).
    pub fn voice_opts_for(&self, placed: &PlacedMeasure, voice: VoiceIdx) -> LayoutOpts {
        let opts = self.measure_opts(
            placed.rect,
            placed.y_offset,
            placed.show_clef,
            placed.show_time_signature,
            placed.staff,
        );
        Self::voice_of(opts, voice, placed.voices.len())
    }

    /// `opts` for `voice` of a measure with `voices`: with more than one the
    /// line is shared, the first voice above it, the others below it with
    /// the stems down.
    fn voice_of(opts: LayoutOpts, voice: VoiceIdx, voices: usize) -> LayoutOpts {
        LayoutOpts { stem_down: voice > 0, shared_line: voices > 1, ..opts }
    }

    /// Build per-measure [`LayoutOpts`] with a measure-local rect, the staff
    /// line `y_offset` below its center, and clef/TS flags.
    fn measure_opts(
        &self,
        rect: Rect,
        y_offset: f32,
        show_clef: bool,
        show_ts: bool,
        staff: StaffKind,
    ) -> LayoutOpts {
        LayoutOpts {
            rect,
            font_id: self.font_id.clone(),
            pixels_per_point: self.pixels_per_point,
            em: self.em,
            layout_clef: show_clef,
            layout_time_signature: show_ts,
            y_offset,
            stem_length_factor: self.stem_length_factor,
            stem_thickness_factor: self.stem_thickness_factor,
            accent_displacement: self.accent_displacement,
            stem_down: false,
            shared_line: false,
            staff,
        }
    }

    /// Distance between two lines of a five-line staff: a quarter of `em`.
    pub fn staff_space(&self) -> f32 {
        self.em * 0.25
    }

    /// Return a copy of these options scaled by `factor`: `em` and the
    /// `font_id` size move together.
    pub fn rescaled(&self, factor: f32) -> StaffOpts {
        let mut font_id = self.font_id.clone();
        font_id.size *= factor;
        StaffOpts { em: self.em * factor, font_id, ..self.clone() }
    }
}

/// One measure placed in a system.
#[derive(Debug, Clone)]
pub struct PlacedMeasure {
    pub measure_idx: MeasureIdx,
    pub rect: Rect,
    /// How far the staff line (the kit's middle line) sits below the center
    /// of `rect`.
    pub y_offset: f32,
    /// The staff of its score.
    pub staff: StaffKind,
    /// The layout of each voice of the measure, the first one upper.
    pub voices: Vec<MeasureLayout>,
    /// The rows of text along it, as [`StaffOpts::text_rows`] asks for.
    pub text_rows: Vec<PlacedTextRow>,
    /// The chord symbols above it, each at its tick's x (empty without
    /// [`StaffOpts::chords`]).
    pub chords: Vec<PlacedChord>,
    /// Where each tick of it is drawn.
    pub ticks: TickMap,
    pub show_clef: bool,
    pub show_time_signature: bool,
    /// The "♩ = 96" mark of its tempo change, in the band above the row
    /// (#385); `None` for a bar without a change.
    pub tempo_mark: Option<PlacedTempoMark>,
    /// The rehearsal mark of the section starting at it, in the band above
    /// everything else of the row (#403); `None` for a bar without one.
    pub section_mark: Option<PlacedSectionMark>,
}

/// A tempo change's mark above its bar: Bravura's metronome-mark quarter
/// note, then "= 96" in bold text, left-aligned over the start of the bar
/// (its time signature, if it shows one), in a band above everything else
/// of the row.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedTempoMark {
    pub measure_idx: MeasureIdx,
    pub bpm: u32,
    /// What the mark covers, to tap it.
    pub rect: Rect,
    /// The quarter note.
    pub note: PlacedGlyph,
    /// The left end of "= 96", centered on its line.
    pub text_pos: Pos2,
    /// The text's size.
    pub text_size: f32,
}

impl PlacedTempoMark {
    /// The text after the note.
    pub fn text(&self) -> String {
        format!("= {}", self.bpm)
    }

    fn translate(&mut self, d: Vec2) {
        self.rect = self.rect.translate(d);
        self.note.origin += d;
        self.text_pos += d;
    }
}

/// The height of the band above a row with a tempo mark, in em.
pub const TEMPO_MARK_EM: f32 = 0.7;
/// The size of the mark's note, in em of the staff.
const TEMPO_NOTE_EM: f32 = 0.55;
/// The size of the mark's text, in em of the staff.
const TEMPO_TEXT_EM: f32 = TEXT_SIZE_EM * 1.1;

/// The mark of a change to `bpm` over the bar whose staff row is `rect`,
/// in the band of [`TEMPO_MARK_EM`] above it.
fn place_tempo_mark(measure_idx: MeasureIdx, bpm: u32, rect: Rect, em: f32) -> PlacedTempoMark {
    use crate::glyphs::METRONOME_NOTE_QUARTER_UP as NOTE;
    let size = TEMPO_NOTE_EM * em;
    let ss = size * 0.25;
    let left = rect.left() + 0.1 * em;
    // The note's foot a little above the band's bottom.
    let origin = pos2(left, rect.top() - 0.1 * em + NOTE.sw[1] * ss);
    let note = PlacedGlyph { glyph: NOTE, origin, size };
    let text_size = TEMPO_TEXT_EM * em;
    let text_pos = pos2(left + NOTE.advance * ss + 0.15 * em, origin.y - 0.15 * em);
    let digits = bpm.to_string().len() as f32;
    // About as wide as "= 96" sets in bold.
    let text_width = (2.0 + digits) * 0.6 * text_size;
    let mark = Rect::from_min_max(
        pos2(left, rect.top() - TEMPO_MARK_EM * em),
        pos2(text_pos.x + text_width, rect.top()),
    );
    PlacedTempoMark { measure_idx, bpm, rect: mark, note, text_pos, text_size }
}

/// A section's rehearsal mark over the start of its bar (#403): its text,
/// bold, in a box (Gould), in a band above everything else of the row.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedSectionMark {
    pub measure_idx: MeasureIdx,
    /// The section's text as written in the score.
    pub full_text: String,
    /// The text drawn: the full text, or its start and "…" where even the
    /// smallest size does not fit.
    pub text: String,
    /// The box; also what the mark covers.
    pub rect: Rect,
    /// The text's size, in px.
    pub text_size: f32,
    /// Its bar's left and right barlines.
    pub bar_left: f32,
    pub bar_right: f32,
    /// The right end of the row it must stay within.
    pub row_right: f32,
    /// The staff's em it was placed at.
    pub em: f32,
}

/// Room a section mark keeps free at its bar's barlines, in px: `left`
/// past the starting barline, `right` before the ending one (0: none).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MarkClear {
    pub left: f32,
    pub right: f32,
}

impl PlacedSectionMark {
    /// The mark fitted again between `bar_left` + its inset + `clear.left`
    /// and its right limit: `bar_right - clear.right` where `clear.right >
    /// 0`, else `row_right`. Shrunk, then cut, by the rule it was placed
    /// with; `None` where not even "…" fits between the two.
    pub fn clear_of(&self, clear: MarkClear) -> Option<PlacedSectionMark> {
        let left = self.bar_left + SECTION_INSET_EM * self.em + clear.left;
        let limit = match clear.right > 0.0 {
            true => self.bar_right - clear.right,
            false => self.row_right,
        };
        let (text, text_size, rect) =
            fit_section_mark(&self.full_text, left, self.rect.top(), limit, self.em)?;
        Some(PlacedSectionMark { text, text_size, rect, ..self.clone() })
    }

    fn translate(&mut self, d: Vec2) {
        self.rect = self.rect.translate(d);
        self.bar_left += d.x;
        self.bar_right += d.x;
        self.row_right += d.x;
    }
}

/// `text` as a section mark whose box starts at `left`, its top at `top`,
/// and ends at `limit` at the most: at full size where it fits, else
/// shrunk to fit, down to [`MIN_SECTION_SCALE`]; then cut, its start and
/// "…". `None` where not even "…" fits. The text, its size and the box.
/// The text is set on one line: its line breaks (and runs of white space)
/// become one space, as the box has room for one line only.
fn fit_section_mark(
    text: &str,
    left: f32,
    top: f32,
    limit: f32,
    em: f32,
) -> Option<(String, f32, Rect)> {
    let full = SECTION_TEXT_EM * em;
    let smallest = full * MIN_SECTION_SCALE;
    let pad = SECTION_PAD_EM * em;
    let room = limit - left - 2.0 * pad;
    let text = one_line(text);
    let text = text.as_str();
    let chars = text.chars().count();
    let width = |chars: usize, size: f32| chars as f32 * SECTION_CHAR_EM * size;
    let (text, size) = if width(chars, full) <= room {
        (text.to_owned(), full)
    } else if width(chars, smallest) <= room {
        (text.to_owned(), room / width(chars, 1.0))
    } else {
        // As many characters as fit with the "…".
        let fit = (room / width(1, smallest)).floor();
        if fit < 1.0 {
            return None;
        }
        let start: String = text.chars().take(fit as usize - 1).collect();
        (format!("{start}…"), smallest)
    };
    let box_width = width(text.chars().count(), size) + 2.0 * pad;
    let rect = Rect::from_min_size(pos2(left, top), vec2(box_width, SECTION_BOX_EM * em));
    Some((text, size, rect))
}

/// `text` on one line: its words, one space between each.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The mark of section `text` over the bar from `bar_left` to `bar_right`,
/// its box at the top of the band from `band_top`, within the row's end
/// `row_right`.
fn place_section_mark(
    measure_idx: MeasureIdx,
    text: &str,
    band_top: f32,
    (bar_left, bar_right, row_right): (f32, f32, f32),
    em: f32,
) -> Option<PlacedSectionMark> {
    let left = bar_left + SECTION_INSET_EM * em;
    let (shown, text_size, rect) = fit_section_mark(text, left, band_top, row_right, em)?;
    Some(PlacedSectionMark {
        measure_idx,
        full_text: text.to_owned(),
        text: shown,
        rect,
        text_size,
        bar_left,
        bar_right,
        row_right,
        em,
    })
}

/// The height of the band above a row with a section mark, in em.
pub const SECTION_MARK_EM: f32 = 0.95;
/// The height of a section mark's box, in em.
pub const SECTION_BOX_EM: f32 = 0.75;
/// The size of a section mark's text, in em.
pub const SECTION_TEXT_EM: f32 = TEXT_SIZE_EM * 1.25;
/// The room left and right of the text in the box, in em.
pub const SECTION_PAD_EM: f32 = 0.15;
/// About as wide as a bold character sets, in its size.
pub const SECTION_CHAR_EM: f32 = 0.65;
/// The box's left past its bar's left barline, in em.
pub const SECTION_INSET_EM: f32 = 0.1;
/// The smallest a section mark's text shrinks to, of its size.
pub const MIN_SECTION_SCALE: f32 = 0.5;

/// One system (row/line of music). Currently always holds exactly one measure.
#[derive(Debug, Clone)]
pub struct SystemLayout {
    pub y_baseline: f32,
    pub rect: Rect,
    pub measures: Vec<PlacedMeasure>,
}

/// Full pixel layout of a [`Score`].
#[derive(Debug, Clone)]
pub struct StaffLayout {
    pub systems: Vec<SystemLayout>,
    /// Logical size occupied by the score (input for the host's ScrollArea).
    pub total_size: Vec2,
    /// The factor `opts.em` was scaled by to produce this layout — 1.0 means
    /// unscaled. Only ever `<= 1.0`: shrinking toward the legibility floor
    /// scales glyph size down (shared by all rows, governed by the widest
    /// measure), but growing to fill a row only stretches note spacing, not
    /// glyph size (growing never threatens legibility). Callers
    /// that render the layout need to rescale their own `StaffOpts` by this
    /// same factor (see [`StaffOpts::rescaled`]) so glyph size matches what
    /// was used to compute positions here.
    pub scale: f32,
    /// How far every row reaches above and below its staff line.
    pub room: RowRoom,
}

impl PlacedMeasure {
    /// The layout of the first voice.
    pub fn layout(&self) -> &MeasureLayout {
        &self.voices[0]
    }
}

impl StaffLayout {
    /// Moves the whole staff by `d`, as if it had been laid out with its
    /// `rect` moved by `d`. Lines are snapped to device pixels during
    /// layout, so that holds exactly only for `d` in whole device pixels.
    pub fn translate(&mut self, d: Vec2) {
        // Spelled out, so a new field cannot be left behind.
        let StaffLayout { systems, total_size: _, scale: _, room: _ } = self;
        for SystemLayout { y_baseline, rect, measures } in systems {
            *y_baseline += d.y;
            *rect = rect.translate(d);
            for placed in measures {
                let PlacedMeasure {
                    measure_idx: _,
                    rect,
                    y_offset: _,
                    staff: _,
                    voices,
                    text_rows,
                    chords,
                    ticks,
                    show_clef: _,
                    show_time_signature: _,
                    tempo_mark,
                    section_mark,
                } = placed;
                *rect = rect.translate(d);
                if let Some(mark) = tempo_mark {
                    mark.translate(d);
                }
                if let Some(mark) = section_mark {
                    mark.translate(d);
                }
                ticks.translate(d.x);
                voices.iter_mut().for_each(|v| v.translate(d));
                text_rows.iter_mut().for_each(|r| r.translate(d.y));
                chords.iter_mut().for_each(|c| c.translate(d.x));
            }
        }
    }

    /// Find the placed measure for a given measure index across all systems.
    pub fn placed(&self, measure_idx: MeasureIdx) -> Option<&PlacedMeasure> {
        self.systems.iter().flat_map(|s| s.measures.iter()).find(|m| m.measure_idx == measure_idx)
    }
}

/// Number of sixteenth notes that fit into a measure of `ts` (at least 1).
fn sixteenth_slots(ts: &TimeSignature) -> f32 {
    let per_measure = DEFAULT_GRID.ticks_per_measure(ts);
    let per_sixteenth = DEFAULT_GRID.ticks_of(&s()).unwrap_or(1).max(1);
    (per_measure / per_sixteenth).max(1) as f32
}

/// Minimum natural width (px) for a measure, `voices` of it played
/// together, given which header glyphs (clef / time signature) it will
/// draw. `notes_min` is the narrowest note area in which no glyph overlaps
/// the next one in its voice.
///
/// The body is sized for at least a measure full of sixteenths, so up to
/// that density the width usually depends only on the time signature:
/// editing notes or swapping measures (endless mode) rarely reflows the
/// staff. Denser measures (32nds, large tuplets) grow with their beat count,
/// and measures mixing very short and long notes grow until the short ones,
/// spaced by duration, no longer collide.
fn min_measure_width(
    voices: &[&VoiceBar],
    notes_min: f32,
    show_clef: bool,
    show_ts: bool,
    opts: &StaffOpts,
) -> f32 {
    let m = voices[0];
    let beats = voices
        .iter()
        .map(|v| v.beats().len() as f32)
        .fold(sixteenth_slots(&m.time_signature()), f32::max);
    let body = (opts.min_measure_width_em + beats * opts.note_width_em) * opts.em;
    // Short notes next to long ones (e.g. 32nds among eighths) get little
    // space when spaced by duration: widen until no glyph overlaps the next.
    let body = body.max(notes_min);
    let clef = if show_clef { clef_width(opts.em) } else { 0.0 };
    let ts = if show_ts { time_sig_width(&m.time_signature(), opts.em) } else { 0.0 };
    body + clef + ts
}

/// The beats of `voices` with the least advance of each, to be spaced
/// together.
fn together<'a>(voices: &'a [VoiceBar], advances: &'a [Vec<f32>]) -> Vec<(&'a [Beat], &'a [f32])> {
    voices.iter().zip(advances).map(|(v, a)| (&v.beats()[..], &a[..])).collect()
}

/// Legibility floor: minimum `em` a measure may be rendered at before it
/// overflows its row instead of shrinking further. The prototype behind this
/// found glyphs stop reading as distinct shapes below ~9em.
pub const LEGIBILITY_FLOOR_EM: f32 = 9.0;

/// Room below the staff line for rests, accents and timing marks, in em.
pub const ROOM_BELOW_EM: f32 = 0.65;

/// Room past the tips of full-length stems, in em: enough for the beams and
/// flags at the tips.
const STEM_MARGIN_EM: f32 = 0.15;
/// Space kept between the notes' ink and the edge of a row, in em.
const INK_MARGIN_EM: f32 = 0.1;

/// How far the rows of a staff reach above and below the staff line, in em.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowRoom {
    pub above: f32,
    pub below: f32,
}

impl RowRoom {
    /// The height of a row, in em.
    pub fn height(&self) -> f32 {
        self.above + self.below
    }
}

impl RowRoom {
    const NONE: RowRoom = RowRoom { above: 0.0, below: 0.0 };

    fn max(self, other: RowRoom) -> RowRoom {
        RowRoom { above: self.above.max(other.above), below: self.below.max(other.below) }
    }
}

/// Least room between a rest and the other voice on the kit's staff, in
/// staff spaces.
const REST_GAP_SS: f32 = 0.5;

/// How many staff spaces a rest moves at most toward its voice's side.
const MAX_REST_STEPS: usize = 8;

/// Place the rests of the kit's voices: each a staff space off the middle
/// toward its voice's side (the upper up, the lower ones down), so it
/// shows whose it is, or in the middle, where a voice alone has it, when
/// the other side's rests are hidden (`alone`, upper then lower). Then a
/// rest that comes within [`REST_GAP_SS`] of the other side's notes,
/// beams or rests moves on a staff space at a time, only as far as it must,
/// as Gould writes; a half or whole rest so stays on a line, and rests of
/// both sides at one time move apart together. A hidden rest takes its
/// voice's side too, where a tap finds its voice. A third voice and later
/// ones go with the lower voice, their stems down like its stems.
fn clear_rests(layouts: &mut [(MeasureLayout, LayoutOpts)], alone: [bool; 2]) {
    let Some(((upper, up_opts), lowers)) = layouts.split_first_mut() else { return };
    if lowers.is_empty() {
        return;
    }
    let sides = std::iter::once((&mut *upper, &*up_opts, alone[0], 2))
        .chain(lowers.iter_mut().map(|(l, o)| (l, &*o, alone[1], -2)));
    for (layout, opts, alone, by) in sides {
        for note in layout.notes.iter_mut().filter(|n| n.kind == BeatKind::Rest && !n.stemlet) {
            if !alone || note.hidden {
                move_rest(note, note.staff_pos + by, opts);
            }
        }
    }
    let drawn = |l: &MeasureLayout| l.notes.iter().any(|n| n.kind == BeatKind::Rest && !n.hidden);
    if !drawn(upper) && !lowers.iter().any(|(l, _)| drawn(l)) {
        return;
    }
    let gap = REST_GAP_SS * up_opts.staff_space();
    for _ in 0..MAX_REST_STEPS {
        let up_ink = note_inks(upper);
        let low_ink: Vec<Rect> = lowers.iter().flat_map(|(l, _)| note_inks(l)).collect();
        let up = step_rests(upper, up_opts, &low_ink, 2, gap);
        let down = lowers
            .iter_mut()
            .fold(false, |moved, (l, o)| step_rests(l, o, &up_ink, -2, gap) | moved);
        if !up && !down {
            break;
        }
    }
}

/// One step of [`clear_rests`]: the drawn rests of `layout` that come
/// within `gap` of `other` move `by` staff positions. Reports whether one
/// moved.
fn step_rests(
    layout: &mut MeasureLayout,
    opts: &LayoutOpts,
    other: &[Rect],
    by: i8,
    gap: f32,
) -> bool {
    let mut moved = false;
    for note in &mut layout.notes {
        let drawn = note.kind == BeatKind::Rest && !note.hidden && !note.stemlet;
        let near = || note_inks_of(note).any(|r| other.iter().any(|o| o.intersects(r.expand(gap))));
        if drawn && near() {
            move_rest(note, note.staff_pos + by, opts);
            moved = true;
        }
    }
    moved
}

/// The ink of `note`: its glyphs, its stem and ledger lines.
fn note_inks_of(note: &NoteLayout) -> impl Iterator<Item = Rect> + '_ {
    let lines = note.stem.iter().chain(&note.ledgers).map(|l| Rect::from_two_pos(l.p1, l.p2));
    note.glyphs().map(PlacedGlyph::ink).chain(lines)
}

/// The ink of `layout`'s notes and beams, piece by piece.
fn note_inks(layout: &MeasureLayout) -> Vec<Rect> {
    let notes = layout.notes.iter().flat_map(note_inks_of);
    notes.chain(layout.beams.iter().map(|b| b.rect)).collect()
}

/// How far the notes of `layout` reach above and below the line of its
/// voice, in em.
fn ink_reach_em(layout: &MeasureLayout, opts: &LayoutOpts) -> RowRoom {
    layout.notes_ink().map_or(RowRoom::NONE, |ink| {
        let y = opts.y_center();
        RowRoom { above: (y - ink.top()) / opts.em, below: (ink.bottom() - y) / opts.em }
    })
}

/// The room the rows of a staff need, from how far each measure's notes
/// reach above and below their line ([`ink_reach_em`]), with the lower
/// voice's if the staff has one, and its rows of text (`texts`, how far
/// they reach). Every row gets the same room, so rows don't
/// shift from one to the next. It always has room for full-length stems
/// (`stem_length_factor` is user configurable) and `opts.room_below_em`, and
/// grows for whatever reaches further: accents, tuplet brackets and numbers.
fn row_room(reaches: &[Vec<RowRoom>], texts: RowRoom, opts: &StaffOpts) -> RowRoom {
    let past_stems =
        |reach: f32| (opts.stem_length_factor + STEM_MARGIN_EM).max(reach + INK_MARGIN_EM);
    let upper = reaches.iter().map(|r| r[0]).fold(RowRoom::NONE, RowRoom::max);
    let mut room_below = opts.room_below_em.max(upper.below + INK_MARGIN_EM);
    if let Some(lower) = reaches.iter().flat_map(|r| r.iter().skip(1).copied()).reduce(RowRoom::max)
    {
        room_below = room_below.max(past_stems(lower.below));
    }
    RowRoom { above: past_stems(upper.above), below: room_below }.max(texts)
}

/// How far the rows of text of a measure laid out on a line at y = 0 reach
/// above and below it, in em, with a margin past them.
fn text_reach_em(rows: &[PlacedTextRow], em: f32) -> RowRoom {
    rows.iter().fold(RowRoom::NONE, |room, row| {
        let margin = TEXT_MARGIN_EM * em;
        room.max(RowRoom {
            above: (margin - row.top()).max(0.0) / em,
            below: (row.bottom() + margin).max(0.0) / em,
        })
    })
}

/// Build the pixel layout for an entire score.
///
/// Every measure gets its own row (system), stacked top-to-bottom, and is
/// stretched to fill `opts.rect.width()`. Glyph size is shared by all rows:
/// it shrinks as needed for the widest measure to fit, never below
/// [`LEGIBILITY_FLOOR_EM`]. A measure that doesn't fit even fully shrunk
/// overflows its row (the caller is expected to host the result in a
/// scrollable area) — the rare, genuinely too-dense case, not the common one.
pub fn build_staff_layout(score: &Score, opts: &StaffOpts) -> StaffLayout {
    assert!(!score.is_empty(), "Score must have at least one measure");

    // 1. show-flags: clef only on first. The time signature only shows when
    // the score mixes meters, then on the first measure + every change, or
    // on the first when asked for.
    // A staff may start every row with its clef: the kit's tells its five
    // lines from a pitched staff's.
    let staff = Staff::of(score.staff);
    let show_clef: Vec<bool> = (0..score.len())
        .map(|i| staff.clef_every_row || (i == 0 && opts.layout_clef_first))
        .collect();
    let meter_changes_at =
        |i: usize| score.measures()[i].time_signature() != score.measures()[i - 1].time_signature();
    let mixed_meters = (1..score.len()).any(meter_changes_at);
    let show_ts: Vec<bool> = (0..score.len())
        .map(|i| {
            (i == 0 && opts.time_signature_first)
                || (mixed_meters && (i == 0 || meter_changes_at(i)))
        })
        .collect();

    // 2. natural widths at the baseline em. Each voice is planned (beams,
    // tuplets) once, for its width and its layout. A voice of rests only
    // shows as one whole rest, in its half with several voices on the kit's
    // five lines. Sharing one line it does not: every beamed rest is then a
    // stemlet, clear of the line; on the kit's five lines rests have their
    // own places, so they stay rests, as in drum notation. There the score
    // may leave out the rests of a voice in a bar of two (veiled while
    // editing), the whole rest of an empty voice too.
    let voices = |i: usize| score.measures()[i].voices();
    let hidden = match opts.veil_hidden_rests {
        true => RestDisplay::Veiled,
        false => RestDisplay::Hidden,
    };
    let plans: Vec<Vec<RenderPlan>> = (0..score.len())
        .map(|i| {
            let several = voices(i).len() > 1;
            let shares_line = staff.shares_line(Voicing { shared: several, stem_down: false });
            let mut plans: Vec<RenderPlan> = voices(i)
                .iter()
                .enumerate()
                .map(|(voice, v)| RenderPlan {
                    bar_rest: opts.bar_rests && !shares_line && rests_only(v),
                    rests: match several && !shares_line && score.hidden_rests.hides(voice) {
                        true => hidden,
                        false => RestDisplay::Drawn,
                    },
                    ..plan_measure_with(v, shares_line)
                })
                .collect();
            // Both voices empty: one whole rest for both, where a voice alone
            // has it (the upper voice's, veiled with its rests).
            if let [upper, lower] = &mut plans[..]
                && upper.bar_rest
                && lower.bar_rest
            {
                lower.rests = RestDisplay::Hidden;
            }
            plans
        })
        .collect();
    let voice_opts = |i: usize, opts: LayoutOpts| -> Vec<LayoutOpts> {
        let n = voices(i).len();
        (0..n).map(|v| StaffOpts::voice_of(opts.clone(), v, n)).collect()
    };
    // Several voices are spaced together: beats at the same time line up,
    // and what one voice needs at a time the others get too.
    let advances = |i: usize, opts: &[LayoutOpts]| -> Vec<Vec<f32>> {
        voices(i)
            .iter()
            .zip(&plans[i])
            .zip(opts)
            .map(|((v, p), o)| note_advances(v, p, o))
            .collect()
    };
    let widths_min: Vec<f32> = (0..score.len())
        .map(|i| {
            let per_voice =
                voice_opts(i, opts.measure_opts(opts.rect, 0.0, false, false, score.staff));
            let notes_min = if voices(i).len() > 1 {
                note_lead(opts.em)
                    + shared_min_width(&together(voices(i), &advances(i, &per_voice)))
            } else {
                min_note_area_width(&voices(i)[0], &plans[i][0], &per_voice[0])
            };
            let measures: Vec<&VoiceBar> = voices(i).iter().collect();
            min_measure_width(&measures, notes_min, show_clef[i], show_ts[i], opts)
        })
        .collect();
    let available = opts.rect.width().max(0.0);

    // 3. One glyph scale for all rows: shrink just enough for the widest
    // measure to fit, but never below the legibility floor. Widths scale
    // linearly with em, so a measure's minimum width at this scale is
    // `w * em_scale`.
    let shrink_floor_scale =
        if opts.em > 0.0 { (LEGIBILITY_FLOOR_EM / opts.em).min(1.0) } else { 1.0 };
    let widest = widths_min.iter().copied().fold(0.0f32, f32::max);
    let em_scale =
        if widest > 0.0 { (available / widest).clamp(shrink_floor_scale, 1.0) } else { 1.0 };
    let effective_opts = opts.rescaled(em_scale);

    // 4. Lay out every measure once, on a line at y = 0, to measure the
    // room the rows need, which places the staff line in its row; then move
    // each layout down into its row. Nothing is snapped vertically, so the
    // moved layout is the one built in the row
    // ([`MeasureLayout::translate`]).
    let left = opts.rect.left();
    let widths: Vec<f32> = widths_min.iter().map(|w| (w * em_scale).max(available)).collect();
    let lay_out = |i: usize, rect: Rect, y_offset: f32| -> Vec<(MeasureLayout, LayoutOpts)> {
        let per_opts =
            effective_opts.measure_opts(rect, y_offset, show_clef[i], show_ts[i], score.staff);
        let per_voice = voice_opts(i, per_opts);
        if voices(i).len() == 1 {
            let layout = build_measure_layout_with_plan(&voices(i)[0], &plans[i][0], &per_voice[0]);
            return vec![(layout, per_voice[0].clone())];
        }
        let advances = advances(i, &per_voice);
        let area =
            rect.width() - note_area_offset(&score.measures()[i].time_signature(), &per_voice[0]);
        let xs = calculate_shared_x_centers(
            &together(voices(i), &advances),
            area,
            note_lead(effective_opts.em),
        );
        let mut layouts: Vec<(MeasureLayout, LayoutOpts)> = voices(i)
            .iter()
            .zip(&plans[i])
            .zip(per_voice)
            .zip(&xs)
            .map(|(((v, plan), o), xs)| (build_measure_layout_at(v, plan, xs, &o), o))
            .collect();
        if !staff.one_line() {
            let hidden = |v: usize| plans[i][v].rests == RestDisplay::Hidden;
            clear_rests(&mut layouts, [hidden(1), hidden(0)]);
        }
        layouts
    };
    let laid_out: Vec<Vec<(MeasureLayout, LayoutOpts)>> = (0..score.len())
        .map(|i| lay_out(i, Rect::from_min_size(pos2(left, 0.0), vec2(widths[i], 0.0)), 0.0))
        .collect();
    let reaches: Vec<Vec<RowRoom>> = laid_out
        .iter()
        .map(|voices| voices.iter().map(|(layout, o)| ink_reach_em(layout, o)).collect())
        .collect();
    // The rows of text of each measure, clear of its notes.
    let em = effective_opts.em;
    let text_rows: Vec<Vec<PlacedTextRow>> = laid_out
        .iter()
        .enumerate()
        .map(|(i, voices)| {
            let ink = voices.iter().filter_map(|(l, _)| l.notes_ink()).reduce(|a, b| a.union(b));
            let lines = crate::text_rows::sticking_lines(&score.measures()[i]);
            crate::text_rows::place(opts.text_rows, lines, opts.chords.is_some(), ink, 0.0, em)
        })
        .collect();
    let texts = text_rows.iter().fold(RowRoom::NONE, |r, rows| r.max(text_reach_em(rows, em)));
    let mut room = row_room(&reaches, texts, opts);
    // Lines past the middle one need their room: the kit's reach two staff
    // spaces either way. A staff position is half a staff space, an eighth
    // of an em.
    let line_room = |pos: i8| match pos {
        0 => 0.0,
        p => f32::from(p.unsigned_abs()) * 0.125 + INK_MARGIN_EM,
    };
    room = RowRoom {
        above: room.above.max(line_room(staff.top())),
        below: room.below.max(line_room(staff.bottom())),
    };
    // 5. Stack one measure per row, each stretched to fill `available`.
    let row_height = room.height() * effective_opts.em;
    // Rows are taller above the line (stems, beams, tuplets) than below it.
    let y_offset = effective_opts.y_offset + (room.above - room.below) * 0.5 * effective_opts.em;
    let spacing = opts.system_spacing_em * effective_opts.em;
    let mut y_acc = opts.rect.top();
    let mut systems: Vec<SystemLayout> = Vec::with_capacity(score.len());
    let mut max_row_width = 0.0f32;

    for (i, ((&width, voices), mut texts)) in widths.iter().zip(laid_out).zip(text_rows).enumerate()
    {
        // A bar with a tempo change gets a band above its row for the mark,
        // one with a section mark a band above that for its box.
        let tempo = score.measures()[i].tempo_change();
        let section = score.section_mark(i);
        let band = if tempo.is_some() { TEMPO_MARK_EM * em } else { 0.0 }
            + if section.is_some() { SECTION_MARK_EM * em } else { 0.0 };
        let rect = Rect::from_min_size(pos2(left, y_acc + band), vec2(width, row_height));
        let row_rect = Rect::from_min_max(pos2(left, y_acc), rect.max);
        // From the line at y = 0 to the row's.
        let down = vec2(0.0, rect.center().y + y_offset);
        texts.iter_mut().for_each(|r| r.translate(down.y));
        let voices: Vec<MeasureLayout> = voices
            .into_iter()
            .map(|(mut layout, _)| {
                layout.translate(down);
                layout
            })
            .collect();
        let ticks = TickMap::new(&score.measures()[i], &voices, rect);
        let chords = match &opts.chords {
            Some(progression) => {
                let bar_ticks = ticks.bar_ticks();
                let slots = chord_slots(progression, opts.chords_from + i as isize, bar_ticks);
                let base = em * TEXT_SIZE_EM;
                let mut placed = place_chords(&slots, &ticks, base);
                fit_chords(&mut placed, ticks.x_at_tick(f64::from(bar_ticks)), base);
                placed
            }
            None => Vec::new(),
        };
        max_row_width = max_row_width.max(width);
        let tempo_mark = tempo.map(|bpm| place_tempo_mark(i, bpm, rect, em));
        let bar = (rect.left(), rect.right(), row_rect.right());
        let section_mark = section.and_then(|text| place_section_mark(i, text, y_acc, bar, em));
        systems.push(SystemLayout {
            y_baseline: rect.center().y + y_offset,
            rect: row_rect,
            measures: vec![PlacedMeasure {
                measure_idx: i,
                rect,
                y_offset,
                voices,
                text_rows: texts,
                chords,
                ticks,
                staff: score.staff,
                show_clef: show_clef[i],
                show_time_signature: show_ts[i],
                tempo_mark,
                section_mark,
            }],
        });
        y_acc += band + row_height + spacing;
    }

    let total_height = (y_acc - spacing - opts.rect.top()).max(row_height);
    StaffLayout { total_size: vec2(max_row_width, total_height), systems, scale: em_scale, room }
}

/// Find `(measure_idx, beat_idx)` of the beat closest to `pos`. `pos` is in
/// the same coordinate space as `staff` (i.e. the inner space of the
/// ScrollArea content). The row — and with it the measure, one per row — is
/// picked by `pos.y` (clamped to the first/last row), then the beat by
/// `pos.x`. Returns `None` if the score has no notes anywhere.
pub fn hit_test_staff(staff: &StaffLayout, pos: Pos2) -> Option<(MeasureIdx, BeatIdx)> {
    hit_test_voice(staff, pos).map(|(_, m, b)| (m, b))
}

/// Like [`hit_test_staff`], with the voice on `pos`'s side of the line: on a
/// staff with lower voices, below the line picks the beat nearest `pos.x` in
/// each and, of those, the voice whose note is nearest `pos`.
pub fn hit_test_voice(staff: &StaffLayout, pos: Pos2) -> Option<(VoiceIdx, MeasureIdx, BeatIdx)> {
    let system =
        staff.systems.iter().find(|s| pos.y < s.rect.bottom()).or_else(|| staff.systems.last())?;
    let target = system.measures.first()?;
    if pos.y > system.y_baseline
        && let Some((voice, beat)) = target
            .voices
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, layout)| !layout.notes.is_empty())
            .map(|(v, layout)| {
                let beat = nearest_note(layout, pos.x);
                (v, beat, layout.notes[beat].center.distance_sq(pos))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(v, beat, _)| (v, beat))
    {
        return Some((voice, target.measure_idx, beat));
    }

    if target.layout().notes.is_empty() {
        // Try any measure, in any row, with notes.
        let with_notes = staff
            .systems
            .iter()
            .flat_map(|s| s.measures.iter())
            .find(|p| !p.layout().notes.is_empty())?;
        return Some((0, with_notes.measure_idx, 0));
    }
    Some((0, target.measure_idx, nearest_note(target.layout(), pos.x)))
}

/// What a tap points at: a beat of a voice, and the instrument whose head
/// there is meant (see [`hit_test_head`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadHit {
    pub measure_idx: MeasureIdx,
    pub voice: VoiceIdx,
    pub beat_idx: BeatIdx,
    pub instrument: Instrument,
}

/// Like [`hit_test_voice`], with the instrument whose place on the staff is
/// nearest `pos` ([`Staff::instrument_near`]). On a staff of one line that
/// is its rhythm, and the voice is the one on `pos`'s side of the line. On
/// the kit's staff the voice is the one whose note nearest `pos.x` has a
/// head of that instrument, else the one a new head of it would go to
/// ([`Measure::voice_for`]).
pub fn hit_test_head(staff: &StaffLayout, pos: Pos2, score: &Score) -> Option<HeadHit> {
    let (voice, measure_idx, beat_idx) = hit_test_voice(staff, pos)?;
    let system =
        staff.systems.iter().find(|s| pos.y < s.rect.bottom()).or_else(|| staff.systems.last())?;
    let placed = system.measures.iter().find(|p| p.measure_idx == measure_idx)?;
    let model = Staff::of(placed.staff);
    let hit = HeadHit { measure_idx, voice, beat_idx, instrument: model.instruments[0] };
    let Some(em) = placed.voices.iter().flat_map(|l| l.notes.first()).map(|n| n.head.size).next()
    else {
        return Some(hit);
    };
    if model.one_line() {
        return Some(hit);
    }
    // Staff positions are half staff spaces, an eighth of an em.
    let half_ss = em * 0.125;
    let instrument = model.instrument_near((system.y_baseline - pos.y) / half_ss);
    let place = model.place_of(instrument);
    let at_place =
        |g: &PlacedGlyph| ((system.y_baseline - g.origin.y) / half_ss).round() == f32::from(place);
    let holding = placed.voices.iter().enumerate().find_map(|(v, layout)| {
        let beat = nearest_note(layout, pos.x);
        let note = layout.notes.get(beat)?;
        let heads = std::iter::once(&note.head).chain(&note.chord);
        (note.kind == BeatKind::Note && heads.into_iter().any(at_place)).then_some((v, beat))
    });
    let (voice, beat_idx) = holding.unwrap_or_else(|| {
        let v = match score.measures().get(measure_idx) {
            Some(m) => m.voice_for(instrument, &score.voicing),
            None => score.voicing.voice_of(instrument),
        }
        .min(placed.voices.len() - 1);
        (v, nearest_note(&placed.voices[v], pos.x))
    });
    Some(HeadHit { measure_idx, voice, beat_idx, instrument })
}

/// A stretch of time a position points at: in bar `measure_idx`, the ticks
/// of one column ([`TickMap::edges`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanHit {
    pub measure_idx: MeasureIdx,
    pub ticks: Range<u32>,
}

/// The column of the bar at `pos` whose head is nearest `pos.x`, of any
/// voice ([`TickMap::column_near`]), as the ticks from it to the next
/// column or the end of the bar. The row is picked as in
/// [`hit_test_voice`]. `None` for a bar without columns.
pub fn hit_test_span(staff: &StaffLayout, pos: Pos2) -> Option<SpanHit> {
    let placed = bar_at(staff, pos)?;
    let i = placed.ticks.column_near(pos.x)?;
    Some(SpanHit { measure_idx: placed.measure_idx, ticks: placed.ticks.edges(i).ticks })
}

/// The bar at `pos` and its rect: in the row at `pos.y` (clamped to the
/// first and last row, as [`hit_test_voice`]), the bar nearest `pos.x`.
pub fn hit_test_bar(staff: &StaffLayout, pos: Pos2) -> Option<(MeasureIdx, Rect)> {
    bar_at(staff, pos).map(|p| (p.measure_idx, p.rect))
}

/// The row (system) at `pos.y`, clamped to the first and last, and its
/// rect.
pub fn hit_test_row(staff: &StaffLayout, pos: Pos2) -> Option<(usize, Rect)> {
    let row = row_at(staff, pos)?;
    Some((row, staff.systems[row].rect))
}

/// Index of the row at `pos.y`: the first whose bottom is below it, else
/// the last.
fn row_at(staff: &StaffLayout, pos: Pos2) -> Option<usize> {
    staff
        .systems
        .iter()
        .position(|s| pos.y < s.rect.bottom())
        .or(staff.systems.len().checked_sub(1))
}

/// The bar of the row at `pos` nearest `pos.x`.
fn bar_at(staff: &StaffLayout, pos: Pos2) -> Option<&PlacedMeasure> {
    let measures = &staff.systems[row_at(staff, pos)?].measures;
    let off = |p: &PlacedMeasure| (p.rect.left() - pos.x).max(pos.x - p.rect.right()).max(0.0);
    measures.iter().min_by(|a, b| off(a).total_cmp(&off(b)))
}

/// Index of the note of `layout` nearest `x`.
fn nearest_note(layout: &MeasureLayout, x: f32) -> BeatIdx {
    let mut best_i = 0usize;
    let mut best_d = f32::MAX;
    for (i, nl) in layout.notes.iter().enumerate() {
        let d = (nl.center.x - x).abs();
        if d < best_d {
            best_d = d;
            best_i = i;
        }
    }
    best_i
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_rows::Side;
    use egui::{FontFamily, FontId, Pos2, Rect};
    use grooph_measure::duration::q;
    use grooph_measure::{Beat, Measure, Score, TimeSignature};

    fn opts(em: f32, rect: Rect) -> StaffOpts {
        StaffOpts {
            rect,
            font_id: FontId::new(em, FontFamily::Proportional),
            pixels_per_point: 1.0,
            em,
            y_offset: 0.0,
            stem_length_factor: 3.5,
            stem_thickness_factor: 0.1,
            accent_displacement: 0.0,
            min_measure_width_em: 6.0,
            note_width_em: 0.6,
            system_spacing_em: 0.5,
            layout_clef_first: true,
            time_signature_first: false,
            room_below_em: ROOM_BELOW_EM,
            text_rows: TextRows::default(),
            bar_rests: false,
            veil_hidden_rests: false,
            chords: None,
            chords_from: 0,
        }
    }

    /// `upper` with the measures of `lower` as its second voice.
    fn with_lower(upper: &Score, lower: &Score) -> Score {
        let mut score = upper.clone();
        for (m, l) in score.measures_mut().iter_mut().zip(lower.measures()) {
            m.push_voices(l).unwrap();
        }
        score
    }

    fn measure_with_quarters(ts: TimeSignature) -> Measure {
        let mut m = Measure::new(ts);
        for i in 0..(ts.beats as usize) {
            m.first_voice_mut().set_beat(i, Beat::note(q())).unwrap();
        }
        m
    }

    /// A staff moved by whole device pixels is the staff laid out there,
    /// snapped lines included: the measure panel moves a kept layout as the
    /// view scrolls instead of laying it out again.
    #[test]
    fn a_staff_moved_by_whole_pixels_is_the_one_laid_out_there() {
        use grooph_measure::notation::parse_score;
        let numbers = |l: &StaffLayout| -> Vec<f32> {
            format!("{l:.4?}")
                .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                .filter_map(|n| n.parse().ok())
                .collect()
        };
        for (ppp, d) in [(1.0, egui::vec2(3.0, -117.0)), (2.0, egui::vec2(-0.5, 40.5))] {
            for text in [
                "4/4 >q (e) e t8 t8 t8 q | 3/4 q q q | 7/8 e. s e e e s s e",
                "kit 4/4 >S-H:q H:q (S):e H:e H:q ; K:h r:q K:q | 4/4 H:e H:e r:q H:h ; K:q r:q K:h",
            ] {
                let score = parse_score(text).unwrap();
                let at = |min: Pos2| {
                    let mut o = opts(20.0, Rect::from_min_size(min, egui::vec2(300.0, 900.0)));
                    o.pixels_per_point = ppp;
                    o.y_offset = 1.3;
                    build_staff_layout(&score, &o)
                };
                let start = Pos2::new(12.25, 30.75);
                let mut moved = at(start);
                moved.translate(d);
                let (moved, built) = (numbers(&moved), numbers(&at(start + d)));
                assert_eq!(moved.len(), built.len(), "{text}");
                for (m, b) in moved.iter().zip(&built) {
                    assert!((m - b).abs() < 1e-3, "{text} at {ppp}: {m} vs {b}");
                }
            }
        }
    }

    /// The staff lays each measure out once, on a line at y = 0, and moves
    /// it into its row: the same layout as one built in the row. With two
    /// voices that holds for the lower, stem-down voice too, and after
    /// `clear_rests` has moved the rests apart.
    #[test]
    fn a_moved_measure_layout_is_the_one_built_in_its_row() {
        use crate::pixel_layout::build_measure_layout;
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        for text in [
            "4/4 >q (e) e t8 t8 t8 q",
            "7/8 e. s e e e s s e",
            "kit 4/4 >S-H:q H:q (S):e H:e H:q ; K:h r:q K:q",
            "kit 4/4 H:e H:e r:q H:e H:e H:q ; K:q r:q K:e K:e r:q",
            "4/4 qt16 qt16 qt16 qt16 qt16 q h",
        ] {
            let score = parse_score(text).unwrap();
            let voices = score.measures()[0].voices();
            let at = |top: f32, y_offset: f32| {
                let rect = Rect::from_min_max(Pos2::new(5.0, top), Pos2::new(405.0, top));
                let mut o = opts(em, rect).measure_opts(rect, y_offset, true, true, score.staff);
                o.font_id = FontId::new(em, FontFamily::Proportional);
                let mut layouts: Vec<(MeasureLayout, LayoutOpts)> = (0..voices.len())
                    .map(|v| {
                        let o = StaffOpts::voice_of(o.clone(), v, voices.len());
                        (build_measure_layout(&voices[v], &o), o)
                    })
                    .collect();
                clear_rests(&mut layouts, [false, false]);
                layouts
            };
            // Equal up to rounding: every number of the two, in order.
            let numbers = |l: &MeasureLayout| -> Vec<f32> {
                format!("{l:.4?}")
                    .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                    .filter_map(|n| n.parse().ok())
                    .collect()
            };
            for ((mut moved, _), (built, _)) in at(0.0, 0.0).into_iter().zip(at(132.5, 3.25)) {
                moved.translate(egui::vec2(0.0, 132.5 + 3.25));
                let (moved, built) = (numbers(&moved), numbers(&built));
                assert_eq!(moved.len(), built.len(), "{text}");
                for (m, b) in moved.iter().zip(&built) {
                    assert!((m - b).abs() < 1e-3, "{text}: {m} vs {b}");
                }
            }
        }
    }

    #[test]
    fn staff_layout_one_measure_matches_measure_layout() {
        // Equivalence: building a staff for a 1-measure score should produce the
        // same per-beat X positions as calling build_measure_layout directly with
        // the same rect.
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let staff_opts = opts(em, rect);

        let m = measure_with_quarters(TimeSignature::FOUR_FOUR);
        let score = Score::single(m.clone());

        let staff = build_staff_layout(&score, &staff_opts);
        assert_eq!(staff.systems.len(), 1);
        assert_eq!(staff.systems[0].measures.len(), 1);

        let placed = &staff.systems[0].measures[0];
        let direct = crate::pixel_layout::build_measure_layout(
            m.first_voice(),
            &staff_opts.measure_opts(rect, 0.0, true, false, StaffKind::Line),
        );

        assert_eq!(placed.layout().notes.len(), direct.notes.len());
        for (a, b) in placed.layout().notes.iter().zip(direct.notes.iter()) {
            assert!(
                (a.center.x - b.center.x).abs() < 0.01,
                "x mismatch: {} vs {}",
                a.center.x,
                b.center.x
            );
        }
    }

    #[test]
    fn lower_voice_hangs_below_the_line() {
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let upper = parse_score("4/4 >q q q q").unwrap();
        let lower = parse_score("4/4 t4 r:t4 (t4) r:t4 (t4) r:t4").unwrap();
        let staff_opts = opts(em, rect);
        let staff = build_staff_layout(&with_lower(&upper, &lower), &staff_opts);
        let system = &staff.systems[0];
        let placed = &system.measures[0];
        let below = &placed.voices[1];
        // Both voices start their beats at the same x: beat 1 and beat 3.
        assert!((placed.layout().notes[0].center.x - below.notes[0].center.x).abs() < 0.5);
        assert!((placed.layout().notes[2].center.x - below.notes[3].center.x).abs() < 0.5);
        // The lower voice's stems end inside the row.
        let stem_end = below.notes[0].stem.unwrap().p2.y;
        assert!(stem_end > system.y_baseline && stem_end < placed.rect.bottom());
        assert!(
            build_staff_layout(&upper, &opts(em, rect)).systems[0].measures[0].voices.len() == 1
        );
    }

    #[test]
    fn hit_test_picks_the_nearer_voice() {
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let upper = parse_score("4/4 >q q q q").unwrap();
        let lower = parse_score("4/4 t4 r:t4 (t4) r:t4 (t4) r:t4").unwrap();
        let staff_opts = opts(em, rect);
        let staff = build_staff_layout(&with_lower(&upper, &lower), &staff_opts);
        let system = &staff.systems[0];
        let below = &system.measures[0].voices[1];
        let x = below.notes[3].center.x;
        let lower_y = system.y_baseline + 5.0;
        assert_eq!(hit_test_voice(&staff, Pos2::new(x, lower_y)), Some((1, 0, 3)));
        assert_eq!(hit_test_voice(&staff, Pos2::new(x, system.y_baseline)), Some((0, 0, 2)));
        // Without a lower voice everything hits the upper one.
        let single = build_staff_layout(&upper, &opts(em, rect));
        let y = single.systems[0].rect.bottom() - 1.0;
        assert_eq!(hit_test_voice(&single, Pos2::new(x, y)).map(|h| h.0), Some(0));
    }

    /// The kit staff's layout of `text` (one measure), its middle line's y
    /// and staff space.
    fn kit(text: &str) -> (PlacedMeasure, f32, f32) {
        let score = grooph_measure::notation::parse_score(text).unwrap();
        assert_eq!(score.staff, StaffKind::Kit);
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(500.0, 200.0));
        let o = opts(20.0, rect);
        let staff = build_staff_layout(&score, &o);
        let placed = staff.systems[0].measures[0].clone();
        let line = staff.systems[0].y_baseline;
        (placed, line, o.rescaled(staff.scale).staff_space())
    }

    #[test]
    fn a_tap_on_the_kit_finds_the_head_by_its_place() {
        use grooph_measure::Instrument::{Crash, HiHat, Kick, Rhythm, Snare};
        let score =
            grooph_measure::notation::parse_score("4/4 S-H:q H:q H:q H:q ; K:h r:h").unwrap();
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(500.0, 200.0));
        let o = opts(20.0, rect);
        let staff = build_staff_layout(&score, &o);
        let system = &staff.systems[0];
        let half_ss = o.rescaled(staff.scale).staff_space() * 0.5;
        let notes = &system.measures[0].voices[0].notes;
        let at = |beat: usize, pos: f32| {
            let tap = Pos2::new(notes[beat].center.x, system.y_baseline - pos * half_ss);
            let hit = hit_test_head(&staff, tap, &score).unwrap();
            (hit.voice, hit.beat_idx, hit.instrument)
        };
        // The snare under the hi-hat, both in the upper voice.
        assert_eq!(at(0, 1.2), (0, 0, Snare));
        assert_eq!(at(0, 4.6), (0, 0, HiHat));
        // The kick in the lower voice, by its place.
        assert_eq!(at(0, -3.0), (1, 0, Kick));
        // No crash there: its default voice, the upper, at that beat.
        assert_eq!(at(2, 6.4), (0, 2, Crash));
        // No kick on the third beat's lower voice: a rest there, its voice.
        assert_eq!(at(2, -3.0), (1, 1, Kick));

        // The snare is in the upper voice of this measure already: a tap
        // on its place goes there, whatever the rule.
        let rule = score.clone().with_voicing(grooph_measure::Voicing::CYMBALS_ABOVE);
        let tap = Pos2::new(notes[2].center.x, system.y_baseline - 1.2 * half_ss);
        let hit = hit_test_head(&staff, tap, &rule).unwrap();
        assert_eq!((hit.voice, hit.instrument), (0, Snare));
        // With no snare in the measure, a rule that writes it below sends a
        // tap there to the lower voice.
        let score = grooph_measure::notation::parse_score("4/4 H:q H:q H:q H:q ; K:h r:h")
            .unwrap()
            .with_voicing(grooph_measure::Voicing::CYMBALS_ABOVE);
        let staff = build_staff_layout(&score, &o);
        let system = &staff.systems[0];
        let notes = &system.measures[0].voices[0].notes;
        let tap = Pos2::new(notes[2].center.x, system.y_baseline - 1.2 * half_ss);
        let hit = hit_test_head(&staff, tap, &score).unwrap();
        assert_eq!((hit.voice, hit.instrument), (1, Snare));

        // On the one line, its rhythm.
        let line = grooph_measure::notation::parse_score("4/4 q q q q").unwrap();
        let staff = build_staff_layout(&line, &o);
        let tap = Pos2::new(staff.systems[0].measures[0].layout().notes[1].center.x, 10.0);
        let hit = hit_test_head(&staff, tap, &line).unwrap();
        assert_eq!((hit.voice, hit.beat_idx, hit.instrument), (0, 1, Rhythm));
    }

    #[test]
    fn kit_heads_sit_at_their_instruments_places_on_one_stem() {
        let (placed, line, ss) = kit("4/4 S-H:q K-H:q T1:q CR:q");
        let notes = &placed.layout().notes;
        // Snare and hi-hat share a stem from the snare to past the hi-hat.
        let chord = &notes[0];
        assert_eq!(chord.staff_pos, 5);
        assert_eq!(chord.chord.len(), 1);
        let stem = chord.stem.unwrap();
        let snare_y = line - 0.5 * ss;
        let hihat_y = line - 2.5 * ss;
        assert!((chord.chord[0].origin.y - snare_y).abs() < 0.01);
        assert!((chord.head.origin.y - hihat_y).abs() < 0.01);
        assert!(stem.p1.y > snare_y - ss && stem.p2.y < hihat_y - 2.0 * ss, "{stem:?}");
        // Both left of the up stem, an x head for the hi-hat.
        for head in std::iter::once(&chord.head).chain(&chord.chord) {
            assert!(head.ink().right() <= stem.p1.x + 0.5 * ss, "{head:?} {stem:?}");
        }
        assert_eq!(chord.head.glyph, crate::glyphs::NOTEHEAD_X_BLACK);
        assert_eq!(notes[1].chord[0].origin.y, line + 1.5 * ss, "kick in the first space");
        assert_eq!(notes[2].staff_pos, 3);
        // The crash, above the staff, on a ledger line.
        let crash = &notes[3];
        assert_eq!(crash.staff_pos, 6);
        assert_eq!(crash.ledgers.len(), 1);
        assert!((crash.ledgers[0].p1.y - (line - 3.0 * ss)).abs() < 0.01);
        assert!(notes[..3].iter().all(|n| n.ledgers.is_empty()));
    }

    #[test]
    fn kit_rests_and_beams_in_compound_and_odd_meters() {
        // 6/8: a rest among the snares leaves the beam where the snares
        // alone put it, and stays a rest, as in drum notation (no stemlet).
        let tips = |text: &str| -> Vec<Option<f32>> {
            let (placed, _, _) = kit(text);
            placed.layout().notes.iter().map(|n| n.stem.map(|s| s.p2.y)).collect()
        };
        let with_rest = tips("6/8 S:e r:e S:e S:e S:e S:e ; K:q. r:q.");
        let without = tips("6/8 S:e S:e S:e S:e S:e S:e ; K:q. r:q.");
        assert_eq!(with_rest[1], None);
        let same = |a: &Option<f32>, b: &Option<f32>| (a.unwrap() - b.unwrap()).abs() < 0.01;
        let notes = [0, 2, 3, 4, 5];
        assert!(notes.iter().all(|&i| same(&with_rest[i], &without[i])), "{with_rest:?}");
        // The rest under the beam stays a rest: in 6/8, 7/8 (2+2+3) and 4/4,
        // in either voice.
        for (text, voice, idx) in [
            ("6/8 S:e r:e S:e S:e S:e S:e ; K:q. r:q.", 0, 1),
            ("7/8 H:e H:e H:e H:e H:e r:e H:e ; K:e r:e r:e r:h", 0, 5),
            ("4/4 H:e H:e H:e H:e H:h ; K:s r:s K:s K:s r:q r:h", 1, 1),
        ] {
            let (placed, _, _) = kit(text);
            let notes = &placed.voices[voice].notes;
            let rest = &notes[idx];
            assert!(rest.kind == grooph_measure::BeatKind::Rest, "{text}");
            assert!(!rest.stemlet && rest.stem.is_none(), "{text}: {rest:?}");
            // Under the beam of the notes around it.
            let tip = |i: usize| notes[i].stem.unwrap().p2.y;
            assert!((tip(idx - 1) - tip(idx + 1)).abs() < 0.01, "{text}");
            assert!(notes[idx - 1].flag.is_none(), "{text}: beamed, not flagged");
        }
        let (placed, _, _) = kit("6/8 S:e r:e S:e S:e S:e S:e ; K:q. r:q.");
        let feet = &placed.voices[1].notes;
        // Clear of the snare above it: two staff spaces below the middle.
        assert_eq!(feet[1].staff_pos, -4, "the feet's rest below the middle line");
        assert!(feet[1].ledgers.is_empty());
        // Half rests of the lower voice sit on the second line, a staff
        // space below a voice alone's, or on the bottom line clear of a
        // snare, with no ledger line through the staff: in 7/8 and in 4/4.
        for (text, pos) in [
            ("7/8 H:e H:e H:e H:e H:e H:e H:e ; K:e r:e r:e r:h", -2),
            ("4/4 S:h S:h ; r:h r:h", -4),
        ] {
            let (placed, _, _) = kit(text);
            for rest in
                placed.voices[1].notes.iter().filter(|n| n.kind == grooph_measure::BeatKind::Rest)
            {
                assert!(rest.ledgers.is_empty(), "{text}: {rest:?}");
                if rest.duration.base_note() == grooph_measure::duration::NoteValue::Half {
                    assert_eq!(rest.staff_pos, pos, "{text}");
                }
            }
        }
    }

    #[test]
    fn an_empty_kit_bar_hangs_its_whole_rest_from_the_fourth_line() {
        // An empty bar shown as one whole rest hangs from the fourth line,
        // as a whole rest of one voice does.
        let score = grooph_measure::notation::parse_score("4/4 S:q S:q S:q S:q | r:h r:h").unwrap();
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(500.0, 400.0));
        let o = StaffOpts { bar_rests: true, ..opts(20.0, rect) };
        let staff = build_staff_layout(&score, &o);
        let empty = &staff.systems[1];
        let rest = &empty.measures[0].layout().notes[0];
        assert_eq!(rest.head.glyph, crate::glyphs::REST_WHOLE);
        let fourth = empty.y_baseline - o.rescaled(staff.scale).staff_space();
        assert!((rest.head.origin.y - fourth).abs() < 0.01, "{rest:?}");
    }

    #[test]
    fn an_empty_voice_hangs_its_whole_rest_in_its_half_of_the_kit() {
        use crate::glyphs::REST_WHOLE;
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(900.0, 400.0));
        let on = StaffOpts { bar_rests: true, ..opts(20.0, rect) };
        // (score, the empty voice, the line it hangs from, in staff spaces
        // above the middle line): a staff space toward its voice's side from
        // the fourth line, where a voice alone has it, and on where the
        // other voice is near (the snare). The other voice keeps its notes.
        for (text, voice, line) in [
            ("4/4 S:q S:q S:q S:q ; r:h r:h", 1, -1.0),
            ("3/4 H:q H:q H:q ; r:h r:q", 1, 0.0),
            ("7/8 H:e H:e H:e H:e H:e H:e H:e ; r:q r:q. r:q", 1, 0.0),
            ("4/4 r:h r:h ; K:q K:q K:q K:q", 0, 2.0),
            ("3/4 r:q r:h ; K:q K:q K:q", 0, 2.0),
            ("6/8 S:e S:e S:e S:e S:e S:e ; r:q. r:q.", 1, -1.0),
            ("6/8 r:q. r:q. ; K:q. K:q.", 0, 2.0),
        ] {
            let score = parse_score(text).unwrap();
            let staff = build_staff_layout(&score, &on);
            let placed = staff.placed(0).unwrap();
            let ss = on.rescaled(staff.scale).staff_space();
            let empty = &placed.voices[voice].notes;
            assert_eq!(empty[0].head.glyph, REST_WHOLE, "{text}");
            assert!(empty[1..].iter().all(|n| n.hidden), "{text}");
            // At full size, as every rest.
            assert_eq!(empty[0].head.size, on.rescaled(staff.scale).em, "{text}");
            let want = staff.systems[0].y_baseline - line * ss;
            assert!((empty[0].head.origin.y - want).abs() < 0.01, "{text}: {:?}", empty[0]);
            // Its center goes with it, for the cursor and taps.
            assert!((empty[0].center.y - want).abs() < 0.01, "{text}: {:?}", empty[0]);
            // The other voice's notes are untouched.
            let other = &placed.voices[1 - voice].notes;
            assert!(other.iter().all(|n| !n.hidden && n.head.glyph != REST_WHOLE), "{text}");
        }
        // A voice with a note keeps its rests, in the lower voice too.
        let score = parse_score("4/4 S:q S:q S:q S:q ; K:q r:q r:h").unwrap();
        let staff = build_staff_layout(&score, &on);
        assert!(staff.placed(0).unwrap().voices[1].notes.iter().all(|n| !n.hidden));
        // Both voices empty: one whole rest for both, hanging from the
        // fourth line at full size; the lower voice's beats keep their
        // hidden places.
        let score = parse_score("kit 4/4 r:h r:h ; r:h r:h").unwrap();
        let staff = build_staff_layout(&score, &on);
        let [upper, lower] = &staff.placed(0).unwrap().voices[..] else { panic!("two voices") };
        let ss = on.rescaled(staff.scale).staff_space();
        let fourth = staff.systems[0].y_baseline - ss;
        assert_eq!(upper.notes[0].head.glyph, REST_WHOLE);
        assert!((upper.notes[0].head.origin.y - fourth).abs() < 0.01, "{:?}", upper.notes[0]);
        assert_eq!(upper.notes[0].head.size, on.rescaled(staff.scale).em);
        assert!(lower.notes.iter().all(|n| n.hidden && n.glyphs().next().is_none()));
        // With both voices' rests hidden the editor veils the one rest.
        let mut score = score;
        score.hidden_rests = grooph_measure::HiddenRests::Both;
        let veiled = StaffOpts { veil_hidden_rests: true, ..on.clone() };
        let staff = build_staff_layout(&score, &veiled);
        let [upper, lower] = &staff.placed(0).unwrap().voices[..] else { panic!("two voices") };
        assert!(upper.notes[0].veiled && !upper.notes[0].hidden);
        assert!((upper.notes[0].head.origin.y - fourth).abs() < 0.01, "{:?}", upper.notes[0]);
        assert!(lower.notes.iter().all(|n| n.hidden));
        // Off, the rests stay as written.
        let off = build_staff_layout(
            &parse_score("4/4 S:q S:q S:q S:q ; r:h r:h").unwrap(),
            &opts(20.0, rect),
        );
        assert!(off.placed(0).unwrap().voices[1].notes.iter().all(|n| !n.hidden));
    }

    #[test]
    fn a_score_hides_the_rests_of_the_lower_voice_or_of_both() {
        use grooph_measure::HiddenRests;
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(900.0, 400.0));
        let on = StaffOpts { bar_rests: true, ..opts(20.0, rect) };
        // A groove with rests in both voices, an empty lower voice, a bar
        // of one voice.
        let text = "kit 4/4 H:e r:e H:e H:e S:q r:q ; K:q r:q K:q r:q | 4/4 H:h H:h ; r:h r:h | 4/4 S:q r:q S:h";
        // The rests drawn, (hidden, veiled), per bar and voice.
        let rests = |hidden, veil| {
            let mut score = parse_score(text).unwrap();
            score.hidden_rests = hidden;
            let opts = StaffOpts { veil_hidden_rests: veil, ..on.clone() };
            let staff = build_staff_layout(&score, &opts);
            (0..3)
                .map(|i| {
                    let placed = staff.placed(i).unwrap();
                    let voices = placed.voices.iter().map(|v| {
                        let rests = v.notes.iter().filter(|n| n.kind == BeatKind::Rest);
                        let gone =
                            rests.clone().filter(|n| n.hidden && n.glyphs().next().is_none());
                        (gone.count(), rests.filter(|n| n.veiled).count())
                    });
                    voices.collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        // Shown: an empty voice is one whole rest, its other rest hidden.
        assert_eq!(
            rests(HiddenRests::None, false),
            [vec![(0, 0), (0, 0)], vec![(0, 0), (1, 0)], vec![(0, 0)]]
        );
        // The lower voice's rests and whole rest go; a bar of one voice
        // keeps its rest.
        assert_eq!(
            rests(HiddenRests::Lower, false),
            [vec![(0, 0), (2, 0)], vec![(0, 0), (2, 0)], vec![(0, 0)]]
        );
        assert_eq!(
            rests(HiddenRests::Both, false),
            [vec![(2, 0), (2, 0)], vec![(0, 0), (2, 0)], vec![(0, 0)]]
        );
        // In the editor they are veiled, the empty voice's whole rest too.
        assert_eq!(
            rests(HiddenRests::Lower, true),
            [vec![(0, 0), (0, 2)], vec![(0, 0), (1, 2)], vec![(0, 0)]]
        );
        assert_eq!(
            rests(HiddenRests::Both, true),
            [vec![(0, 2), (0, 2)], vec![(0, 0), (1, 2)], vec![(0, 0)]]
        );
        // The hidden rests keep their places for taps and the cursor.
        let mut score = parse_score(text).unwrap();
        score.hidden_rests = HiddenRests::Both;
        let staff = build_staff_layout(&score, &on);
        let lower = &staff.placed(0).unwrap().voices[1].notes;
        assert!(lower[1].hidden);
        assert_eq!(hit_test_voice(&staff, lower[1].center), Some((1, 0, 1)));
        // A dotted rest takes its dot with it.
        let mut score = parse_score("kit 6/8 H:e H:e H:e H:e H:e H:e ; K:e r:e r:e r:q.").unwrap();
        score.hidden_rests = HiddenRests::Lower;
        let staff = build_staff_layout(&score, &on);
        let dotted = &staff.placed(0).unwrap().voices[1].notes[3];
        assert!(dotted.hidden && dotted.dots.is_empty() && dotted.glyphs().next().is_none());
    }

    #[test]
    fn rests_move_toward_their_voice_only_as_far_as_the_other_voice_needs() {
        use grooph_measure::HiddenRests;
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(900.0, 400.0));
        let on = StaffOpts { bar_rests: true, ..opts(20.0, rect) };
        // (score, hidden, veiled, the upper rests: beat, staff position).
        // A rest starts a staff space toward its voice's side, or in the
        // middle with the other voice's rests hidden, and moves on a staff
        // space at a time while it comes near the other voice: over a
        // kick's head, a snare, a hi-hat foot's.
        let kick = "kit 4/4 H:e H:e S-H:e r:e H:e r:e S-H:e H:e ; K:q r:q K:e K:e r:q";
        let snare = "kit 4/4 H:e H:e r:e H:e H:e H:e r:e H:e ; K:q S:q K:e S:e r:q";
        let foot = "kit 4/4 H:e r:e H:e r:e r:q H:q ; HF:q HF:q HF:q HF:q";
        let both = "kit 4/4 H:q r:q H:q r:q ; K:q r:q K:q r:q";
        for (text, hidden, veil, want) in [
            (kick, HiddenRests::None, false, vec![(3, 2), (5, 2)]),
            (snare, HiddenRests::None, false, vec![(2, 6), (6, 4)]),
            (both, HiddenRests::None, false, vec![(1, 4), (3, 4)]),
            (kick, HiddenRests::Lower, false, vec![(3, 0), (5, 2)]),
            (snare, HiddenRests::Lower, false, vec![(2, 6), (6, 0)]),
            (foot, HiddenRests::Lower, false, vec![(1, 0), (3, 0), (4, 2)]),
            // Veiled, the lower rests are there: the upper ones keep to
            // their side.
            (kick, HiddenRests::Lower, true, vec![(3, 2), (5, 2)]),
        ] {
            let mut score = parse_score(text).unwrap();
            score.hidden_rests = hidden;
            let opts = StaffOpts { veil_hidden_rests: veil, ..on.clone() };
            let staff = build_staff_layout(&score, &opts);
            let em = opts.rescaled(staff.scale).em;
            let [upper, lower] = &staff.placed(0).unwrap().voices[..] else { panic!("two voices") };
            for (beat, pos) in want {
                let rest = &upper.notes[beat];
                assert_eq!(rest.kind, BeatKind::Rest, "{text}");
                assert_eq!(rest.staff_pos, pos, "{text} {hidden:?} beat {beat}");
            }
            // Every drawn rest is at full size and keeps clear of the other
            // voice.
            let gap = REST_GAP_SS * opts.rescaled(staff.scale).staff_space() - 0.01;
            for (voice, other) in [(upper, lower), (lower, upper)] {
                let other = note_inks(other);
                for rest in voice.notes.iter().filter(|n| n.kind == BeatKind::Rest && !n.hidden) {
                    assert_eq!(rest.head.size, em, "{text}");
                    let ink = rest.head.ink().expand(gap);
                    assert!(
                        other.iter().all(|o| !o.intersects(ink)),
                        "{text} {hidden:?}: {rest:?}"
                    );
                }
            }
        }
        // The rests of both voices at one time move apart together, as far
        // either way.
        let score = parse_score(both).unwrap();
        let staff = build_staff_layout(&score, &on);
        assert_eq!(staff.placed(0).unwrap().voices[1].notes[1].staff_pos, -4);
        // A third voice goes with the lower voice: its rests sit below the
        // middle, clear of the upper voice's.
        let score =
            parse_score("kit 4/4 H:q r:q H:q r:q ; K:q K:q K:q K:q ; r:q HF:q r:q HF:q").unwrap();
        let staff = build_staff_layout(&score, &on);
        let voices = &staff.placed(0).unwrap().voices;
        assert_eq!(voices.len(), 3);
        assert!(voices[0].notes[1].staff_pos > 0, "{:?}", voices[0].notes[1]);
        assert!(voices[2].notes[0].staff_pos < 0, "{:?}", voices[2].notes[0]);
        // An empty upper voice's whole rest, its lower rests hidden, hangs
        // from the fourth line, where a voice alone has it.
        let mut score = parse_score("kit 4/4 r:h r:h ; K:q FT:q K:q FT:q").unwrap();
        score.hidden_rests = HiddenRests::Lower;
        let staff = build_staff_layout(&score, &on);
        let rest = &staff.placed(0).unwrap().voices[0].notes[0];
        assert_eq!(rest.head.glyph, crate::glyphs::REST_WHOLE);
        assert_eq!(rest.staff_pos, 2);
    }

    #[test]
    fn a_rest_over_the_other_voices_heads_takes_one_ledger_line() {
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(900.0, 400.0));
        let on = StaffOpts { bar_rests: true, ..opts(20.0, rect) };
        // Every hi-hat in the lower voice, above the staff: the empty upper
        // voice's whole rest moves above them, hanging from its own ledger
        // line, only as far as it must.
        let score = parse_score("kit 4/4 r:h r:h ; K-H:e H:e H:e K-H:e K-H:e H:e H:e H:e").unwrap();
        let staff = build_staff_layout(&score, &on);
        let scale = on.rescaled(staff.scale);
        let [upper, lower] = &staff.placed(0).unwrap().voices[..] else { panic!("two voices") };
        let other = note_inks(lower);
        let gap = REST_GAP_SS * scale.staff_space() - 0.01;
        let clear = |ink: Rect| other.iter().all(|o| !o.intersects(ink.expand(gap)));
        let drawn: Vec<_> = upper.notes.iter().filter(|n| !n.hidden).collect();
        assert_eq!(drawn.len(), 1);
        for rest in drawn {
            assert_eq!(rest.head.glyph, crate::glyphs::REST_WHOLE);
            assert_eq!(rest.ledgers.len(), 1, "{rest:?}");
            assert!(clear(rest.head.ink()), "{rest:?}");
            // A staff space lower it would not be clear: it rose no further.
            let lower_ink = rest.head.ink().translate(egui::vec2(0.0, scale.staff_space()));
            assert!(!clear(lower_ink), "{rest:?}");
        }
    }

    #[test]
    fn two_voices_sharing_the_one_line_keep_their_rests_even_hidden() {
        use grooph_measure::HiddenRests;
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(900.0, 400.0));
        let mut score = with_lower(
            &parse_score("4/4 q r:q q q").unwrap(),
            &parse_score("4/4 q r:q r:h").unwrap(),
        );
        score.hidden_rests = HiddenRests::Both;
        let staff = build_staff_layout(&score, &opts(20.0, rect));
        let placed = staff.placed(0).unwrap();
        assert!(placed.voices.iter().all(|v| v.notes.iter().all(|n| !n.hidden && !n.veiled)));
    }

    #[test]
    fn two_voices_sharing_the_one_line_keep_their_rests() {
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(900.0, 400.0));
        let on = StaffOpts { bar_rests: true, ..opts(20.0, rect) };
        let score =
            with_lower(&parse_score("4/4 q q q q").unwrap(), &parse_score("4/4 r:h r:h").unwrap());
        let staff = build_staff_layout(&score, &on);
        let placed = staff.placed(0).unwrap();
        assert_eq!(placed.voices.len(), 2);
        assert!(placed.voices.iter().all(|v| v.notes.iter().all(|n| !n.hidden)));
    }

    #[test]
    fn a_ghost_notes_parentheses_center_on_the_note() {
        // On one line as on the kit's staff, unless a head is flipped.
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(500.0, 200.0));
        let score = grooph_measure::notation::parse_score("4/4 q (q) q q").unwrap();
        let staff = build_staff_layout(&score, &opts(20.0, rect));
        let (line, _, _) = kit("4/4 S:q (S):q S:q S:q");
        for note in [&staff.systems[0].measures[0].layout().notes[1], &line.layout().notes[1]] {
            let [left, right] = [note.parens[0].ink(), note.parens[1].ink()];
            assert!(((left.right() + right.left()) / 2.0 - note.center.x).abs() < 0.01);
        }
    }

    #[test]
    fn kit_heads_a_second_apart_take_both_sides_of_the_stem() {
        // Ride (4) and hi-hat (5), mid (2) and high tom (3): a second each.
        let (placed, _, ss) = kit("2/4 RD-H:q T2-T1:q");
        for note in &placed.layout().notes {
            let stem = note.stem.unwrap();
            let lower = note.chord[0].ink();
            let upper = note.head.ink();
            assert!(lower.right() <= stem.p1.x + 0.5 * ss, "the lower head left of the stem");
            assert!(upper.left() >= stem.p1.x - 0.5 * ss, "the upper one right of it");
            assert!(lower.right() <= upper.left() + 0.5 * ss);
        }
        // With the stem down the other way round: from the top, the head a
        // second below goes left of the stem.
        let (placed, _, ss) = kit("2/4 CR:h ; T2-T1:h");
        let toms = &placed.voices[1].notes[0];
        let stem = toms.stem.unwrap();
        assert!(toms.chord[0].ink().left() >= stem.p1.x - 0.5 * ss, "high tom right of the stem");
        assert!(toms.head.ink().right() <= stem.p1.x + 0.5 * ss, "mid tom left of it");
    }

    #[test]
    fn kit_signs_stack_past_the_accent_and_rests_keep_to_their_voice() {
        let (placed, line, _) = kit("4/4 >Ho:q H:q Hc:q (S)-H:q ; K:q r:q K:q r:q");
        let hands = &placed.layout().notes;
        let accent = hands[0].accent.unwrap().ink();
        let open = hands[0].signs[0];
        assert_eq!(open.glyph, crate::glyphs::SIGN_OPEN);
        assert!(open.ink().bottom() <= accent.top(), "the o above the accent");
        assert!(accent.bottom() <= hands[0].stem.unwrap().p2.y + 0.01, "the accent above the stem");
        assert!(hands[1].signs.is_empty());
        assert_eq!(hands[2].signs[0].glyph, crate::glyphs::SIGN_CLOSED);
        assert_eq!(hands[3].parens.len(), 2, "the ghost snare's parentheses");
        let feet = &placed.voices[1].notes;
        assert!(feet[1].staff_pos < 0 && feet[1].center.y > line, "kick rests below");
        assert!(feet[0].stem.unwrap().p2.y > line, "stems down");
        // One voice alone keeps its rests in the middle.
        let (placed, _, _) = kit("2/4 S:q r:q");
        assert_eq!(placed.layout().notes[1].staff_pos, 0);
        let (placed, _, _) = kit("2/4 S:q r:q ; K:h");
        assert!(placed.layout().notes[1].staff_pos > 0, "above with a lower voice");
        // Each head with a technique gets its sign, stacked.
        let (placed, _, _) = kit("2/4 Ho-CRc:q H:q");
        let signs = &placed.layout().notes[0].signs;
        let glyphs: Vec<_> = signs.iter().map(|g| g.glyph).collect();
        assert_eq!(glyphs, [crate::glyphs::SIGN_OPEN, crate::glyphs::SIGN_CHOKE]);
        assert!(signs[1].ink().bottom() <= signs[0].ink().top(), "the choke above the o");
    }

    #[test]
    fn kit_beams_reach_every_stem_and_the_row_holds_five_lines() {
        let (placed, line, ss) = kit("2/4 H:e S:e K-H:e S:e");
        let notes = &placed.layout().notes;
        let tips: Vec<f32> = notes.iter().map(|n| n.stem.unwrap().p2.y).collect();
        assert!(tips.windows(2).all(|w| (w[0] - w[1]).abs() < 0.01), "{tips:?}");
        assert!(placed.layout().beams.iter().all(|b| b.rect.bottom() <= tips[0] + 0.5 * ss));
        assert!(placed.rect.top() < line - 2.0 * ss && placed.rect.bottom() > line + 2.0 * ss);
        assert!(placed.show_clef, "every kit row starts with its clef");
    }

    #[test]
    fn hit_test_reaches_every_lower_voice() {
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let upper = parse_score("4/4 q q q q").unwrap();
        let mut score = with_lower(&upper, &parse_score("4/4 q q q q").unwrap());
        let third = parse_score("4/4 r:e e r:e e r:h").unwrap();
        score.measures_mut()[0].push_voices(&third.measures()[0]).unwrap();
        let staff = build_staff_layout(&score, &opts(20.0, rect));
        let system = &staff.systems[0];
        let voices = &system.measures[0].voices;
        // On an offbeat the third voice's note is the nearest below the line;
        // on a beat the second voice's.
        let offbeat = voices[2].notes[3].center;
        assert_eq!(hit_test_voice(&staff, offbeat), Some((2, 0, 3)));
        let beat = voices[1].notes[2].center;
        assert_eq!(hit_test_voice(&staff, beat), Some((1, 0, 2)));
    }

    #[test]
    fn the_voices_keep_to_either_side_of_the_line() {
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let upper = parse_score("4/4 >q e r:e q q").unwrap();
        let lower = parse_score("4/4 t4 r:t4 (t4) r:t4 (t4) r:t4").unwrap();
        let staff_opts = opts(em, rect);
        let staff = build_staff_layout(&with_lower(&upper, &lower), &staff_opts);
        let system = &staff.systems[0];
        let y = system.y_baseline;
        let placed = &system.measures[0];
        let below = &placed.voices[1];
        // Every head and rest keeps to its voice's side of the line.
        for n in &placed.layout().notes {
            let ink = n.stem.map_or(n.head.ink(), |s| Rect::from_two_pos(s.p1, s.p2));
            assert!(ink.bottom() <= y + 0.01 && n.staff_pos > 0, "{n:?}");
        }
        for n in &below.notes {
            assert!(n.head.ink().top() >= y - 0.01 && n.staff_pos < 0, "{n:?}");
        }
        // The upper voice's beamed rest is a stemlet, like the lower one's.
        assert!(placed.layout().notes[2].stemlet);
        // Beats at the same time still line up.
        assert!((placed.layout().notes[0].center.x - below.notes[0].center.x).abs() < 0.5);
        // Above the line hits the upper voice, below it the lower one.
        let x = below.notes[3].center.x;
        assert_eq!(hit_test_voice(&staff, Pos2::new(x, y + 2.0)), Some((1, 0, 3)));
        assert_eq!(hit_test_voice(&staff, Pos2::new(x, y - 2.0)), Some((0, 0, 3)));
        // Without a lower voice the line is the upper voice's alone.
        let single = build_staff_layout(&upper, &staff_opts);
        assert!(single.systems[0].measures[0].layout().notes.iter().all(|n| n.staff_pos == 0));
    }

    #[test]
    fn crowded_voices_keep_their_beats_together() {
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        // Narrow, with no room beyond what the notes need: the 32nds are
        // crowded and take more than their share.
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(150.0, 100.0));
        let upper = parse_score("4/4 th th th th th th th th th th th th th th th th h").unwrap();
        let lower = parse_score("4/4 q q h").unwrap();
        let staff_opts =
            StaffOpts { min_measure_width_em: 0.0, note_width_em: 0.0, ..opts(em, rect) };
        let staff = build_staff_layout(&with_lower(&upper, &lower), &staff_opts);
        let placed = &staff.systems[0].measures[0];
        let below = &placed.voices[1];
        let x = |l: &MeasureLayout, i: usize| l.notes[i].center.x;
        // Beats at the same time line up, though only the upper voice
        // is crowded.
        assert!((x(placed.layout(), 0) - x(below, 0)).abs() < 0.01);
        assert!((x(placed.layout(), 8) - x(below, 1)).abs() < 0.01);
        assert!((x(placed.layout(), 16) - x(below, 2)).abs() < 0.01);
        // And the 32nds still get their room: their heads don't overlap,
        // but for the pixel each one's stem snaps by.
        for w in placed.layout().notes[..16].windows(2) {
            assert!(w[0].head.ink().right() <= w[1].head.ink().left() + 1.0);
        }
    }

    #[test]
    fn staff_layout_show_time_signature_only_on_change() {
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::THREE_FOUR),
            measure_with_quarters(TimeSignature::THREE_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        let flags: Vec<bool> =
            staff.systems.iter().flat_map(|s| &s.measures).map(|m| m.show_time_signature).collect();
        assert_eq!(flags, vec![true, false, true, false]);
    }

    #[test]
    fn staff_layout_hides_time_signature_for_single_meter() {
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::THREE_FOUR),
            measure_with_quarters(TimeSignature::THREE_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        let placed: Vec<_> = staff.systems.iter().flat_map(|s| &s.measures).collect();
        assert!(
            placed.iter().all(|m| !m.show_time_signature && m.layout().time_signature.is_none())
        );
    }

    #[test]
    fn staff_layout_time_signature_first_for_single_meter() {
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = StaffOpts { time_signature_first: true, ..opts(em, rect) };

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::THREE_FOUR),
            measure_with_quarters(TimeSignature::THREE_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        let flags: Vec<bool> =
            staff.systems.iter().flat_map(|s| &s.measures).map(|m| m.show_time_signature).collect();
        assert_eq!(flags, vec![true, false]);
        let first = &staff.systems[0].measures[0];
        assert!(first.layout().time_signature.is_some());

        // A compound and an odd meter alone, as in a library preview.
        for ts in [TimeSignature::new(6, 8), TimeSignature::new(7, 8)] {
            let alone = Score::single(Measure::new(ts));
            let staff = build_staff_layout(&alone, &staff_opts);
            assert!(staff.systems[0].measures[0].layout().time_signature.is_some(), "{ts}");
        }
    }

    #[test]
    fn staff_layout_show_clef_only_first() {
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        let flags: Vec<bool> =
            staff.systems.iter().flat_map(|s| &s.measures).map(|m| m.show_clef).collect();
        assert_eq!(flags, vec![true, false, false]);
    }

    #[test]
    fn staff_layout_one_measure_per_row() {
        // Plenty of width for all three measures side by side — they still
        // each get their own row, stacked top-to-bottom without overlap.
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        assert_eq!(staff.systems.len(), 3);
        for (i, system) in staff.systems.iter().enumerate() {
            assert_eq!(system.measures.len(), 1);
            assert_eq!(system.measures[0].measure_idx, i);
        }
        for w in staff.systems.windows(2) {
            assert!(
                w[0].rect.bottom() < w[1].rect.top(),
                "rows overlap: {} >= {}",
                w[0].rect.bottom(),
                w[1].rect.top(),
            );
        }
    }

    #[test]
    fn staff_layout_each_measure_fills_row() {
        // Measures narrower than the available width stretch to fill it —
        // including the first one, which carries clef + time signature.
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        assert_eq!(staff.scale, 1.0, "growing never scales glyphs");
        for system in &staff.systems {
            let w = system.measures[0].rect.width();
            assert!((w - rect.width()).abs() < 0.5, "measure should fill the row: {w}");
        }
        assert!((staff.total_size.x - rect.width()).abs() < 0.5);
    }

    #[test]
    fn staff_layout_shrinks_to_fit_above_floor() {
        // em=96 is well above the legibility floor, so glyphs may shrink a
        // lot before hitting it. The first measure (with clef + TS, the
        // widest) doesn't fit at the baseline em but does once shrunk:
        // everything shrinks just enough for it to fill the row exactly,
        // nothing overflows.
        let em = 96.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1200.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);

        let staff = build_staff_layout(&score, &staff_opts);
        let floor_scale = LEGIBILITY_FLOOR_EM / em;
        assert!(staff.scale < 1.0 && staff.scale > floor_scale, "scale: {}", staff.scale);
        for system in &staff.systems {
            let w = system.measures[0].rect.width();
            assert!((w - rect.width()).abs() < 0.5, "measure should fill the row: {w}");
        }
    }

    #[test]
    fn staff_layout_shrinks_to_fit_from_small_mobile_baseline() {
        // Mimics a narrow phone viewport: `compute_em` picks a small
        // baseline em (20) purely from available height/width, well before
        // content is considered. The measure's natural width at that
        // baseline doesn't fit the row — this must still shrink to fit
        // rather than permanently overflowing into forced horizontal
        // scroll, which is the common case on mobile, not an exceptional
        // one.
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(200.0, 400.0));
        let staff_opts = opts(em, rect);

        let score = Score::single(measure_with_quarters(TimeSignature::FOUR_FOUR));

        let staff = build_staff_layout(&score, &staff_opts);
        assert!(
            staff.scale < 1.0,
            "expected the below-floor baseline to still shrink: {}",
            staff.scale
        );
        let w = staff.systems[0].measures[0].rect.width();
        assert!(
            (w - rect.width()).abs() < 0.5,
            "measure should fill the row instead of overflowing: {w}"
        );
    }

    #[test]
    fn staff_layout_single_measure_wider_than_floor_scrolls() {
        // A measure so dense that even at the legibility floor it doesn't
        // fit `rect.width()` — the only case allowed to overflow into
        // horizontal scroll rather than shrink further or wrap.
        let em = 96.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let staff_opts = opts(em, rect);

        // A 64/4 measure gives 64 valid quarter-note slots (a plain 4/4
        // measure only has 4 — indexing beyond that panics). Needs to be
        // this dense for the floor (a low, absolute legibility limit) to
        // actually be reached before the measure fits.
        let score = Score::single(measure_with_quarters(TimeSignature::new(64, 4)));

        let staff = build_staff_layout(&score, &staff_opts);
        assert_eq!(staff.systems.len(), 1);
        assert_eq!(staff.systems[0].measures.len(), 1);
        assert!(
            staff.total_size.x > rect.width(),
            "expected the oversized measure to overflow rect width: {} <= {}",
            staff.total_size.x,
            rect.width()
        );

        // Pinned at the floor, not shrunk further.
        let floor_scale = LEGIBILITY_FLOOR_EM / em;
        assert!((staff.scale - floor_scale).abs() < 1e-4, "expected scale pinned at the floor");
    }

    fn measure_with_sixteenths(ts: TimeSignature) -> Measure {
        use grooph_measure::duration::s;
        let mut m = Measure::new(ts);
        let mut idx = 0;
        while idx < m.first_voice().beats().len() {
            m.first_voice_mut().set_beat(idx, Beat::note(s())).unwrap();
            idx += 1;
        }
        m
    }

    #[test]
    fn width_ignores_note_density_up_to_sixteenths() {
        // Two scores in the same meter, one sparse and one dense (sixteenths):
        // both get identical rows and measure rects.
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0));
        let o = opts(20.0, rect);
        let sparse = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);
        let dense = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_sixteenths(TimeSignature::FOUR_FOUR),
        ]);
        let a = build_staff_layout(&sparse, &o);
        let b = build_staff_layout(&dense, &o);
        assert_eq!(a.systems.len(), b.systems.len());
        assert_eq!(a.scale, b.scale);
        for (pa, pb) in a
            .systems
            .iter()
            .flat_map(|s| &s.measures)
            .zip(b.systems.iter().flat_map(|s| &s.measures))
        {
            assert_eq!(pa.rect, pb.rect);
        }
    }

    #[test]
    fn measures_denser_than_sixteenths_overflow() {
        // A measure so dense (32nds packed into a wide 16/4 bar — four times
        // a 4/4 bar's worth) that even shrinking all the way to the
        // legibility floor can't make it fit: it widens past the row
        // instead of cramping its notes further, while the plain sixteenth
        // measure still just fills the row.
        use grooph_measure::duration::th;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        let o = opts(20.0, rect);
        let dense_ts = TimeSignature::new(16, 4);
        let mut thirty_seconds = Measure::new(dense_ts);
        let mut idx = 0;
        while idx < thirty_seconds.first_voice().beats().len() {
            thirty_seconds.first_voice_mut().set_beat(idx, Beat::note(th())).unwrap();
            idx += 1;
        }
        let score = Score::new(vec![
            measure_with_sixteenths(TimeSignature::FOUR_FOUR),
            measure_with_sixteenths(TimeSignature::FOUR_FOUR),
            thirty_seconds,
        ]);
        let staff = build_staff_layout(&score, &o);
        let w1 = staff.placed(1).unwrap().rect.width();
        let w2 = staff.placed(2).unwrap().rect.width();
        assert!((w1 - rect.width()).abs() < 0.5, "16th measure should fill the row: {w1}");
        assert!(w2 > w1, "32nd measure should be wider: {w1} vs {w2}");
        assert!((staff.total_size.x - w2).abs() < 0.5);
    }

    #[test]
    fn hit_test_staff_basic() {
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);
        let staff = build_staff_layout(&score, &staff_opts);
        let y = staff.systems[0].rect.center().y;

        // far left -> first beat of the row's measure
        assert_eq!(hit_test_staff(&staff, Pos2::new(-100.0, y)), Some((0, 0)));
        // far right -> last beat of the row's measure
        let m0 = &staff.systems[0].measures[0];
        assert_eq!(
            hit_test_staff(&staff, Pos2::new(1e6, y)),
            Some((0, m0.layout().notes.len() - 1))
        );
        // above/below every row clamps to the first/last row
        assert_eq!(hit_test_staff(&staff, Pos2::new(0.0, -1e6)).map(|h| h.0), Some(0));
        assert_eq!(hit_test_staff(&staff, Pos2::new(0.0, 1e6)).map(|h| h.0), Some(2));
    }

    #[test]
    fn hit_test_staff_picks_row_by_y() {
        // All rows span the same X range, so only `pos.y` tells them apart.
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let staff_opts = opts(em, rect);

        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);
        let staff = build_staff_layout(&score, &staff_opts);
        let x = rect.center().x;
        for (i, system) in staff.systems.iter().enumerate() {
            let hit = hit_test_staff(&staff, Pos2::new(x, system.rect.center().y));
            assert_eq!(hit.map(|h| h.0), Some(i));
        }
    }

    #[test]
    fn hit_test_span_finds_a_column_of_either_voice() {
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(600.0, 100.0));
        let score = parse_score("4/4 q q q q | h h ; r:e q q q e").unwrap();
        let staff = build_staff_layout(&score, &opts(20.0, rect));
        let q = DEFAULT_GRID.ticks_of(&q()).unwrap();
        let e = q / 2;
        let placed = staff.placed(1).unwrap();
        let lower = &placed.voices[1].notes;
        // On the lower voice's quarter on the `&` of 1: from there to its
        // next quarter, on the `&` of 2.
        let span = hit_test_span(&staff, lower[1].center).unwrap();
        assert_eq!(span, SpanHit { measure_idx: 1, ticks: e..q + e });
        // The upper voice's half on 3, to the lower voice's quarter after.
        let upper = &placed.layout().notes;
        let span = hit_test_span(&staff, upper[1].center).unwrap();
        assert_eq!(span.ticks, 2 * q..2 * q + e);
        // The last column ends at the bar's end.
        let span = hit_test_span(&staff, Pos2::new(placed.rect.right(), lower[4].center.y));
        assert_eq!(span.unwrap().ticks, 3 * q + e..4 * q);
        // Another row, another bar.
        let first = staff.placed(0).unwrap();
        let span = hit_test_span(&staff, first.layout().notes[2].center).unwrap();
        assert_eq!(span, SpanHit { measure_idx: 0, ticks: 2 * q..3 * q });
    }

    #[test]
    fn hit_test_span_covers_a_tuplet_column() {
        use grooph_measure::duration::t8;
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(600.0, 100.0));
        let score = parse_score("2/4 t8 t8 t8 q").unwrap();
        let staff = build_staff_layout(&score, &opts(20.0, rect));
        let t = DEFAULT_GRID.ticks_of(&t8()).unwrap();
        let notes = &staff.placed(0).unwrap().layout().notes;
        for (i, note) in (0..).zip(&notes[..3]) {
            let span = hit_test_span(&staff, note.center).unwrap();
            assert_eq!(span.ticks, i * t..(i + 1) * t, "triplet {i}");
        }
        // Just right of the last triplet's head, still its column.
        let near = notes[2].center + vec2(1.0, 0.0);
        assert_eq!(hit_test_span(&staff, near).unwrap().ticks, 2 * t..3 * t);
    }

    #[test]
    fn hit_test_bar_and_row_give_their_rects() {
        let rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(600.0, 100.0));
        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::THREE_FOUR),
        ]);
        let staff = build_staff_layout(&score, &opts(20.0, rect));
        for (i, system) in staff.systems.iter().enumerate() {
            let at = system.rect.center();
            assert_eq!(hit_test_row(&staff, at), Some((i, system.rect)));
            let bar = &system.measures[0];
            assert_eq!(hit_test_bar(&staff, at), Some((bar.measure_idx, bar.rect)));
            // Off to the side, the row's bar all the same.
            let aside = Pos2::new(-50.0, at.y);
            assert_eq!(hit_test_bar(&staff, aside), Some((bar.measure_idx, bar.rect)));
        }
        // Above and below every row: the first and the last.
        assert_eq!(hit_test_row(&staff, Pos2::new(0.0, -1e6)).map(|r| r.0), Some(0));
        assert_eq!(hit_test_row(&staff, Pos2::new(0.0, 1e6)).map(|r| r.0), Some(1));
        assert_eq!(hit_test_bar(&staff, Pos2::new(0.0, 1e6)).map(|b| b.0), Some(1));
    }

    #[test]
    fn staff_line_sits_on_note_heads_with_off_center_rows() {
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let score = Score::new(vec![
            measure_with_quarters(TimeSignature::FOUR_FOUR),
            measure_with_quarters(TimeSignature::FOUR_FOUR),
        ]);
        let counted = TextRows { count: Some(Side::Below), ..TextRows::default() };
        // Count labels under the notes take the room they always had.
        for (below, text_rows) in [(ROOM_BELOW_EM, TextRows::default()), (1.0, counted)] {
            let staff_opts = StaffOpts { text_rows, ..opts(em, rect) };
            let staff = build_staff_layout(&score, &staff_opts);
            for system in &staff.systems {
                let placed = &system.measures[0];
                let note_y = placed.layout().notes[0].center.y;
                assert!((note_y - system.y_baseline).abs() < 0.01);
                let below_px = system.rect.bottom() - system.y_baseline;
                assert!((below_px - below * em).abs() < 0.01);
                // The renderer rebuilds the opts from the placed rect.
                let render_opts = staff_opts.voice_opts_for(placed, 0);
                assert!((render_opts.y_center() - system.y_baseline).abs() < 0.01);
            }
        }
    }

    #[test]
    fn staff_layout_counts_a_grouping_change_as_a_meter_change() {
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4000.0, 100.0));
        let grouped = TimeSignature::SEVEN_EIGHT.with_grouping(1);
        let score = Score::new(vec![
            Measure::new(TimeSignature::SEVEN_EIGHT),
            Measure::new(grouped),
            Measure::new(grouped),
        ]);

        let staff = build_staff_layout(&score, &opts(20.0, rect));
        let flags: Vec<bool> =
            staff.systems.iter().flat_map(|s| &s.measures).map(|m| m.show_time_signature).collect();
        assert_eq!(flags, vec![true, true, false]);
    }

    #[test]
    fn rows_make_room_for_what_reaches_past_the_stems() {
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let room =
            |text: &str| build_staff_layout(&parse_score(text).unwrap(), &opts(em, rect)).room;
        // Full-length stems and the room below, whatever the notes.
        let plain = room("4/4 q q q q");
        assert!((plain.above - (3.5 + STEM_MARGIN_EM)).abs() < 1e-4);
        assert_eq!(room("4/4 s s s s s s s s s s s s s s s s"), plain);
        assert!((plain.below - ROOM_BELOW_EM).abs() < 1e-4);
        // Accents above, and more for a tuplet over them.
        let accented = room("4/4 >e e e e e e e e");
        assert!(accented.above > plain.above);
        let tuplet = room("4/4 >t8 r:t8 t8 q q q");
        assert!(tuplet.above > accented.above);
        // Each measured to its ink.
        let staff =
            build_staff_layout(&parse_score("4/4 >t8 r:t8 t8 q q q").unwrap(), &opts(em, rect));
        let system = &staff.systems[0];
        let ink = system.measures[0].layout().notes_ink().unwrap();
        assert!((system.y_baseline - ink.top() - (tuplet.above - INK_MARGIN_EM) * em).abs() < 0.01);
        assert!((ink.top() - system.rect.top() - INK_MARGIN_EM * em).abs() < 0.01);
    }

    #[test]
    fn rows_with_a_lower_voice_hold_its_stems_and_labels() {
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(400.0, 100.0));
        let upper = parse_score("4/4 q q q q").unwrap();
        let lower = parse_score("4/4 e e e e e e e e").unwrap();
        let without = build_staff_layout(&with_lower(&upper, &lower), &opts(em, rect)).room;
        assert!(without.below >= 3.5 + STEM_MARGIN_EM);
        let text_rows = TextRows { count: Some(Side::Below), ..TextRows::default() };
        let labels = StaffOpts { text_rows, ..opts(em, rect) };
        let staff = build_staff_layout(&with_lower(&upper, &lower), &labels);
        assert!(staff.room.below > without.below);
        // The labels go under the lower voice's stems.
        let placed = &staff.systems[0].measures[0];
        let lowest = placed.voices[1].notes_ink().unwrap().bottom();
        let row = &placed.text_rows[0];
        assert!(row.top() >= lowest && row.bottom() <= placed.rect.bottom(), "{row:?}");
    }

    /// The rows of text of the first measure of `text` laid out with
    /// `rows`, and the measure.
    fn text_rows_of(text: &str, rows: TextRows) -> PlacedMeasure {
        use grooph_measure::notation::parse_score;
        let rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(600.0, 400.0));
        let opts = StaffOpts { text_rows: rows, ..opts(20.0, rect) };
        build_staff_layout(&parse_score(text).unwrap(), &opts).systems[0].measures[0].clone()
    }

    /// The ink of every voice of `placed`.
    fn ink_of(placed: &PlacedMeasure) -> Rect {
        placed.voices.iter().filter_map(|v| v.notes_ink()).reduce(|a, b| a.union(b)).unwrap()
    }

    #[test]
    fn text_rows_go_on_their_side_clear_of_the_notes() {
        use crate::text_rows::TextRowKind::{Count, Sticking};
        let groove = "4/4 >CR-K:e@R H:e@L Ho-S:e@R H:e@L >S-H:e@R H:e@L S-H:e@R H:e@L ; \
                      K:q r:q K:q r:q";
        for side in [Side::Above, Side::Below] {
            let rows = TextRows { sticking: Some(side), count: Some(side) };
            let placed = text_rows_of(groove, rows);
            let ink = ink_of(&placed);
            let kinds: Vec<_> = placed.text_rows.iter().map(|r| (r.kind, r.lines.len())).collect();
            assert_eq!(kinds, [(Sticking, 1), (Count, 1)], "{side:?}");
            let [sticking, count] = &placed.text_rows[..] else { unreachable!() };
            match side {
                // Over the crash, its accent and the open hi-hat's circle,
                // the count outside the sticking.
                Side::Above => {
                    assert!(sticking.bottom() <= ink.top(), "{sticking:?} {ink:?}");
                    assert!(count.bottom() <= sticking.top());
                    assert!(count.top() >= placed.rect.top());
                }
                Side::Below => {
                    assert!(sticking.top() >= ink.bottom());
                    assert!(count.top() >= sticking.bottom());
                    assert!(count.bottom() <= placed.rect.bottom());
                }
            }
        }
        // On different sides each sits next to the notes.
        let rows = TextRows { sticking: Some(Side::Above), count: Some(Side::Below) };
        let placed = text_rows_of(groove, rows);
        let ink = ink_of(&placed);
        let sides: Vec<_> = placed.text_rows.iter().map(|r| (r.kind, r.side)).collect();
        assert_eq!(sides, [(Sticking, Side::Above), (Count, Side::Below)]);
        assert!(placed.text_rows[0].bottom() <= ink.top());
        assert!(placed.text_rows[1].top() >= ink.bottom());
        // Off, or without a sticking in the bar, there is no sticking row.
        let off = text_rows_of(groove, TextRows { count: Some(Side::Below), sticking: None });
        assert_eq!(off.text_rows.len(), 1);
        let none =
            text_rows_of("4/4 q q q q", TextRows { sticking: Some(Side::Below), count: None });
        assert!(none.text_rows.is_empty());
    }

    #[test]
    fn a_sticking_row_with_both_hands_is_two_lines_high() {
        use grooph_measure::notation::parse_score;
        let rows = TextRows { sticking: Some(Side::Below), count: Some(Side::Below) };
        // Different hands in the voices of one column are both hands too.
        for text in ["4/4 q@R q@RL q@L q", "4/4 S:q@R S:q r:h ; FT:q@L r:q r:h"] {
            let placed = text_rows_of(text, rows);
            let sticking = &placed.text_rows[0];
            assert_eq!(sticking.lines.len(), 2, "{text}");
            assert!(sticking.lines[0] < sticking.lines[1], "R above L");
            assert!(placed.text_rows[1].top() >= sticking.bottom());
        }
        // Every row of the staff gets the room of the tallest.
        let rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(600.0, 400.0));
        let opts = StaffOpts { text_rows: rows, ..opts(20.0, rect) };
        let room = |text: &str| build_staff_layout(&parse_score(text).unwrap(), &opts).room;
        let one = room("4/4 q@R q@L q q");
        let two = room("4/4 q@R q@L q q | q@RL q q q");
        assert!((two.below - one.below - crate::text_rows::LINE_EM).abs() < 1e-4);
        assert!(room("4/4 q q q q").below < one.below);
        let above = TextRows { sticking: Some(Side::Above), count: None };
        let opts = StaffOpts { text_rows: above, ..opts.clone() };
        let high = build_staff_layout(&parse_score("4/4 q@RL q q q").unwrap(), &opts);
        let placed = &high.systems[0].measures[0];
        assert!(placed.text_rows[0].top() >= placed.rect.top());
        assert!(placed.text_rows[0].bottom() <= ink_of(placed).top());
    }

    #[test]
    fn an_empty_bar_shows_one_whole_rest_in_its_middle() {
        use crate::glyphs::REST_WHOLE;
        use grooph_measure::notation::parse_score;
        let em = 20.0;
        let rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1200.0, 400.0));
        let on = StaffOpts { bar_rests: true, ..opts(em, rect) };
        for meter in [
            "4/4 r:h r:h | q r:q h",
            "3/4 r:h r:q | q r:h",
            "6/8 r:q. r:q. | e r:e r:e r:q.",
            "2/4 r:h | q q",
            "7/8 r:q r:q. r:q | e r:e r:q. r:q",
        ] {
            let score = parse_score(meter).unwrap();
            let staff = build_staff_layout(&score, &on);
            let placed = staff.placed(0).unwrap();
            let notes = &placed.layout().notes;
            // Every beat keeps its layout, the first one draws the rest.
            assert_eq!(notes.len(), score.measures()[0].first_voice().beats().len(), "{meter}");
            assert_eq!(notes[0].head.glyph, REST_WHOLE, "{meter}");
            assert!(notes.iter().all(|n| n.dots.is_empty()), "{meter}");
            assert!(notes[1..].iter().all(|n| n.hidden && n.glyphs().next().is_none()), "{meter}");
            let area = (placed.layout().notes_left_edge + placed.rect.right()) / 2.0;
            assert!((notes[0].head.ink().center().x - area).abs() < 1.0, "{meter} centred");
            // It hangs from the line.
            let ink = notes[0].head.ink();
            let line =
                on.measure_opts(placed.rect, placed.y_offset, false, false, placed.staff).y_of(0);
            assert!(ink.top() <= line && ink.bottom() > line, "{meter} hangs from the line");
            // A measure with a note keeps its rests.
            let other = &staff.placed(1).unwrap().layout().notes;
            assert!(other.iter().all(|n| !n.hidden));
        }
        // The hidden beats keep their places: taps and the editor's cursor
        // still find each beat.
        let score = parse_score("3/4 r:h r:q").unwrap();
        let staff = build_staff_layout(&score, &on);
        let notes = &staff.placed(0).unwrap().layout().notes;
        for (i, note) in notes.iter().enumerate() {
            assert_eq!(hit_test_staff(&staff, note.center), Some((0, i)));
        }
        // Off (the metronome) and in triplets, the rests stay as written.
        let score = parse_score("4/4 r:h r:h").unwrap();
        let off = build_staff_layout(&score, &opts(em, rect));
        assert!(off.placed(0).unwrap().layout().notes.iter().all(|n| !n.hidden));
        let triplets = parse_score("2/4 r:t4 r:t4 r:t4").unwrap();
        let staff = build_staff_layout(&triplets, &on);
        assert!(staff.placed(0).unwrap().layout().notes.iter().all(|n| !n.hidden));
    }
    /// Each row's height, from the top of its rect.
    fn row_heights(layout: &StaffLayout) -> Vec<f32> {
        layout.systems.iter().map(|s| s.rect.height()).collect()
    }

    /// Eight bars of quarters, laid out four rows of two bars each.
    fn eight_bars() -> (Score, StaffOpts) {
        let text = ["4/4 q q q q"; 8].join(" | ");
        let score = grooph_measure::notation::parse_score(&text).unwrap();
        let o = opts(20.0, Rect::from_min_size(Pos2::ZERO, egui::vec2(420.0, 2000.0)));
        (score, o)
    }

    #[test]
    fn a_row_with_a_tempo_change_gets_room_for_its_mark_above() {
        let (mut score, o) = eight_bars();
        let plain = build_staff_layout(&score, &o);
        assert!(plain.systems.len() > 1);
        let second_row = plain.systems[1].measures[0].measure_idx;
        score.set_tempo_change(second_row, Some(96));
        let marked = build_staff_layout(&score, &o);
        let (before, after) = (row_heights(&plain), row_heights(&marked));
        assert!(after[1] > before[1], "{before:?} → {after:?}");
        assert_eq!(after[0], before[0]);
    }

    #[test]
    fn law_row_height_without_marks_over_random_changes() {
        let mut rng = grooph_measure::generator::Rng::new(385);
        let (plain_score, o) = eight_bars();
        let plain = build_staff_layout(&plain_score, &o);
        for _ in 0..20 {
            let mut score = plain_score.clone();
            for idx in 1..score.len() {
                if rng.chance(0.2) {
                    score.set_tempo_change(idx, Some(40 + rng.below(200) as u32));
                }
            }
            let marked = build_staff_layout(&score, &o);
            assert_eq!(marked.systems.len(), plain.systems.len());
            for (row, (with, without)) in marked.systems.iter().zip(&plain.systems).enumerate() {
                let changes =
                    with.measures.iter().any(|m| score.tempo_change(m.measure_idx).is_some());
                if !changes {
                    assert_eq!(with.rect.height(), without.rect.height(), "row {row}");
                }
            }
        }
    }

    /// The layout without section marks as recorded on origin/main before
    /// #403 (`GROOPH_BLESS_GOLDEN=1` wrote it there; it is not written
    /// again since).
    const GOLDEN_NO_MARKS: &str = include_str!("golden/no_marks.txt");

    /// The scores and options the golden layout is recorded for: the one
    /// line and the kit, several meters, tempo changes, chords, the rows of
    /// text above, below and off, and a staff shrunk to the floor.
    fn golden_cases() -> Vec<(&'static str, Score, StaffOpts)> {
        use grooph_measure::chord::ChordProgression;
        use grooph_measure::notation::parse_score;
        let bar =
            "4/4 >CR-K:e@R H:e@L Ho-S:e@R H:e@L >S-H:e@R H:e@L S-H:e@R H:e@L ; K:q r:q K:q r:q";
        let groove = &format!("kit {bar}");
        let kit_two = "kit 4/4 >S-H:q H:q (S):e H:e H:q ; K:h r:q K:q | \
                       4/4 H:e H:e r:q H:h ; K:q r:q K:h";
        let line = "4/4 >q (e) e t8 t8 t8 q | 3/4 q q q | 7/8 e. s e e e s s e";
        let meters = "5/4 q q q q q | 6/8 e e e e e e | 2/4 s s s s e e | 4/4 q q q q";
        let wide = Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(420.0, 2000.0));
        let base = opts(20.0, wide);
        let above = TextRows { sticking: Some(Side::Above), count: Some(Side::Above) };
        let below = TextRows { sticking: Some(Side::Below), count: Some(Side::Below) };
        let chords = Some(ChordProgression::parse("Am F|C G").unwrap());
        let score = |text: &str, tempo: &[(usize, u32)]| {
            let mut score = parse_score(text).unwrap();
            for &(idx, bpm) in tempo {
                score.set_tempo_change(idx, Some(bpm));
            }
            score
        };
        let eight = ["4/4 q q q q"; 8].join(" | ");
        vec![
            ("line", score(line, &[]), base.clone()),
            ("line meters", score(meters, &[(2, 90)]), base.clone()),
            ("kit two voices", score(kit_two, &[]), base.clone()),
            ("kit text above", score(groove, &[]), StaffOpts { text_rows: above, ..base.clone() }),
            ("kit text below", score(groove, &[]), StaffOpts { text_rows: below, ..base.clone() }),
            (
                "kit split sides",
                score(&format!("{groove} | {bar}"), &[(1, 132)]),
                StaffOpts {
                    text_rows: TextRows { sticking: Some(Side::Above), count: Some(Side::Below) },
                    ..base.clone()
                },
            ),
            ("eight bars tempo", score(&eight, &[(2, 96), (5, 140)]), base.clone()),
            (
                "chords",
                score(&eight, &[(3, 72)]),
                StaffOpts { chords: chords.clone(), ..base.clone() },
            ),
            (
                "chords from one, count above",
                score(line, &[]),
                StaffOpts {
                    chords: chords.clone(),
                    chords_from: 1,
                    text_rows: TextRows { count: Some(Side::Above), sticking: None },
                    ..base.clone()
                },
            ),
            (
                "kit chords sticking above",
                score(&format!("{kit_two} | {bar}"), &[(2, 60)]),
                StaffOpts {
                    chords,
                    text_rows: TextRows { sticking: Some(Side::Above), count: None },
                    ..base.clone()
                },
            ),
            (
                "shrunk to the floor",
                score("4/4 th th th th th th th th th th th th th th th th s s s s q", &[(0, 80)]),
                opts(20.0, Rect::from_min_size(Pos2::new(5.0, 7.0), egui::vec2(120.0, 600.0))),
            ),
        ]
    }

    /// The numbers of `layout` that a section mark must leave as they are,
    /// one item a line, each float to three places.
    fn golden(name: &str, layout: &StaffLayout) -> String {
        use std::fmt::Write;
        let r = |r: Rect| format!("[{:.3} {:.3} {:.3} {:.3}]", r.min.x, r.min.y, r.max.x, r.max.y);
        let p = |p: Pos2| format!("({:.3} {:.3})", p.x, p.y);
        let mut out = String::new();
        let o = &mut out;
        writeln!(o, "case {name}").unwrap();
        writeln!(o, "scale {:.3}", layout.scale).unwrap();
        writeln!(o, "room {:.3} {:.3}", layout.room.above, layout.room.below).unwrap();
        writeln!(o, "size {:.3} {:.3}", layout.total_size.x, layout.total_size.y).unwrap();
        for (i, system) in layout.systems.iter().enumerate() {
            writeln!(o, "system {i} {} {:.3}", r(system.rect), system.y_baseline).unwrap();
            for placed in &system.measures {
                writeln!(
                    o,
                    " bar {} {} {:.3} clef {} ts {}",
                    placed.measure_idx,
                    r(placed.rect),
                    placed.y_offset,
                    placed.show_clef,
                    placed.show_time_signature
                )
                .unwrap();
                for (v, voice) in placed.voices.iter().enumerate() {
                    let notes: Vec<String> = voice
                        .notes
                        .iter()
                        .map(|n| format!("{}{}", p(n.center), if n.hidden { "h" } else { "" }))
                        .collect();
                    writeln!(o, "  voice {v} {}", notes.join(" ")).unwrap();
                }
                for row in &placed.text_rows {
                    let lines: Vec<String> = row.lines.iter().map(|y| format!("{y:.3}")).collect();
                    writeln!(
                        o,
                        "  text {:?} {:?} {} {:.3}",
                        row.kind,
                        row.side,
                        lines.join(" "),
                        row.line_height
                    )
                    .unwrap();
                }
                for chord in &placed.chords {
                    writeln!(o, "  chord {} {:.3} {:.3}", chord.symbol, chord.x, chord.size)
                        .unwrap();
                }
                if let Some(mark) = &placed.tempo_mark {
                    writeln!(
                        o,
                        "  tempo {} {} {} {} {:.3}",
                        mark.bpm,
                        r(mark.rect),
                        p(mark.note.origin),
                        p(mark.text_pos),
                        mark.text_size
                    )
                    .unwrap();
                }
            }
        }
        out
    }

    /// A score without section marks is laid out as on origin/main before
    /// #403, number for number, over every case of [`golden_cases`].
    #[test]
    fn law_no_marks_same_layout_matches_the_golden_layout_recorded_on_main() {
        let got: String = golden_cases()
            .iter()
            .map(|(name, score, o)| {
                assert!(score.annotations().is_empty(), "{name}");
                golden(name, &build_staff_layout(score, o))
            })
            .collect();
        if std::env::var_os("GROOPH_BLESS_GOLDEN").is_some() {
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/golden/no_marks.txt");
            std::fs::write(path, &got).unwrap();
            return;
        }
        for (i, (want, got)) in GOLDEN_NO_MARKS.lines().zip(got.lines()).enumerate() {
            assert_eq!(got, want, "line {} of the golden layout", i + 1);
        }
        assert_eq!(got.lines().count(), GOLDEN_NO_MARKS.lines().count());
    }

    #[test]
    fn law_no_marks_same_layout_places_no_section_mark_in_any_golden_case() {
        for (name, score, o) in golden_cases() {
            let staff = build_staff_layout(&score, &o);
            let marked = staff.systems.iter().flat_map(|s| &s.measures);
            assert!(marked.clone().all(|p| p.section_mark.is_none()), "{name}");
        }
    }

    /// `score` with `marks` (bar, text) set as its section marks.
    fn with_marks(mut score: Score, marks: &[(usize, &str)]) -> Score {
        for &(bar, text) in marks {
            score.set_section(bar, text).unwrap();
        }
        score
    }

    /// The placed section mark of bar `idx`, which must have one.
    fn mark_at(staff: &StaffLayout, idx: MeasureIdx) -> &PlacedSectionMark {
        let placed = staff.placed(idx).unwrap();
        placed.section_mark.as_ref().unwrap_or_else(|| panic!("bar {idx} has no section mark"))
    }

    /// Whether `a` and `b` share more than an edge.
    fn overlap(a: Rect, b: Rect) -> bool {
        a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
    }

    /// Everything of `placed` a section mark must keep clear of: its rows of
    /// text over the whole bar, each chord from its x to the bar's end, the
    /// ink of every note of every voice and the tempo mark.
    fn what_a_mark_clears(placed: &PlacedMeasure) -> Vec<(String, Rect)> {
        let bar = placed.rect;
        let rows = placed.text_rows.iter().map(|row| {
            let r = Rect::from_x_y_ranges(bar.x_range(), row.top()..=row.bottom());
            (format!("{:?} row", row.kind), r)
        });
        let chord_row = placed.text_rows.iter().find(|r| r.kind == TextRowKind::Chord);
        let chords = placed.chords.iter().map(move |c| {
            let row = chord_row.expect("chords have their row");
            let r = Rect::from_x_y_ranges(c.x..=bar.right(), row.top()..=row.bottom());
            (format!("chord {}", c.symbol), r)
        });
        let ink = placed.voices.iter().flat_map(note_inks).map(|r| ("note ink".to_owned(), r));
        let tempo = placed.tempo_mark.iter().map(|m| ("tempo mark".to_owned(), m.rect));
        rows.chain(chords).chain(ink).chain(tempo).collect()
    }

    use crate::text_rows::TextRowKind;

    #[test]
    fn a_section_mark_sits_at_the_start_of_its_bar_in_a_band_above_its_row() {
        let (score, o) = eight_bars();
        let mut score = with_marks(score, &[(0, "A"), (2, "B")]);
        score.set_tempo_change(2, Some(96));
        let staff = build_staff_layout(&score, &o);
        assert_eq!(staff.scale, 1.0, "em 20 as asked");
        let first = staff.placed(0).unwrap();
        let mark = mark_at(&staff, 0);
        let top = staff.systems[0].rect.top();
        // At em 20: its box 15 high from the row's top, the bar 19 below
        // it, 2 px past the bar's left, "A" 6.5 wide and 3 padding a side.
        assert_eq!(mark.measure_idx, 0);
        assert_eq!((mark.text.as_str(), mark.full_text.as_str()), ("A", "A"));
        assert!((mark.rect.top() - top).abs() < 1e-3, "{mark:?}");
        assert!((mark.rect.height() - 15.0).abs() < 1e-3, "{mark:?}");
        assert!((first.rect.top() - (top + 19.0)).abs() < 1e-3, "{:?}", first.rect);
        assert!((mark.rect.left() - (first.rect.left() + 2.0)).abs() < 1e-3, "{mark:?}");
        assert!((mark.rect.width() - 12.5).abs() < 1e-3, "{mark:?}");
        assert!((mark.text_size - 10.0).abs() < 1e-3, "{mark:?}");
        // A bar without a mark has none.
        assert!(staff.placed(1).unwrap().section_mark.is_none());
        assert!((3..8).all(|i| staff.placed(i).unwrap().section_mark.is_none()));
        // Over a tempo change: the mark on top, then the tempo's band (14).
        let row = staff.systems.iter().find(|s| s.measures[0].measure_idx == 2).unwrap();
        let third = &row.measures[0];
        let mark = mark_at(&staff, 2);
        assert_eq!(mark.text, "B");
        assert!((mark.rect.top() - row.rect.top()).abs() < 1e-3, "{mark:?}");
        let tempo = third.tempo_mark.as_ref().unwrap();
        assert!((tempo.rect.top() - (row.rect.top() + 19.0)).abs() < 1e-3, "{tempo:?}");
        assert!((third.rect.top() - (row.rect.top() + 33.0)).abs() < 1e-3, "{:?}", third.rect);
    }

    #[test]
    fn a_section_mark_lies_above_the_chords_the_text_rows_and_the_notes_however_they_are_set() {
        use grooph_measure::chord::ChordProgression;
        use grooph_measure::notation::parse_score;
        let groove = "kit 4/4 >CR-K:e@R H:e@L Ho-S:e@R H:e@L >S-H:e@R H:e@L S-H:e@R H:e@L ; \
                      K:q r:q K:q r:q | 4/4 >CR:q@RL S:q@R H:q@L S:q@R ; K:h K:h";
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 800.0));
        let progression = ChordProgression::parse("Am7/G F#m7b5|C").unwrap();
        for bits in 0..16u8 {
            let above = |bit: u8| (bits & bit != 0).then_some(Side::Above);
            let text_rows = TextRows { count: above(1), sticking: above(2) };
            let chords = (bits & 4 != 0).then(|| progression.clone());
            let o = StaffOpts { text_rows, chords, ..opts(20.0, rect) };
            let mut score = with_marks(parse_score(groove).unwrap(), &[(1, "Chorus")]);
            if bits & 8 != 0 {
                score.set_tempo_change(1, Some(144));
            }
            let staff = build_staff_layout(&score, &o);
            let placed = staff.placed(1).unwrap();
            let mark = mark_at(&staff, 1);
            for (what, r) in what_a_mark_clears(placed) {
                assert!(mark.rect.bottom() <= r.top() + 1e-3, "{bits:04b}: over the {what}");
                assert!(!overlap(mark.rect, r), "{bits:04b}: on the {what} {r:?}, {mark:?}");
            }
        }
    }

    #[test]
    fn a_row_with_a_section_mark_is_taller_by_its_band_and_the_others_keep_their_height() {
        let (score, o) = eight_bars();
        let plain = build_staff_layout(&score, &o);
        let before = row_heights(&plain);
        let second = plain.systems[1].measures[0].measure_idx;
        let marked = build_staff_layout(&with_marks(score.clone(), &[(second, "Verse")]), &o);
        let after = row_heights(&marked);
        assert!((after[1] - (before[1] + 19.0)).abs() < 1e-3, "{before:?} → {after:?}");
        for row in (0..before.len()).filter(|&r| r != 1) {
            assert_eq!(after[row], before[row], "row {row}");
        }
        // Over a tempo change too: both bands.
        let mut both = with_marks(score, &[(second, "Verse")]);
        both.set_tempo_change(second, Some(96));
        let after = row_heights(&build_staff_layout(&both, &o));
        assert!((after[1] - (before[1] + 19.0 + 14.0)).abs() < 1e-3, "{before:?} → {after:?}");
    }

    #[test]
    fn a_long_section_mark_shrinks_then_cuts_its_text_to_stay_in_its_row() {
        use grooph_measure::notation::parse_score;
        let o = opts(20.0, Rect::from_min_size(Pos2::ZERO, egui::vec2(240.0, 600.0)));
        let place = |text: &str| {
            let staff =
                build_staff_layout(&with_marks(parse_score("2/4 q q").unwrap(), &[(0, text)]), &o);
            let em = 20.0 * staff.scale;
            let row = staff.systems[0].rect;
            (mark_at(&staff, 0).clone(), em, row)
        };
        // Room for it: the whole text at full size.
        let (verse, em, row) = place("Verse");
        assert_eq!(verse.text, "Verse");
        assert!((verse.text_size - SECTION_TEXT_EM * em).abs() < 1e-3, "{verse:?}");
        assert!(verse.rect.right() <= row.right() + 1e-3);
        // Too wide at full size, not at half: the whole text, smaller, the
        // box ending at the row's end.
        let medium = "Pre-chorus into the bridge with the long fill"; // 45 characters
        let (mark, em, row) = place(medium);
        assert_eq!(mark.text, medium);
        let room = row.right() - row.left() - (SECTION_INSET_EM + 2.0 * SECTION_PAD_EM) * em;
        let size = room / (medium.chars().count() as f32 * SECTION_CHAR_EM);
        assert!(size < SECTION_TEXT_EM * em && size >= MIN_SECTION_SCALE * SECTION_TEXT_EM * em);
        assert!((mark.text_size - size).abs() < 1e-2, "{mark:?}, want size {size}");
        assert!(mark.rect.right() <= row.right() + 1e-3, "{mark:?}");
        // Too wide even at half size: half size, cut, still in the row.
        let long = "Interlude: the long fill over the toms, then the stop time and the hits with the horns before the last chorus and the coda"; // 122 characters
        let (mark, em, row) = place(long);
        assert_eq!(mark.full_text, long);
        assert!((mark.text_size - MIN_SECTION_SCALE * SECTION_TEXT_EM * em).abs() < 1e-3);
        assert!(mark.text.ends_with('…'), "{mark:?}");
        assert!(long.starts_with(mark.text.trim_end_matches('…')), "{mark:?}");
        assert!(mark.rect.right() <= row.right() + 1e-3, "{mark:?}");
    }

    /// A mark "A" at em 20 over a bar from 0 to `width`, as placed.
    fn hand_placed(text: &str, width: f32) -> PlacedSectionMark {
        PlacedSectionMark {
            measure_idx: 0,
            full_text: text.to_owned(),
            text: text.to_owned(),
            rect: Rect::from_min_size(Pos2::new(2.0, 0.0), egui::vec2(12.5, 15.0)),
            text_size: 10.0,
            bar_left: 0.0,
            bar_right: width,
            row_right: width,
            em: 20.0,
        }
    }

    #[test]
    fn a_mark_cleared_of_the_barlines_fits_between_them() {
        let short = hand_placed("A", 420.0);
        // Past a flag on the left barline: 28 further right, as it was.
        let left = short.clear_of(MarkClear { left: 28.0, right: 0.0 }).unwrap();
        assert_eq!(left.rect, short.rect.translate(egui::vec2(28.0, 0.0)));
        assert_eq!((left.text.as_str(), left.text_size), ("A", 10.0));
        // A flag on the right barline leaves a short mark where it is.
        let right = short.clear_of(MarkClear { left: 0.0, right: 28.0 }).unwrap();
        assert_eq!(right.rect, short.rect);
        // A long one ends before it, from where it starts.
        let long = "Interlude: the long fill over the toms, then the stop time and the hits with the horns before the last chorus and the coda"; // 122 characters
        let wide = hand_placed(long, 420.0);
        let right = wide.clear_of(MarkClear { left: 0.0, right: 28.0 }).unwrap();
        assert!((right.rect.left() - 2.0).abs() < 1e-3, "{right:?}");
        assert!(right.rect.right() <= 392.0 + 1e-3, "{right:?}");
        // Between both flags of a one-bar loop: half size, cut.
        let both = wide.clear_of(MarkClear { left: 28.0, right: 28.0 }).unwrap();
        assert!((both.rect.left() - 30.0).abs() < 1e-3, "{both:?}");
        assert!(both.rect.right() <= 392.0 + 1e-3, "{both:?}");
        assert!((both.text_size - 5.0).abs() < 1e-3, "{both:?}");
        assert!(both.text.ends_with('…'), "{both:?}");
        // A bar too narrow for even "…" between them shows none.
        let narrow = hand_placed("A", 60.0);
        assert_eq!(narrow.clear_of(MarkClear { left: 28.0, right: 28.0 }), None);
    }

    #[test]
    fn moving_a_staff_moves_its_section_mark_with_it() {
        let (score, o) = eight_bars();
        let mut staff = build_staff_layout(&with_marks(score, &[(3, "Bridge")]), &o);
        let before = mark_at(&staff, 3).clone();
        let d = egui::vec2(7.0, -31.0);
        staff.translate(d);
        let after = mark_at(&staff, 3);
        assert_eq!(after.rect, before.rect.translate(d));
        assert_eq!(
            (after.bar_left, after.bar_right, after.row_right),
            (before.bar_left + d.x, before.bar_right + d.x, before.row_right + d.x)
        );
    }

    #[test]
    fn a_tap_on_a_section_mark_is_a_tap_on_its_bar() {
        let (score, o) = eight_bars();
        let score = with_marks(score, &[(2, "A")]);
        let staff = build_staff_layout(&score, &o);
        let at = mark_at(&staff, 2).rect.center();
        assert_eq!(hit_test_bar(&staff, at).map(|(idx, _)| idx), Some(2));
        assert_eq!(hit_test_head(&staff, at, &score).map(|h| h.measure_idx), Some(2));
    }

    /// A random text of 1 to 60 characters.
    fn random_text(rng: &mut grooph_measure::generator::Rng) -> String {
        let letters: Vec<char> = "ABCDEFGHIJ klmnopqrstuvwxyz-12#'".chars().collect();
        let n = 1 + rng.below(60);
        let text: String = (0..n).map(|_| letters[rng.below(letters.len())]).collect();
        match text.trim() {
            "" => "X".to_owned(),
            t => t.to_owned(),
        }
    }

    /// Random scores with random section marks, tempo changes, rows of text
    /// and chords: the one line and the kit.
    fn random_marked(seed: u64, n: usize) -> Vec<(Score, StaffOpts)> {
        use grooph_measure::chord::ChordProgression;
        use grooph_measure::notation::parse_score;
        let mut rng = grooph_measure::generator::Rng::new(seed);
        let line = ["4/4 q q q q", "3/4 e e q q", "4/4 >q (e) e t8 t8 t8 q", "6/8 e e e e e e"];
        let kit = [
            "4/4 >CR-K:e@R H:e@L Ho-S:e@R H:e@L >S-H:e@R H:e@L S-H:e@R H:e@L ; K:q r:q K:q r:q",
            "4/4 H:e H:e r:q H:h ; K:q r:q K:h",
        ];
        let side = |rng: &mut grooph_measure::generator::Rng| match rng.below(3) {
            0 => None,
            1 => Some(Side::Above),
            _ => Some(Side::Below),
        };
        (0..n)
            .map(|_| {
                let bars = 1 + rng.below(6);
                let on_kit = rng.chance(0.5);
                let text: Vec<&str> = (0..bars)
                    .map(|_| match on_kit {
                        true => kit[rng.below(kit.len())],
                        false => line[rng.below(line.len())],
                    })
                    .collect();
                let text =
                    if on_kit { format!("kit {}", text.join(" | ")) } else { text.join(" | ") };
                let mut score = parse_score(&text).unwrap();
                for bar in 0..bars {
                    if rng.chance(0.5) {
                        score.set_section(bar, &random_text(&mut rng)).unwrap();
                    }
                    if bar > 0 && rng.chance(0.3) {
                        score.set_tempo_change(bar, Some(40 + rng.below(200) as u32));
                    }
                }
                let width = 140.0 + rng.below(500) as f32;
                let rect = Rect::from_min_size(Pos2::new(3.0, 5.0), egui::vec2(width, 3000.0));
                let o = StaffOpts {
                    text_rows: TextRows { count: side(&mut rng), sticking: side(&mut rng) },
                    chords: rng
                        .chance(0.5)
                        .then(|| ChordProgression::parse("Am7 D9|Gmaj7/B").unwrap()),
                    ..opts(20.0, rect)
                };
                (score, o)
            })
            .collect()
    }

    #[test]
    fn law_section_mark_on_its_bar_holds_over_random_scores() {
        for (score, o) in random_marked(4031, 40) {
            let staff = build_staff_layout(&score, &o);
            for i in 0..score.len() {
                let placed = staff.placed(i).unwrap();
                let placed =
                    placed.section_mark.as_ref().map(|m| (m.measure_idx, m.full_text.as_str()));
                assert_eq!(placed, score.section_mark(i).map(|t| (i, t)), "bar {i} of {score:?}");
            }
        }
    }

    #[test]
    fn law_marks_do_not_overlap_over_random_scores() {
        for (score, o) in random_marked(4032, 40) {
            let staff = build_staff_layout(&score, &o);
            for i in (0..score.len()).filter(|&i| score.section_mark(i).is_some()) {
                let placed = staff.placed(i).unwrap();
                let mark = mark_at(&staff, i);
                for (what, r) in what_a_mark_clears(placed) {
                    assert!(!overlap(mark.rect, r), "bar {i}: on the {what} {r:?}, {mark:?}");
                }
            }
        }
    }

    #[test]
    fn law_section_mark_within_row_as_placed_and_cleared_over_random_scores() {
        let mut rng = grooph_measure::generator::Rng::new(4033);
        for (score, o) in random_marked(4033, 40) {
            let staff = build_staff_layout(&score, &o);
            for system in &staff.systems {
                for placed in &system.measures {
                    let Some(mark) = placed.section_mark.as_ref().or_else(|| {
                        score.section_mark(placed.measure_idx).map(|_| panic!("unplaced mark"))
                    }) else {
                        continue;
                    };
                    let within = |m: &PlacedSectionMark, right: f32| {
                        m.rect.left() >= placed.rect.left() - 1e-3 && m.rect.right() <= right + 1e-3
                    };
                    assert!(within(mark, system.rect.right()), "{mark:?} in {:?}", system.rect);
                    let clear = MarkClear {
                        left: if rng.chance(0.5) { 28.0 } else { 0.0 },
                        right: if rng.chance(0.5) { 28.0 } else { 0.0 },
                    };
                    if let Some(cleared) = mark.clear_of(clear) {
                        let right = match clear.right > 0.0 {
                            true => placed.rect.right() - clear.right,
                            false => system.rect.right(),
                        };
                        assert!(within(&cleared, right), "{cleared:?} cleared {clear:?}");
                        assert!(cleared.rect.left() >= placed.rect.left() + clear.left - 1e-3);
                    }
                }
            }
        }
    }

    /// [`random_marked`] with line breaks put into the texts of its marks.
    fn random_marked_with_breaks(seed: u64, n: usize) -> Vec<(Score, StaffOpts)> {
        let mut rng = grooph_measure::generator::Rng::new(seed);
        let breaks = ["\n", "\r\n", "\n\n", " \n ", "\u{2028}", "\t"];
        random_marked(seed, n)
            .into_iter()
            .map(|(mut score, o)| {
                for bar in 0..score.len() {
                    let Some(text) = score.section_mark(bar).map(str::to_owned) else { continue };
                    let mut broken = String::new();
                    for c in text.chars() {
                        broken.push(c);
                        if rng.chance(0.3) {
                            broken.push_str(breaks[rng.below(breaks.len())]);
                        }
                    }
                    score.set_section(bar, &format!("{broken}x")).unwrap();
                }
                (score, o)
            })
            .collect()
    }

    #[test]
    fn a_section_mark_with_line_breaks_is_set_on_one_line_in_its_box() {
        let (score, o) = eight_bars();
        let score = with_marks(score, &[(0, "A\nB\r\nC\n\nD"), (1, "ABCD")]);
        let staff = build_staff_layout(&score, &o);
        let broken = mark_at(&staff, 0);
        assert_eq!(broken.text, "A B C D");
        assert_eq!(broken.full_text, "A\nB\r\nC\n\nD", "the score's text, as written");
        assert_eq!(broken.rect.height(), SECTION_BOX_EM * o.em * staff.scale);
        let cleared = broken.clear_of(MarkClear { left: 28.0, right: 0.0 }).unwrap();
        assert!(!cleared.text.contains(['\n', '\r']), "{cleared:?}");
    }

    #[test]
    fn law_section_mark_on_its_bar_holds_with_line_breaks_in_the_text() {
        for (score, o) in random_marked_with_breaks(4041, 40) {
            let staff = build_staff_layout(&score, &o);
            for i in 0..score.len() {
                let placed = staff.placed(i).unwrap();
                let placed =
                    placed.section_mark.as_ref().map(|m| (m.measure_idx, m.full_text.as_str()));
                assert_eq!(placed, score.section_mark(i).map(|t| (i, t)), "bar {i} of {score:?}");
            }
        }
    }

    #[test]
    fn law_marks_do_not_overlap_with_line_breaks_in_the_text() {
        for (score, o) in random_marked_with_breaks(4042, 40) {
            let staff = build_staff_layout(&score, &o);
            for i in (0..score.len()).filter(|&i| score.section_mark(i).is_some()) {
                let placed = staff.placed(i).unwrap();
                let mark = mark_at(&staff, i);
                assert!(!mark.text.contains(['\n', '\r', '\u{2028}']), "{mark:?}");
                let one_line = SECTION_BOX_EM * o.em * staff.scale;
                assert!((mark.rect.height() - one_line).abs() < 1e-3, "{mark:?}");
                for (what, r) in what_a_mark_clears(placed) {
                    assert!(!overlap(mark.rect, r), "bar {i}: on the {what} {r:?}, {mark:?}");
                }
            }
        }
    }

    #[test]
    fn law_section_mark_within_row_with_line_breaks_in_the_text() {
        for (score, o) in random_marked_with_breaks(4043, 40) {
            let staff = build_staff_layout(&score, &o);
            for system in &staff.systems {
                for placed in &system.measures {
                    let Some(mark) = placed.section_mark.as_ref() else { continue };
                    for clear in [MarkClear::default(), MarkClear { left: 28.0, right: 28.0 }] {
                        let Some(m) = mark.clear_of(clear) else { continue };
                        let right = match clear.right > 0.0 {
                            true => placed.rect.right() - clear.right,
                            false => system.rect.right(),
                        };
                        assert!(m.rect.left() >= placed.rect.left() + clear.left - 1e-3, "{m:?}");
                        assert!(m.rect.right() <= right + 1e-3, "{m:?} cleared {clear:?}");
                        assert!(!m.text.contains(['\n', '\r', '\u{2028}']), "{m:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn law_marked_row_taller_by_band_over_random_scores() {
        for (score, o) in random_marked(4034, 40) {
            let mut plain = score.clone();
            for i in 0..plain.len() {
                plain.clear_section(i);
            }
            let (with, without) = (build_staff_layout(&score, &o), build_staff_layout(&plain, &o));
            assert_eq!(with.scale, without.scale);
            let band = SECTION_MARK_EM * o.em * with.scale;
            for (row, (a, b)) in with.systems.iter().zip(&without.systems).enumerate() {
                let marked = a.measures.iter().any(|m| score.section_mark(m.measure_idx).is_some());
                let want = b.rect.height() + if marked { band } else { 0.0 };
                assert!((a.rect.height() - want).abs() < 1e-3, "row {row}: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn law_translate_moves_marks_over_random_scores_and_moves() {
        let mut rng = grooph_measure::generator::Rng::new(4035);
        for (score, o) in random_marked(4035, 30) {
            let mut staff = build_staff_layout(&score, &o);
            let before: Vec<PlacedSectionMark> = (0..score.len())
                .filter(|&i| score.section_mark(i).is_some())
                .map(|i| mark_at(&staff, i).clone())
                .collect();
            let d = egui::vec2(rng.below(200) as f32 - 100.0, rng.below(400) as f32 - 200.0);
            staff.translate(d);
            for mark in before {
                let after = mark_at(&staff, mark.measure_idx);
                assert_eq!(after.rect, mark.rect.translate(d), "by {d:?}");
                assert_eq!(after.row_right, mark.row_right + d.x);
            }
        }
    }
}

#[cfg(test)]
mod chord_tests {
    use super::*;
    use crate::chords::MIN_CHORD_SCALE;
    use crate::text_rows::{Side, TEXT_SIZE_EM, TextRowKind};
    use egui::{FontFamily, FontId};
    use grooph_measure::chord::ChordProgression;
    use grooph_measure::notation::parse_score;

    fn opts(chords: Option<ChordProgression>) -> StaffOpts {
        let em = 20.0;
        StaffOpts {
            rect: Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0)),
            font_id: FontId::new(em, FontFamily::Proportional),
            pixels_per_point: 1.0,
            em,
            y_offset: 0.0,
            stem_length_factor: 3.5,
            stem_thickness_factor: 0.1,
            accent_displacement: 0.0,
            min_measure_width_em: 6.0,
            note_width_em: 0.6,
            system_spacing_em: 0.5,
            layout_clef_first: true,
            time_signature_first: false,
            room_below_em: ROOM_BELOW_EM,
            text_rows: TextRows::default(),
            bar_rests: false,
            veil_hidden_rests: false,
            chords,
            chords_from: 0,
        }
    }

    #[test]
    fn without_chords_the_layout_is_the_same_as_before() {
        let score = parse_score("4/4 q q q q | q q q q").unwrap();
        let plain = build_staff_layout(&score, &opts(None));
        for placed in plain.systems.iter().flat_map(|s| &s.measures) {
            assert!(placed.chords.is_empty());
            assert!(placed.text_rows.iter().all(|r| r.kind != TextRowKind::Chord));
        }
    }

    #[test]
    fn chords_are_placed_at_their_ticks_in_a_row_above_the_bar() {
        let score = parse_score("4/4 q q q q | q q q q").unwrap();
        let progression = ChordProgression::parse("Am F|C").unwrap();
        let staff = build_staff_layout(&score, &opts(Some(progression)));
        let bar = |i| staff.placed(i).unwrap();

        // Bar 0 has two chords: the second starts half way through the bar.
        let first = bar(0);
        let symbols: Vec<&str> = first.chords.iter().map(|c| c.symbol.as_str()).collect();
        assert_eq!(symbols, ["Am", "F"]);
        let half = first.ticks.x_at_tick(f64::from(first.ticks.bar_ticks()) / 2.0);
        assert!((first.chords[1].x - half).abs() < 1e-3);
        assert!(first.chords[0].x < first.chords[1].x);

        // Bar 1 has the progression's next bar, one chord at the bar's start.
        let second = bar(1);
        assert_eq!(second.chords.len(), 1);
        assert_eq!(second.chords[0].symbol, "C");
        assert!((second.chords[0].x - second.ticks.x_at_tick(0.0)).abs() < 1e-3);

        // The symbols have a row of their own above the bar, and the notes
        // stay where they were.
        let row = first.text_rows.iter().find(|r| r.kind == TextRowKind::Chord).unwrap();
        assert_eq!(row.side, Side::Above);
        assert!(row.bottom() <= first.layout().notes_ink().map_or(f32::MAX, |r| r.top()));
    }

    #[test]
    fn a_chord_row_fits_the_room_above_the_staff() {
        // Stems up reach the room above the staff already: the row above the
        // notes fits in it, and the staff's other rows keep their room.
        let score = parse_score("4/4 q q q q").unwrap();
        let plain = build_staff_layout(&score, &opts(None));
        let chorded =
            build_staff_layout(&score, &opts(Some(ChordProgression::parse("Am").unwrap())));
        assert_eq!(chorded.room, plain.room);
        let placed = chorded.placed(0).unwrap();
        let row = placed.text_rows.iter().find(|r| r.kind == TextRowKind::Chord).unwrap();
        assert!(row.top() >= placed.rect.top());
        assert!(row.bottom() <= placed.layout().notes_ink().unwrap().top());
    }

    #[test]
    fn moving_a_staff_moves_its_chords_with_it() {
        let score = parse_score("4/4 q q q q").unwrap();
        let mut staff =
            build_staff_layout(&score, &opts(Some(ChordProgression::parse("Am").unwrap())));
        let before = staff.placed(0).unwrap().chords[0].x;
        staff.translate(vec2(7.0, 3.0));
        assert!((staff.placed(0).unwrap().chords[0].x - (before + 7.0)).abs() < 1e-3);
    }

    #[test]
    fn the_chords_follow_the_bar_that_plays() {
        // Bars: [Am, F] and [C]. Measure 0 plays bar 1 (C), so measure 1
        // plays bar 2, which wraps to the progression's first bar.
        let score = parse_score("4/4 q q q q | 4/4 q q q q").unwrap();
        let progression = ChordProgression::parse("Am F|C").unwrap();
        let symbols = |from: isize| -> Vec<Vec<String>> {
            let staff = build_staff_layout(
                &score,
                &StaffOpts { chords_from: from, ..opts(Some(progression.clone())) },
            );
            (0..2)
                .map(|i| staff.placed(i).unwrap().chords.iter().map(|c| c.symbol.clone()).collect())
                .collect()
        };
        assert_eq!(symbols(0), [vec!["Am", "F"], vec!["C"]]);
        assert_eq!(symbols(1), [vec!["C"], vec!["Am", "F"]]);
        // A count-in or a stopped transport gives 0 or a negative bar: they
        // wrap too (bar -1 is the progression's last).
        assert_eq!(symbols(-1), [vec!["C"], vec!["Am", "F"]]);
    }

    #[test]
    fn a_crowded_bar_shrinks_its_chords_to_fit_their_room() {
        // A 2/4 bar of 140 px with six long slash chords, each of 9 characters
        // (2.16 em of text at full size). The staff shrinks its em to fit
        // the bar, so the room per chord is a few em: the chords shrink
        // until each fits before the next, above the minimum.
        let score = parse_score("2/4 q q").unwrap();
        let progression = ChordProgression::parse(&["C#m7b5/G#"; 6].join(" ")).unwrap();
        let narrow = StaffOpts {
            rect: Rect::from_min_size(Pos2::ZERO, vec2(140.0, 200.0)),
            ..opts(Some(progression))
        };
        let staff = build_staff_layout(&score, &narrow);
        let chords = &staff.placed(0).unwrap().chords;
        // The text's size is 0.4 em of the staff's (possibly shrunk) em.
        let base = 20.0 * staff.scale * TEXT_SIZE_EM;
        let size = chords[0].size;
        assert!(size < base && size > base * MIN_CHORD_SCALE, "{size} of {base}");
        assert!(chords.iter().all(|c| c.size == size));
        for pair in chords.windows(2) {
            let need = (pair[0].symbol.chars().count() as f32 * 0.7 + 0.5) * size;
            assert!(pair[0].x + need <= pair[1].x + 1e-3, "{chords:?}");
        }
    }

    #[test]
    fn a_bar_too_crowded_even_at_the_minimum_keeps_the_minimum() {
        // Eight of them in the same bar: 17.5 px each, less than the room
        // they need at the minimum, so they keep the minimum and overlap.
        let score = parse_score("2/4 q q").unwrap();
        let progression = ChordProgression::parse(&["C#m7b5/G#"; 8].join(" ")).unwrap();
        let narrow = StaffOpts {
            rect: Rect::from_min_size(Pos2::ZERO, vec2(140.0, 200.0)),
            ..opts(Some(progression))
        };
        let staff = build_staff_layout(&score, &narrow);
        let chords = &staff.placed(0).unwrap().chords;
        let base = 20.0 * staff.scale * TEXT_SIZE_EM;
        assert!(chords.iter().all(|c| (c.size - base * MIN_CHORD_SCALE).abs() < 1e-3));
    }
}
