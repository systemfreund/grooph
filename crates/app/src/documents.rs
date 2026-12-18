//! The documents of the three pages: the metronome's click bar, Practice's
//! generated rhythm and the score tab's own score (written, loaded from the
//! library or opened from a link).
//!
//! Each keeps its score, cursor and undo history ([`Doc`]); Practice's and
//! the score tab's ([`RhythmDoc`]) also their dirty flag and pattern, the
//! metronome's ([`MetronomeDoc`]) every meter's bars. Each page edits its own
//! in place: the metronome's "Edit clicks", Practice's ✏ and the score tab's
//! ✏. The page shown, or the one the More screen was opened from, is
//! [`EditorState::document`]; the staff, the tools and undo work on its
//! document ([`EditorState::doc`]).
//! The generator only ever writes Practice's document (see
//! [`Grooph::generate_new_score`]), so a written score is never replaced by a
//! generated rhythm.
//!
//! [`EditorState::document`]: crate::state::EditorState::document
//! [`EditorState::doc`]: crate::state::EditorState::doc

use crate::metronome_bars::{MetronomeBars, MetronomeDoc};
use crate::score_change::ScoreChange;
use crate::shell::Tab;
use crate::state::EditorState;
use crate::undo::{DEFAULT_UNDO_LIMIT, EditorSnapshot, UndoHistory};
use crate::{Grooph, Mode};
use grooph_measure::{BarRange, Cursor, Score};
use serde::{Deserialize, Serialize};

/// One of the three documents, by the page that shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Document {
    /// The metronome's click bar (with its counter rhythm).
    Metronome,
    /// The generator's rhythm on the practice page: replaced freely.
    Practice,
    /// The score tab's score.
    #[default]
    Score,
}

impl Document {
    /// The page that shows the document.
    pub(crate) const fn tab(self) -> Tab {
        match self {
            Document::Metronome => Tab::Metronome,
            Document::Practice => Tab::Practice,
            Document::Score => Tab::Score,
        }
    }
}

/// What the staff, the tools, playback and undo use of any page's
/// document.
pub(crate) trait Doc {
    fn score(&self) -> &Score;
    fn cursor(&self) -> Cursor;
    fn cursor_mut(&mut self) -> &mut Cursor;
    fn history(&self) -> &UndoHistory;
    fn history_mut(&mut self) -> &mut UndoHistory;
    /// The document as undo keeps it.
    fn snapshot(&self) -> EditorSnapshot;
    /// Bring back `snap`, taken of this document.
    fn restore(&mut self, snap: EditorSnapshot);
    /// Run `edit` on the score; whether the edit was kept. See
    /// [`edit_score`](#method.edit_score).
    fn edit_score_by(&mut self, edit: &mut dyn FnMut(&mut Score)) -> bool;
}

impl dyn Doc + '_ {
    /// Change the score with `edit`: the tools, click levels, tuplets and
    /// the bar menu. The metronome's document takes back an edit that
    /// changes its meter or its one bar (see [`MetronomeDoc`]): then `None`,
    /// else what `edit` returned.
    pub(crate) fn edit_score<R>(&mut self, edit: impl FnOnce(&mut Score) -> R) -> Option<R> {
        let mut edit = Some(edit);
        let mut out = None;
        let kept = self.edit_score_by(&mut |score| out = edit.take().map(|edit| edit(score)));
        out.filter(|_| kept)
    }
}

/// Practice's or the score tab's document: its score and how far it was
/// edited.
pub(crate) struct RhythmDoc {
    pub(crate) score: Score,
    pub(crate) cursor: Cursor,
    pub(crate) history: UndoHistory,
    pub(crate) dirty: bool,
    pub(crate) active_pattern_id: Option<u64>,
    /// The loop range: the bars that play and loop; `None` plays the whole
    /// score. Always inside the score. Not part of the library or links.
    range: Option<BarRange>,
    /// The range last switched off, which the loop button brings back
    /// (see [`Self::parked_range`]); `None` while one is set.
    parked: Option<BarRange>,
    /// How often the user set, moved or switched off the range. A snapshot
    /// taken before the last of these leaves the range alone when it comes
    /// back (see [`Doc::restore`]).
    range_changes: u64,
}

impl RhythmDoc {
    /// A document of `score`, unchanged and with nothing to undo.
    pub(crate) fn new(score: Score, cursor: Cursor) -> Self {
        let cursor = score.clamp_cursor(cursor);
        Self {
            score,
            cursor,
            history: UndoHistory::new(DEFAULT_UNDO_LIMIT),
            dirty: false,
            active_pattern_id: None,
            range: None,
            parked: None,
            range_changes: 0,
        }
    }

    /// The loop range, see [`Self::set_range`].
    pub(crate) fn range(&self) -> Option<BarRange> {
        self.range
    }

    /// The user sets, moves or switches off the loop range (cut to the
    /// score): no undo step and no unsaved change, and undo leaves it as
    /// the user left it.
    /// Switching it off keeps it (see [`Self::parked_range`]).
    pub(crate) fn set_range(&mut self, range: Option<BarRange>) {
        let range = range.map(|r| r.clamped(self.score.len()));
        if range != self.range {
            self.parked = if range.is_none() { self.range } else { None };
            self.range = range;
            self.range_changes += 1;
        }
    }

    /// The range last switched off, cut to the score: the loop button
    /// switches it on again. `None` while a range is set, and after another
    /// score was opened or endless mode switched on.
    pub(crate) fn parked_range(&self) -> Option<BarRange> {
        self.parked.map(|r| r.clamped(self.score.len()))
    }

    /// Switch the range off and forget it too (endless mode); as
    /// [`Self::set_range`], no undo step brings it back.
    pub(crate) fn forget_range(&mut self) {
        if self.range.is_some() || self.parked.is_some() {
            self.range = None;
            self.parked = None;
            self.range_changes += 1;
        }
    }

    /// An edit moved or removed bars: the range follows its bars with
    /// `follow`, see [`BarRange::after_insert`]/[`BarRange::after_remove`].
    pub(crate) fn range_follows(&mut self, follow: impl FnOnce(BarRange) -> Option<BarRange>) {
        let len = self.score.len();
        match (self.range, self.parked) {
            (Some(r), _) => self.range = follow(r).map(|r| r.clamped(len)),
            (None, Some(r)) => self.parked = follow(r).map(|r| r.clamped(len)),
            (None, None) => {}
        }
    }

    /// The range of a saved document, as it loads (see `SavedDoc`).
    pub(crate) fn load_range(&mut self, range: Option<BarRange>, parked: Option<BarRange>) {
        self.range = range.map(|r| r.clamped(self.score.len()));
        self.parked = parked.filter(|_| self.range.is_none());
    }

    /// Another score was opened in the document (as one undo step): it
    /// has no range. Undo brings the old one back with the old score.
    pub(crate) fn drop_range(&mut self) {
        self.range = None;
        self.parked = None;
    }
}

impl Doc for RhythmDoc {
    fn score(&self) -> &Score {
        &self.score
    }

    fn cursor(&self) -> Cursor {
        self.cursor
    }

    fn cursor_mut(&mut self) -> &mut Cursor {
        &mut self.cursor
    }

    fn history(&self) -> &UndoHistory {
        &self.history
    }

    fn history_mut(&mut self) -> &mut UndoHistory {
        &mut self.history
    }

    fn snapshot(&self) -> EditorSnapshot {
        EditorSnapshot {
            score: self.score.clone(),
            cursor: self.cursor,
            meters: MetronomeBars::default(),
            range: self.range,
            parked: self.parked,
            range_changes: self.range_changes,
        }
    }

    /// The snapshot's score and cursor, and its range unless the user
    /// changed the range since it was taken: then the user's stays, cut to
    /// the score (a range switched off stays off).
    fn restore(&mut self, snap: EditorSnapshot) {
        self.score = snap.score;
        self.cursor = snap.cursor;
        if snap.range_changes == self.range_changes {
            self.range = snap.range;
            self.parked = snap.parked;
        }
        self.range = self.range.map(|r| r.clamped(self.score.len()));
    }

    fn edit_score_by(&mut self, edit: &mut dyn FnMut(&mut Score)) -> bool {
        edit(&mut self.score);
        // A backstop for edits through `measures_mut` (#385).
        self.score.keep_tempo_rule();
        true
    }
}

/// The three documents.
pub(crate) struct Documents {
    pub(crate) metronome: MetronomeDoc,
    pub(crate) practice: RhythmDoc,
    pub(crate) score: RhythmDoc,
}

impl Documents {
    pub(crate) fn get(&self, doc: Document) -> &dyn Doc {
        match doc {
            Document::Metronome => &self.metronome,
            Document::Practice => &self.practice,
            Document::Score => &self.score,
        }
    }

    pub(crate) fn get_mut(&mut self, doc: Document) -> &mut dyn Doc {
        match doc {
            Document::Metronome => &mut self.metronome,
            Document::Practice => &mut self.practice,
            Document::Score => &mut self.score,
        }
    }

    /// `doc`, unless it is the metronome's (see [`Self::rhythm_mut`]).
    pub(crate) fn rhythm(&self, doc: Document) -> Option<&RhythmDoc> {
        match doc {
            Document::Metronome => None,
            Document::Practice => Some(&self.practice),
            Document::Score => Some(&self.score),
        }
    }

    /// `doc`, unless it is the metronome's, which has no pattern and no
    /// unsaved mark.
    pub(crate) fn rhythm_mut(&mut self, doc: Document) -> Option<&mut RhythmDoc> {
        match doc {
            Document::Metronome => None,
            Document::Practice => Some(&mut self.practice),
            Document::Score => Some(&mut self.score),
        }
    }
}

impl EditorState {
    /// The document of the page shown (or behind the More screen).
    pub(crate) fn doc(&self) -> &dyn Doc {
        self.docs.get(self.document)
    }

    pub(crate) fn doc_mut(&mut self) -> &mut dyn Doc {
        self.docs.get_mut(self.document)
    }

    /// The document of the page shown, which is not the metronome's.
    #[cfg(test)]
    pub(crate) fn rhythm_doc(&self) -> &RhythmDoc {
        match self.document {
            Document::Metronome => panic!("the metronome's document is no RhythmDoc"),
            Document::Practice => &self.docs.practice,
            Document::Score => &self.docs.score,
        }
    }

    /// The document of the page shown, unless it is the metronome's (see
    /// [`Documents::rhythm_mut`]).
    pub(crate) fn rhythm_doc_mut(&mut self) -> Option<&mut RhythmDoc> {
        self.docs.rhythm_mut(self.document)
    }
}

impl Grooph {
    /// The document of the page shown, or of the page the More screen was
    /// opened from.
    pub(crate) fn document(&self) -> Document {
        self.editor.document
    }

    /// Make `doc`'s page the one whose document is edited and played. A
    /// different one stops playback, as it changes what plays, and the run's
    /// marks are gone. The mode is left to the caller.
    pub(crate) fn show_document(&mut self, doc: Document) {
        if self.editor.document == doc {
            return;
        }
        // Also cancels a calibration run.
        self.stop_transport(crate::StopReason::PageSwitch);
        if self.metronome_mode() {
            self.close_metronome();
        }
        if doc == Document::Metronome {
            self.open_metronome();
        }
        self.editor.document = doc;
        self.score_changed(ScoreChange::Switched);
    }

    /// The score tab's name for its score: the saved pattern's, "Untitled"
    /// without one, and "•" after it while it has unsaved changes.
    pub(crate) fn score_title(&self) -> String {
        let doc = &self.editor.docs.score;
        let name = doc
            .active_pattern_id
            .and_then(|id| self.editor.library.get(id))
            .map_or_else(|| "Untitled".to_owned(), |p| p.name.clone());
        if doc.dirty { format!("{name} •") } else { name }
    }

    /// Pattern `id` was deleted: no document is it any more.
    pub(crate) fn forget_pattern(&mut self, id: u64) {
        let docs = &mut self.editor.docs;
        for doc in [&mut docs.practice, &mut docs.score] {
            if doc.active_pattern_id == Some(id) {
                doc.active_pattern_id = None;
            }
        }
    }

    /// A page's editor (✏, "Edit clicks"): its tool palette on its document.
    pub(crate) fn edit_page(&mut self) {
        if self.tab() == Tab::More {
            self.select_tab(self.document().tab());
        }
        self.ui.mode = Mode::Edit;
    }
}

#[cfg(test)]
mod tests {
    use super::Document;
    use crate::shell::Tab;
    use crate::{APP_STATE_KEY, Grooph, Mode, PersistedState};
    use grooph_measure::notation::{format_score, parse_score};
    use grooph_measure::{Cursor, Score};
    use std::collections::HashMap;

    fn app() -> Grooph {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        Grooph::new(&cc)
    }

    fn text(score: &Score) -> String {
        format_score(score).unwrap()
    }

    fn score_text(app: &Grooph) -> String {
        text(&app.editor.docs.score.score)
    }

    fn practice_text(app: &Grooph) -> String {
        text(&app.editor.docs.practice.score)
    }

    /// An app with a written kit groove in the score tab.
    fn app_with_groove() -> (Grooph, String) {
        let mut app = app();
        app.select_tab(Tab::Score);
        app.edit_page();
        let groove =
            parse_score("4/4 H:e S-H:e H:e H:e H:e S-H:e H:e H:e ; K:q r:q K:q r:q").unwrap();
        app.with_undo_snapshot(|app| {
            app.editor.doc_mut().edit_score(|s| *s = groove);
            true
        });
        let groove = score_text(&app);
        (app, groove)
    }

    #[test]
    fn each_page_edits_its_own_document() {
        let (mut app, groove) = app_with_groove();
        assert_eq!(app.document(), Document::Score);
        // Practice's ✏ stays on the practice page, on its rhythm.
        app.select_tab(Tab::Practice);
        assert_eq!(app.ui.mode, Mode::Playback);
        app.edit_page();
        assert_eq!(app.tab(), Tab::Practice);
        assert_eq!(app.ui.mode, Mode::Edit);
        assert_eq!(app.document(), Document::Practice);
        app.with_undo_snapshot(|app| {
            app.editor.doc_mut().edit_score(|s| *s = parse_score("4/4 q q q q").unwrap());
            true
        });
        assert_eq!(practice_text(&app), text(&parse_score("4/4 q q q q").unwrap()));
        assert_eq!(score_text(&app), groove);
        // Done closes the editor, still on the practice page.
        assert!(app.back());
        assert_eq!(app.ui.mode, Mode::Playback);
        assert_eq!(app.tab(), Tab::Practice);
        // ✏ from the More screen opens the page it was opened from.
        app.select_tab(Tab::More);
        app.edit_page();
        assert_eq!(app.tab(), Tab::Practice);
        assert_eq!(app.ui.mode, Mode::Edit);
    }

    #[test]
    fn no_generator_action_changes_the_score() {
        let (mut app, groove) = app_with_groove();
        app.select_tab(Tab::Practice);
        // Before each action Practice holds a bar no generator writes, so
        // the action shows by replacing it, also with a rhythm that comes
        // out the same as the one before by chance.
        let unset = parse_score("5/4 q q q q q").unwrap();
        let set_aside = |app: &mut Grooph| app.editor.docs.practice.score = unset.clone();
        let changed = |app: &Grooph| practice_text(app) != text(&unset);
        // 🎲, a setting, a generator link, also from the score tab.
        set_aside(&mut app);
        app.finish_generator_change(app.editor.generator.config.settings, false, true);
        assert!(changed(&app));
        set_aside(&mut app);
        let before = app.editor.generator.config.settings;
        app.editor.generator.config.settings.complexity = 3;
        app.finish_generator_change(before, false, false);
        assert!(changed(&app));
        set_aside(&mut app);
        app.select_tab(Tab::Score);
        let link = grooph_link::parse_query("v=2&sub=16&lvl=2&bars=1&seed=7").unwrap().unwrap();
        app.open_link(link);
        assert_eq!(app.tab(), Tab::Practice);
        assert!(app.ui.dialogs.pending_load.is_none(), "Practice's rhythm is not asked for");
        assert!(changed(&app));
        assert_eq!(score_text(&app), groove);
        assert!(app.editor.docs.score.dirty);
    }

    #[test]
    fn a_tempo_link_keeps_the_scores_unsaved_mark() {
        let (mut app, _) = app_with_groove();
        assert!(app.editor.docs.score.dirty);
        app.open_link(grooph_link::parse_query("v=2&bpm=120").unwrap().unwrap());
        assert_eq!(app.page_bpm(Document::Score), 120);
        assert!(app.editor.docs.score.dirty);
    }

    /// A metronome link's tempo is the metronome's: it leaves the score
    /// tab's clean score as it is, also when opened from the score tab.
    #[test]
    fn a_metronome_links_tempo_leaves_a_clean_score_alone() {
        let (mut app, _) = app_with_groove();
        app.editor.docs.score.dirty = false;
        app.set_page_bpm(Document::Metronome, 100);
        app.open_link(grooph_link::parse_query("v=2&bpm=120&ts=3/4").unwrap().unwrap());
        assert!(app.metronome_mode());
        assert_eq!(app.page_bpm(Document::Metronome), 120);
        assert!(!app.editor.docs.score.dirty);
    }

    #[test]
    fn a_tempo_link_sets_the_tempo_of_the_page_shown_alone() {
        let (mut app, _) = app_with_groove();
        app.save_active_pattern();
        let score_bpm = app.editor.docs.score.score.start_bpm();
        app.select_tab(Tab::Practice);
        app.open_link(grooph_link::parse_query("v=2&bpm=133").unwrap().unwrap());
        assert_eq!(app.playback_ctl.settings.practice.bpm, 133);
        assert_eq!(app.editor.docs.score.score.start_bpm(), score_bpm);
        assert!(!app.editor.docs.score.dirty);
        // In the score tab it is a change of the saved score.
        app.select_tab(Tab::Score);
        app.open_link(grooph_link::parse_query("v=2&bpm=134").unwrap().unwrap());
        assert_eq!(app.editor.docs.score.score.start_bpm(), 134);
        assert!(app.editor.docs.score.dirty);
    }

    #[test]
    fn a_link_sets_the_tempo_of_the_page_it_opens() {
        let mut app = app();
        let bpms = |app: &Grooph| {
            let s = &app.playback_ctl.settings;
            [s.metronome.bpm, s.practice.bpm, app.editor.docs.score.score.start_bpm()]
        };
        let before = bpms(&app);
        // A metronome link, opened from the score tab: the metronome's.
        app.select_tab(Tab::Score);
        app.open_link(grooph_link::parse_query("v=2&bpm=71&ts=3/4").unwrap().unwrap());
        assert_eq!(app.tab(), Tab::Metronome);
        assert_eq!(bpms(&app), [71, before[1], before[2]]);
        // A rhythm link with swing, shared from Practice: Practice's.
        let link = "v=2&bpm=72&swing=60&r=4/4%20q%20q%20q%20q";
        app.open_link(grooph_link::parse_query(link).unwrap().unwrap());
        assert_eq!(app.tab(), Tab::Practice);
        assert_eq!(bpms(&app), [71, 72, before[2]]);
        assert_eq!(app.playback_ctl.settings.practice.swing.percent, 60);
        assert!(app.playback_ctl.settings.metronome.swing.is_straight());
        assert!(app.playback_ctl.settings.score.swing.is_straight());
        // A written link carries the open page's values.
        assert_eq!(app.shared_link().bpm, Some(72));
        app.select_tab(Tab::Metronome);
        assert_eq!(app.shared_link().bpm, Some(71));
        assert_eq!(app.shared_link().swing, None);
    }

    #[test]
    fn each_document_undoes_its_own_changes() {
        let (mut app, groove) = app_with_groove();
        app.select_tab(Tab::Practice);
        // A bar no generator writes, so the new rhythm always differs.
        app.editor.docs.practice.score = parse_score("5/4 q q q q q").unwrap();
        let first = practice_text(&app);
        app.generate_new_score();
        assert_ne!(practice_text(&app), first);
        // Undo on the practice page brings back its last rhythm, not the
        // score tab's groove.
        app.undo();
        assert_eq!(practice_text(&app), first);
        assert_eq!(score_text(&app), groove);
        // In the score tab: the groove's undo, back to the empty bar.
        app.select_tab(Tab::Score);
        app.undo();
        assert_ne!(score_text(&app), groove);
        app.redo();
        assert_eq!(score_text(&app), groove);
        assert_eq!(practice_text(&app), first);
    }

    #[test]
    fn the_library_saves_the_score_from_any_page() {
        let (mut app, groove) = app_with_groove();
        app.select_tab(Tab::Practice);
        app.select_tab(Tab::More);
        let id = app.save_active_pattern();
        assert_eq!(text(&app.editor.library.get(id).unwrap().score), groove);
        assert!(!app.editor.docs.score.dirty);
        assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
        // From the metronome too, which keeps running.
        app.select_tab(Tab::Metronome);
        app.start_playback();
        app.save_active_pattern();
        assert!(app.metronome_mode());
        assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
        app.delete_pattern(id);
        assert_eq!(app.editor.docs.score.active_pattern_id, None);
        assert_eq!(score_text(&app), groove);
        assert_eq!(app.score_title(), "Untitled");
    }

    #[test]
    fn a_tempo_change_on_another_page_leaves_the_saved_score_alone() {
        // Each page has its own tempo: a saved pattern's is the score tab's.
        let (mut app, _) = app_with_groove();
        let id = app.save_active_pattern();
        for tab in [Tab::Practice, Tab::Metronome] {
            app.select_tab(tab);
            let doc = app.document();
            app.set_page_bpm(doc, app.page_bpm(doc) + 5);
            assert!(!app.editor.docs.score.dirty, "{tab:?}");
            assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
        }
        // The score tab's own tempo is a change of its score.
        app.select_tab(Tab::Score);
        app.set_page_bpm(Document::Score, app.page_bpm(Document::Score) + 5);
        assert!(app.editor.docs.score.dirty);
    }

    #[test]
    fn the_library_keeps_the_score_tabs_tempo() {
        let (mut app, _) = app_with_groove();
        app.editor.docs.score.score.set_start_bpm(101);
        app.playback_ctl.settings.practice.bpm = 102;
        app.playback_ctl.settings.metronome.bpm = 103;
        // Saved from another page: the score tab's tempo.
        app.select_tab(Tab::Practice);
        let id = app.save_active_pattern();
        assert_eq!(app.editor.library.get(id).unwrap().score.start_bpm(), 101);
        app.select_tab(Tab::Metronome);
        let new = app.save_pattern_as();
        assert_eq!(app.editor.library.get(new).unwrap().score.start_bpm(), 101);
        // Loading sets the score tab's tempo alone.
        let mut at_88 = app.editor.docs.score.score.clone();
        at_88.set_start_bpm(88);
        app.editor.library.update(id, at_88);
        app.load_pattern(id);
        assert_eq!(app.tab(), Tab::Score);
        let s = &app.playback_ctl.settings;
        let start = app.editor.docs.score.score.start_bpm();
        assert_eq!([s.metronome.bpm, s.practice.bpm, start], [103, 102, 88]);
        // Practice's rhythm is saved with Practice's tempo, and opens in the
        // score tab with it.
        app.select_tab(Tab::Practice);
        let saved = app.save_practice_rhythm(0.0);
        assert_eq!(app.editor.library.get(saved).unwrap().score.start_bpm(), 102);
        app.ui.dialogs.picker = None;
        app.open_practice_save();
        assert_eq!(app.tab(), Tab::Score);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 102);
        assert_eq!(app.playback_ctl.settings.practice.bpm, 102);
        assert_eq!(app.playback_ctl.settings.metronome.bpm, 103);
    }

    #[test]
    fn endless_mode_runs_on_practices_rhythm_only() {
        let mut app = app();
        app.editor.generator.config.endless = true;
        app.select_tab(Tab::Practice);
        assert!(app.endless_runs());
        app.select_tab(Tab::More);
        assert!(app.endless_runs());
        // Practice's editor plays its rhythm as it is, also behind its
        // meter dialog.
        app.edit_page();
        assert!(!app.endless_runs());
        app.select_tab(Tab::Score);
        assert!(!app.endless_runs());
        app.start_playback();
        assert_eq!(app.document(), Document::Score);
    }

    #[test]
    fn esc_and_back_open_and_close_each_pages_editor() {
        let mut app = app();
        for tab in [Tab::Score, Tab::Practice] {
            app.select_tab(tab);
            assert_eq!(app.ui.mode, Mode::Playback, "{tab:?}");
            app.toggle_edit();
            assert_eq!(app.ui.mode, Mode::Edit, "{tab:?}");
            app.toggle_edit();
            assert_eq!(app.ui.mode, Mode::Playback, "{tab:?}");
            app.edit_page();
            assert!(app.back());
            assert_eq!(app.ui.mode, Mode::Playback, "{tab:?}");
            assert_eq!(app.tab(), tab);
        }
    }

    #[derive(Default)]
    struct MemoryStorage(HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }

    fn restart(state: &PersistedState) -> Grooph {
        let mut storage = MemoryStorage::default();
        eframe::set_value(&mut storage, APP_STATE_KEY, state);
        let mut cc = crate::test_support::creation_context(eframe::egui::Context::default());
        cc.storage = Some(&storage);
        Grooph::new(&cc)
    }

    #[test]
    fn both_rhythm_documents_are_saved_from_any_page() {
        let (mut app, groove) = app_with_groove();
        app.ui.view.show_score_tab = true;
        app.select_tab(Tab::Practice);
        let practice = practice_text(&app);
        for tab in [Tab::Practice, Tab::Metronome, Tab::More, Tab::Score] {
            app.select_tab(tab);
            let state = PersistedState::from_app(&app);
            assert_eq!(text(&state.score_doc.score), groove, "{tab:?}");
            let practice_doc = state.practice_doc.as_ref().unwrap();
            assert_eq!(text(&practice_doc.score), practice, "{tab:?}");
            assert!(state.score_doc.dirty, "{tab:?}");
            let back = restart(&state);
            assert_eq!(back.tab(), tab);
            // More reopens on the document it was opened from.
            assert_eq!(back.document(), app.document(), "{tab:?}");
            assert_eq!(score_text(&back), groove);
            assert!(back.editor.docs.score.dirty);
            assert_eq!(practice_text(&back), practice);
        }
    }

    #[test]
    fn a_rhythm_of_the_one_line_in_the_score_tab_is_kept_over_a_restart() {
        let mut from = app();
        from.ui.view.show_score_tab = true;
        from.new_score(grooph_measure::StaffKind::Line);
        from.editor.doc_mut().edit_score(|s| *s = parse_score("3/4 q e e q").unwrap());
        let state = PersistedState::from_app(&from);
        let back = restart(&state);
        assert_eq!(back.tab(), Tab::Score);
        assert!(back.editor.docs.score.score.staff == grooph_measure::StaffKind::Line);
        assert_eq!(score_text(&back), "3/4 q e e q");
        // A fresh start still has an empty drum groove there.
        let fresh = app();
        assert!(fresh.editor.docs.score.score.staff == grooph_measure::StaffKind::Kit);
    }

    #[test]
    fn an_open_editor_reopens_on_its_page() {
        let (mut app, _) = app_with_groove();
        app.ui.view.show_score_tab = true;
        for tab in [Tab::Metronome, Tab::Practice, Tab::Score] {
            app.select_tab(tab);
            app.ui.mode = Mode::Edit;
            let back = restart(&PersistedState::from_app(&app));
            assert_eq!(back.tab(), tab);
            assert_eq!(back.ui.mode, Mode::Edit, "{tab:?}");
            // Closed, it stays closed.
            app.leave_editor();
            let back = restart(&PersistedState::from_app(&app));
            assert_eq!(back.ui.mode, Mode::Playback, "{tab:?}");
        }
    }

    #[test]
    fn the_score_tab_is_hidden_until_the_developer_setting_shows_it() {
        let (mut app, groove) = app_with_groove();
        assert!(!app.ui.view.show_score_tab);
        // Saved on the score tab, it reopens on Practice, with its score.
        app.select_tab(Tab::Score);
        let state = PersistedState::from_app(&app);
        let back = restart(&state);
        assert_eq!(back.tab(), Tab::Practice);
        assert_eq!(score_text(&back), groove);
        // Shown, the setting is kept and the score tab reopens.
        app.ui.view.show_score_tab = true;
        let back = restart(&PersistedState::from_app(&app));
        assert!(back.ui.view.show_score_tab);
        assert_eq!(back.tab(), Tab::Score);
    }

    #[test]
    fn a_state_saved_before_keeps_its_score_in_the_score_tab() {
        let old = parse_score("3/4 q e e q").unwrap();
        // As saved before (version 2): the score tab's document flat, no
        // Practice rhythm, the tab still called Edit.
        let ron = format!(
            "(version:2,score:{},cursor:{},dirty:true,tab:Edit)",
            ron::to_string(&old).unwrap(),
            ron::to_string(&Cursor::at(0, 2)).unwrap()
        );
        let (mut state, backup) = crate::persist::restore(Some(&ron));
        assert!(backup.is_none());
        assert_eq!(state.tab, Tab::Score);
        state.view.show_score_tab = true;
        let app = restart(&state);
        assert_eq!(app.tab(), Tab::Score);
        // The score tab holds rhythms of the one line too: it keeps the one
        // saved there, with its changes.
        assert_eq!(text(&app.editor.docs.score.score), text(&old));
        assert!(app.editor.docs.score.dirty);
        // Practice starts with a new rhythm of its settings.
        assert_ne!(practice_text(&app), text(&old));
        let bars = app.editor.generator.effective_bars();
        assert_eq!(app.editor.docs.practice.score.len(), bars);
    }
}
