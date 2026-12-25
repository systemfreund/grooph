//! The section mark of a bar (#404): set, renamed or removed in a small
//! dialog from the bar menu's "Section mark…" (tool `measure.section_mark`),
//! in Practice and the score tab, not in the metronome. Each change is one
//! undo step; the cursor stays where it is.

use crate::Grooph;
use crate::pickers::{Picker, ROW_HEIGHT, note_focused_field};
use eframe::egui::{self, Button, Id, Key, RichText, TextEdit, Ui};
use grooph_measure::{Address, MeasureIdx, Payload, Score};

/// The most characters the dialog's field takes for a mark: the limit #401
/// leaves to the editor (the model has none).
pub(crate) const MAX_SECTION_MARK_CHARS: usize = 24;

/// The section mark dialog while it is open (`Picker::SectionMark`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SectionMarkEdit {
    /// The bar the dialog is for, from 0.
    pub(crate) bar: MeasureIdx,
    /// The text of the field: the bar's mark, or empty.
    pub(crate) text: String,
    /// Whether the bar had a mark when the dialog opened: then it offers
    /// "Remove".
    pub(crate) had_mark: bool,
    /// The next letter, shown in an empty field (see
    /// [`next_section_letter`]).
    pub(crate) suggestion: Option<String>,
}

/// How the section mark dialog was left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SectionMarkAnswer {
    /// OK: set or rename the mark to the field's text.
    Set,
    /// Take the bar's mark away.
    Remove,
    /// Cancel, Esc: nothing changes.
    Cancel,
}

/// The letter after the highest single-letter mark of `score` (A to Z,
/// either case), `A` with none, `None` after `Z`.
pub(crate) fn next_section_letter(score: &Score) -> Option<char> {
    let highest = score
        .annotations()
        .iter()
        .filter_map(|a| {
            let (Address::Bar(_), Payload::Section(text)) = (&a.at, &a.payload);
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
                _ => None,
            }
        })
        .max();
    match highest {
        None => Some('A'),
        Some('Z') => None,
        Some(c) => Some(char::from(c as u8 + 1)),
    }
}

impl Grooph {
    /// Open the section mark dialog for bar `bar` of the shown document: not
    /// in the metronome, nor for a bar past the end.
    pub(crate) fn open_section_mark(&mut self, bar: MeasureIdx) {
        let score = self.editor.doc().score();
        if self.metronome_mode() || bar >= score.len() {
            return;
        }
        let mark = score.section_mark(bar);
        let edit = SectionMarkEdit {
            bar,
            text: mark.unwrap_or_default().to_owned(),
            had_mark: mark.is_some(),
            suggestion: next_section_letter(score).map(String::from),
        };
        self.ui.dialogs.open(Picker::SectionMark(bar));
        self.ui.dialogs.section_mark = Some(edit);
    }

    /// Close the section mark dialog with `answer`.
    pub(crate) fn answer_section_mark(&mut self, answer: SectionMarkAnswer) {
        let Some(edit) = self.ui.dialogs.section_mark.take() else {
            return;
        };
        if self.ui.dialogs.picker == Some(Picker::SectionMark(edit.bar)) {
            self.ui.dialogs.close_picker();
        }
        match answer {
            SectionMarkAnswer::Set => {
                self.set_section_mark(edit.bar, &edit.text);
            }
            SectionMarkAnswer::Remove => {
                self.remove_section_mark(edit.bar);
            }
            SectionMarkAnswer::Cancel => {}
        }
    }

    /// Mark bar `bar` of the shown document as section `text` (trimmed), one
    /// undo step; whether it changed. Not in the metronome.
    pub(crate) fn set_section_mark(&mut self, bar: MeasureIdx, text: &str) -> bool {
        let text = text.trim();
        if self.metronome_mode() || self.editor.doc().score().section_mark(bar) == Some(text) {
            return false;
        }
        self.with_undo_snapshot(|app| {
            app.editor.doc_mut().edit_score(|s| s.set_section(bar, text).is_ok()).unwrap_or(false)
        })
    }

    /// Take the mark off bar `bar` of the shown document, one undo step;
    /// whether it had one. Not in the metronome.
    pub(crate) fn remove_section_mark(&mut self, bar: MeasureIdx) -> bool {
        if self.metronome_mode() || self.editor.doc().score().section_mark(bar).is_none() {
            return false;
        }
        self.with_undo_snapshot(|app| {
            app.editor.doc_mut().edit_score(|s| s.clear_section(bar).is_some()).unwrap_or(false)
        })
    }

    /// The dialog's body: the field and OK / Remove / Cancel. Whether one of
    /// the buttons closed it.
    pub(crate) fn section_mark_editor(&mut self, ui: &mut Ui, bar: MeasureIdx) -> bool {
        let Some(edit) = self.ui.dialogs.section_mark.as_mut().filter(|e| e.bar == bar) else {
            // Nothing to edit: close.
            return true;
        };
        // The field keeps the focus: typing goes there from the start.
        let id = Id::unique("section_mark_field");
        if ui.memory(|m| m.focused().is_none()) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let field = ui.add(
            TextEdit::singleline(&mut edit.text)
                .id(id)
                .char_limit(MAX_SECTION_MARK_CHARS)
                .hint_text(edit.suggestion.clone().unwrap_or_default())
                .font(egui::FontId::proportional(19.0))
                .desired_width(f32::INFINITY),
        );
        if field.has_focus() {
            note_focused_field(ui.ctx(), field.rect);
        }
        let valid = !edit.text.trim().is_empty();
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let had_mark = edit.had_mark;
        ui.add_space(12.0);
        let mut answer = (entered && valid).then_some(SectionMarkAnswer::Set);
        ui.horizontal(|ui| {
            let size = egui::vec2(72.0, ROW_HEIGHT);
            let button = |text: &str| Button::new(RichText::new(text).size(17.0)).min_size(size);
            if ui.add_enabled(valid, button("OK")).clicked() {
                answer = Some(SectionMarkAnswer::Set);
            }
            if had_mark && ui.add(button("Remove")).clicked() {
                answer = Some(SectionMarkAnswer::Remove);
            }
            if ui.add(button("Cancel")).clicked() {
                answer = Some(SectionMarkAnswer::Cancel);
            }
        });
        match answer {
            Some(answer) => {
                self.answer_section_mark(answer);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_SECTION_MARK_CHARS, SectionMarkAnswer, SectionMarkEdit, next_section_letter};
    use crate::Grooph;
    use crate::pickers::Picker;
    use crate::shell::Tab;
    use crate::tools::ToolId;
    use grooph_measure::notation::parse_score;
    use grooph_measure::{Address, Cursor, Payload, Score};

    fn app() -> Grooph {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        Grooph::new(&cc)
    }

    /// A score of `marks.len()` bars of quarters, bar `i` marked `marks[i]`.
    fn score(marks: &[Option<&str>]) -> Score {
        let bar = parse_score("4/4 q q q q").unwrap().measures()[0].clone();
        let mut score = Score::new(vec![bar; marks.len()]);
        for (i, mark) in marks.iter().enumerate() {
            if let Some(text) = mark {
                score.set_section(i, text).unwrap();
            }
        }
        score
    }

    /// The app on `tab` in its editor, with `marks`' score, clean.
    fn editing(tab: Tab, marks: &[Option<&str>]) -> Grooph {
        let mut app = app();
        app.select_tab(tab);
        app.ui.mode = crate::Mode::Edit;
        let score = score(marks);
        app.editor.doc_mut().edit_score(|s| *s = score);
        if let Some(doc) = app.editor.rhythm_doc_mut() {
            doc.dirty = false;
        }
        app
    }

    /// The shown document's marks as (bar from 0, text).
    fn marks(app: &Grooph) -> Vec<(usize, String)> {
        app.editor
            .doc()
            .score()
            .annotations()
            .iter()
            .map(|a| {
                let Address::Bar(bar) = a.at;
                let Payload::Section(text) = &a.payload;
                (bar, text.clone())
            })
            .collect()
    }

    fn owned(want: &[(usize, &str)]) -> Vec<(usize, String)> {
        want.iter().map(|&(bar, text)| (bar, text.to_owned())).collect()
    }

    fn steps(app: &Grooph) -> u64 {
        app.editor.doc().history().pushed()
    }

    fn dirty(app: &Grooph) -> bool {
        app.editor.rhythm_doc().dirty
    }

    /// Open the dialog on `bar`, type `text` and leave it with `answer`.
    fn answer(app: &mut Grooph, bar: usize, text: &str, answer: SectionMarkAnswer) {
        app.open_section_mark(bar);
        app.ui.dialogs.section_mark.as_mut().expect("the dialog is open").text = text.to_owned();
        app.answer_section_mark(answer);
    }

    fn closed(app: &Grooph) -> bool {
        app.ui.dialogs.picker.is_none() && app.ui.dialogs.section_mark.is_none()
    }

    #[test]
    fn the_tool_opens_the_dialog_for_the_cursors_bar() {
        let mut app = editing(Tab::Score, &[None, None, None]);
        *app.editor.doc_mut().cursor_mut() = Cursor::at(1, 2);
        app.apply_tool(ToolId::MeasureSectionMark.tool());
        assert_eq!(app.ui.dialogs.picker, Some(Picker::SectionMark(1)));
        assert_eq!(app.ui.dialogs.section_mark.as_ref().map(|e| e.bar), Some(1));
    }

    #[test]
    fn an_unmarked_bar_opens_an_empty_field_with_the_next_letter_as_its_suggestion() {
        let mut app = editing(Tab::Score, &[Some("A"), Some("B"), None]);
        app.open_section_mark(2);
        assert_eq!(app.ui.dialogs.picker, Some(Picker::SectionMark(2)));
        assert_eq!(
            app.ui.dialogs.section_mark,
            Some(SectionMarkEdit {
                bar: 2,
                text: String::new(),
                had_mark: false,
                suggestion: Some("C".to_owned()),
            })
        );
    }

    #[test]
    fn a_marked_bar_opens_with_its_mark_and_offers_remove() {
        let mut app = editing(Tab::Score, &[None, Some("Verse")]);
        app.open_section_mark(1);
        let edit = app.ui.dialogs.section_mark.clone().expect("the dialog is open");
        assert_eq!(edit.text, "Verse");
        assert!(edit.had_mark);
    }

    #[test]
    fn ok_sets_a_mark_as_one_undo_step_marks_the_document_unsaved_and_keeps_the_cursor() {
        let mut app = editing(Tab::Score, &[None, None, None]);
        let cursor = Cursor::at(1, 2);
        *app.editor.doc_mut().cursor_mut() = cursor;
        let before = steps(&app);
        answer(&mut app, 1, "Verse", SectionMarkAnswer::Set);
        assert_eq!(marks(&app), owned(&[(1, "Verse")]));
        assert!(closed(&app));
        assert!(dirty(&app));
        assert_eq!(steps(&app), before + 1);
        assert_eq!(app.editor.doc().cursor(), cursor);
        app.undo();
        assert_eq!(marks(&app), owned(&[]));
        app.redo();
        assert_eq!(marks(&app), owned(&[(1, "Verse")]));
    }

    #[test]
    fn ok_renames_a_mark_trimmed_and_one_undo_brings_the_old_name_back() {
        let mut app = editing(Tab::Score, &[Some("A"), None]);
        answer(&mut app, 0, "  Intro ", SectionMarkAnswer::Set);
        assert_eq!(marks(&app), owned(&[(0, "Intro")]));
        assert!(dirty(&app));
        app.undo();
        assert_eq!(marks(&app), owned(&[(0, "A")]));
    }

    #[test]
    fn ok_on_an_unchanged_mark_is_no_undo_step_and_leaves_the_document_clean() {
        let mut app = editing(Tab::Score, &[Some("A"), None]);
        let before = steps(&app);
        answer(&mut app, 0, " A ", SectionMarkAnswer::Set);
        assert_eq!(marks(&app), owned(&[(0, "A")]));
        assert_eq!(steps(&app), before);
        assert!(!dirty(&app));
        assert!(closed(&app));
    }

    #[test]
    fn remove_takes_the_mark_off_and_one_undo_brings_it_back() {
        let mut app = editing(Tab::Score, &[Some("A"), Some("B")]);
        let before = steps(&app);
        answer(&mut app, 1, "B", SectionMarkAnswer::Remove);
        assert_eq!(marks(&app), owned(&[(0, "A")]));
        assert_eq!(steps(&app), before + 1);
        assert!(dirty(&app));
        assert!(closed(&app));
        app.undo();
        assert_eq!(marks(&app), owned(&[(0, "A"), (1, "B")]));
        app.redo();
        assert_eq!(marks(&app), owned(&[(0, "A")]));
    }

    #[test]
    fn cancel_esc_and_back_change_nothing_and_end_the_edit() {
        let mut app = editing(Tab::Score, &[Some("A"), None]);
        let before = steps(&app);
        answer(&mut app, 0, "Changed", SectionMarkAnswer::Cancel);
        assert!(closed(&app));
        // Esc and a tap outside close the picker as every picker closes.
        app.open_section_mark(1);
        app.ui.dialogs.section_mark.as_mut().unwrap().text = "X".to_owned();
        app.ui.dialogs.close_picker();
        assert!(closed(&app));
        // Android's back button.
        app.open_section_mark(1);
        assert!(app.back());
        assert!(closed(&app));
        assert_eq!(marks(&app), owned(&[(0, "A")]));
        assert_eq!(steps(&app), before);
        assert!(!dirty(&app));
    }

    #[test]
    fn a_blank_text_is_not_accepted() {
        let mut app = editing(Tab::Score, &[Some("A"), None]);
        let before = steps(&app);
        assert!(!app.set_section_mark(1, ""));
        assert!(!app.set_section_mark(0, "   "));
        answer(&mut app, 1, "  ", SectionMarkAnswer::Set);
        assert_eq!(marks(&app), owned(&[(0, "A")]));
        assert_eq!(steps(&app), before);
        assert!(!dirty(&app));
    }

    #[test]
    fn the_suggested_letter_is_the_one_after_the_highest_single_letter_mark() {
        assert_eq!(next_section_letter(&score(&[None, None])), Some('A'));
        assert_eq!(next_section_letter(&score(&[Some("A"), Some("B")])), Some('C'));
        assert_eq!(next_section_letter(&score(&[Some("B"), Some("Verse"), Some("A")])), Some('C'));
        assert_eq!(next_section_letter(&score(&[Some("Verse"), Some("Fill")])), Some('A'));
        assert_eq!(next_section_letter(&score(&[Some("c")])), Some('D'));
        assert_eq!(next_section_letter(&score(&[Some("Z")])), None);
    }

    #[test]
    fn the_section_mark_tool_does_nothing_in_the_metronome() {
        let mut app = app();
        app.select_tab(Tab::Metronome);
        app.ui.mode = crate::Mode::Edit;
        let before = steps(&app);
        app.apply_tool(ToolId::MeasureSectionMark.tool());
        app.open_section_mark(0);
        assert!(closed(&app));
        assert!(!app.set_section_mark(0, "A"));
        assert!(!app.remove_section_mark(0));
        assert_eq!(marks(&app), owned(&[]));
        assert_eq!(steps(&app), before);
    }

    #[test]
    fn practice_sets_and_undoes_a_mark_like_the_score_tab() {
        let mut app = editing(Tab::Practice, &[None, None]);
        answer(&mut app, 0, "A", SectionMarkAnswer::Set);
        assert_eq!(marks(&app), owned(&[(0, "A")]));
        assert!(dirty(&app));
        app.undo();
        assert_eq!(marks(&app), owned(&[]));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn the_dialog_disables_ok_on_a_blank_text_offers_remove_only_on_a_marked_bar_and_takes_at_most_24_characters()
     {
        use crate::test_support::{frame, shows, tap};
        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.ui.mode = crate::Mode::Edit;
        let marked = score(&[Some("A"), None]);
        app.editor.doc_mut().edit_score(|s| *s = marked);
        app.open_section_mark(1);
        let mut time = 0.0;
        let mut run = |app: &mut Grooph, events| {
            time += 0.1;
            frame(&ctx, time, events, |ui| app.settings_picker(ui))
        };
        // A modal's first frame only measures it: nothing shows yet.
        run(&mut app, vec![]);
        let widgets = run(&mut app, vec![]);
        assert!(shows(&widgets, "OK"));
        assert!(shows(&widgets, "Cancel"));
        assert!(!shows(&widgets, "Remove"));
        // OK does nothing on an empty field.
        run(&mut app, tap(&widgets, "OK"));
        assert_eq!(app.ui.dialogs.picker, Some(Picker::SectionMark(1)));
        assert_eq!(marks(&app), owned(&[(0, "A")]));
        // The field has the focus and takes 24 characters.
        let typed = "x".repeat(30);
        let widgets = run(&mut app, vec![eframe::egui::Event::Text(typed)]);
        let text = app.ui.dialogs.section_mark.as_ref().unwrap().text.clone();
        assert_eq!(text.chars().count(), MAX_SECTION_MARK_CHARS);
        run(&mut app, tap(&widgets, "OK"));
        assert_eq!(marks(&app), owned(&[(0, "A"), (1, text.as_str())]));
        assert!(closed(&app));
        // A marked bar offers Remove.
        app.open_section_mark(0);
        run(&mut app, vec![]);
        let widgets = run(&mut app, vec![]);
        assert!(shows(&widgets, "Remove"));
    }

    /// Esc with the field focused, as a key event in a frame.
    #[cfg(not(target_os = "android"))]
    fn press_escape(app: &mut Grooph, ctx: &eframe::egui::Context, time: f64) {
        use eframe::egui::{Event, Key, Modifiers};
        let key = |pressed| Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        crate::test_support::frame(ctx, time, vec![key(true), key(false)], |ui| {
            app.settings_picker(ui)
        });
    }

    /// The field takes the focus whenever nothing has it (wider than "when
    /// the dialog opens"): Esc must still close the dialog, changing
    /// nothing, on every bar of the generated scores.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn law_cancel_changes_nothing_by_esc_while_the_field_keeps_the_focus() {
        for case in generated() {
            for bar in 0..case.len() {
                let ctx = eframe::egui::Context::default();
                let cc = crate::test_support::creation_context(ctx.clone());
                let mut app = Grooph::new(&cc);
                app.select_tab(Tab::Score);
                app.ui.mode = crate::Mode::Edit;
                let score = score(&case);
                app.editor.doc_mut().edit_score(|s| *s = score);
                app.editor.docs.score.dirty = false;
                let (before, history) = (marks(&app), steps(&app));
                app.open_section_mark(bar);
                for time in [0.1, 0.2] {
                    crate::test_support::frame(&ctx, time, vec![], |ui| app.settings_picker(ui));
                }
                assert!(ctx.memory(|m| m.focused()).is_some(), "{case:?} bar {bar}");
                app.ui.dialogs.section_mark.as_mut().unwrap().text = "Typed".to_owned();
                press_escape(&mut app, &ctx, 0.3);
                assert!(closed(&app), "{case:?} bar {bar}");
                assert_eq!(marks(&app), before, "{case:?} bar {bar}");
                assert_eq!(steps(&app), history, "{case:?} bar {bar}");
                assert!(!dirty(&app), "{case:?} bar {bar}");
                // Esc closed the dialog only: the editor stays open.
                assert_eq!(app.ui.mode, crate::Mode::Edit, "{case:?} bar {bar}");
            }
        }
    }

    /// `answer_section_mark` closes the picker only when it is this bar's
    /// dialog, and answers nothing without an edit; `section_mark_editor`
    /// closes a section mark picker that has no edit. Over those states the
    /// laws hold: an edit is still one undo step, Cancel and a missing edit
    /// change nothing.
    #[test]
    fn law_one_edit_one_undo_and_law_cancel_changes_nothing_when_the_picker_and_the_edit_disagree()
    {
        for case in generated() {
            for bar in 0..case.len() {
                // The edit without its picker (closed in between): OK still
                // is one undo step, undone by one undo.
                let mut app = editing(Tab::Score, &case);
                let (before, history) = (marks(&app), steps(&app));
                app.ui.dialogs.section_mark = Some(SectionMarkEdit {
                    bar,
                    text: "New mark".to_owned(),
                    had_mark: case[bar].is_some(),
                    suggestion: None,
                });
                app.answer_section_mark(SectionMarkAnswer::Set);
                assert_eq!(steps(&app), history + 1, "{case:?} bar {bar}");
                app.undo();
                assert_eq!(marks(&app), before, "{case:?} bar {bar}");
                // Another picker open under an edit: it stays, Cancel changes
                // nothing.
                let mut app = editing(Tab::Score, &case);
                app.ui.dialogs.open(Picker::Bpm);
                app.ui.dialogs.section_mark = Some(SectionMarkEdit {
                    bar,
                    text: "Typed".to_owned(),
                    had_mark: false,
                    suggestion: None,
                });
                app.answer_section_mark(SectionMarkAnswer::Cancel);
                assert_eq!(app.ui.dialogs.picker, Some(Picker::Bpm), "{case:?} bar {bar}");
                assert_eq!(app.ui.dialogs.section_mark, None, "{case:?} bar {bar}");
                assert_eq!((marks(&app), steps(&app)), (before.clone(), history));
                // No edit at all: every answer changes nothing.
                for answer in [SectionMarkAnswer::Set, SectionMarkAnswer::Remove] {
                    let mut app = editing(Tab::Score, &case);
                    app.ui.dialogs.open(Picker::SectionMark(bar));
                    app.answer_section_mark(answer);
                    assert_eq!((marks(&app), steps(&app)), (before.clone(), history));
                    assert!(!dirty(&app), "{case:?} bar {bar} {answer:?}");
                }
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn law_cancel_changes_nothing_when_a_section_mark_picker_shows_without_an_edit() {
        for case in generated() {
            for bar in 0..case.len() {
                let ctx = eframe::egui::Context::default();
                let cc = crate::test_support::creation_context(ctx.clone());
                let mut app = Grooph::new(&cc);
                app.select_tab(Tab::Score);
                let score = score(&case);
                app.editor.doc_mut().edit_score(|s| *s = score);
                app.editor.docs.score.dirty = false;
                let (before, history) = (marks(&app), steps(&app));
                app.ui.dialogs.open(Picker::SectionMark(bar));
                for time in [0.1, 0.2] {
                    crate::test_support::frame(&ctx, time, vec![], |ui| app.settings_picker(ui));
                }
                assert!(closed(&app), "{case:?} bar {bar}");
                assert_eq!((marks(&app), steps(&app)), (before, history), "{case:?} bar {bar}");
                assert!(!dirty(&app), "{case:?} bar {bar}");
            }
        }
    }

    // The laws of the plan, each over generated scores.

    /// Scores of 1 to 5 bars with marks drawn from a fixed seed: none, single
    /// letters (either case) and words.
    fn generated() -> Vec<Vec<Option<&'static str>>> {
        const POOL: [Option<&str>; 9] = [
            None,
            None,
            Some("A"),
            Some("B"),
            Some("c"),
            Some("Q"),
            Some("Z"),
            Some("Verse"),
            Some("Fill"),
        ];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize
        };
        (0..12)
            .map(|_| {
                let len = 1 + next() % 5;
                (0..len).map(|_| POOL[next() % POOL.len()]).collect()
            })
            .collect()
    }

    #[test]
    fn law_one_edit_one_undo_restores_the_annotations_over_generated_scores() {
        for case in generated() {
            for bar in 0..case.len() {
                let mut edits = vec![(SectionMarkAnswer::Set, "New mark")];
                if case[bar].is_some() {
                    edits.push((SectionMarkAnswer::Set, "Renamed"));
                    edits.push((SectionMarkAnswer::Remove, ""));
                }
                for (kind, text) in edits {
                    let mut app = editing(Tab::Score, &case);
                    let before = marks(&app);
                    answer(&mut app, bar, text, kind);
                    assert_ne!(marks(&app), before, "{case:?} bar {bar} {kind:?}");
                    app.undo();
                    assert_eq!(marks(&app), before, "{case:?} bar {bar} {kind:?}");
                }
                // An OK that changes nothing is no undo step.
                if let Some(mark) = case[bar] {
                    let mut app = editing(Tab::Score, &case);
                    let before = steps(&app);
                    answer(&mut app, bar, mark, SectionMarkAnswer::Set);
                    assert_eq!(steps(&app), before, "{case:?} bar {bar}");
                }
            }
        }
    }

    #[test]
    fn law_cancel_changes_nothing_over_generated_scores() {
        for case in generated() {
            for bar in 0..case.len() {
                for way in 0..3 {
                    let mut app = editing(Tab::Score, &case);
                    let (before, history) = (marks(&app), steps(&app));
                    app.open_section_mark(bar);
                    app.ui.dialogs.section_mark.as_mut().unwrap().text = "Typed".to_owned();
                    match way {
                        0 => app.answer_section_mark(SectionMarkAnswer::Cancel),
                        1 => app.ui.dialogs.close_picker(),
                        _ => assert!(app.back()),
                    }
                    assert!(closed(&app), "{case:?} bar {bar} way {way}");
                    assert_eq!(marks(&app), before, "{case:?} bar {bar} way {way}");
                    assert_eq!(steps(&app), history, "{case:?} bar {bar} way {way}");
                    assert!(!dirty(&app), "{case:?} bar {bar} way {way}");
                }
            }
        }
    }

    #[test]
    fn law_blank_is_refused_over_generated_scores() {
        for case in generated() {
            let mut app = editing(Tab::Score, &case);
            let (before, history) = (marks(&app), steps(&app));
            for bar in 0..case.len() {
                for blank in ["", " ", "\t ", "   "] {
                    answer(&mut app, bar, blank, SectionMarkAnswer::Set);
                    assert!(!app.set_section_mark(bar, blank), "{case:?} bar {bar} {blank:?}");
                }
            }
            assert_eq!(marks(&app), before, "{case:?}");
            assert_eq!(steps(&app), history, "{case:?}");
            assert!(!dirty(&app), "{case:?}");
        }
    }

    #[test]
    fn law_undo_redo_round_trip_over_generated_scores() {
        for case in generated() {
            for bar in 0..case.len() {
                let mut edits = vec![(SectionMarkAnswer::Set, "New mark")];
                if case[bar].is_some() {
                    edits.push((SectionMarkAnswer::Remove, ""));
                }
                for (kind, text) in edits {
                    let mut app = editing(Tab::Score, &case);
                    answer(&mut app, bar, text, kind);
                    let after = marks(&app);
                    app.undo();
                    app.redo();
                    assert_eq!(marks(&app), after, "{case:?} bar {bar} {kind:?}");
                }
            }
        }
    }

    #[test]
    fn law_next_letter_over_generated_scores() {
        for case in generated() {
            let highest = case
                .iter()
                .flatten()
                .filter(|m| m.len() == 1 && m.chars().all(|c| c.is_ascii_alphabetic()))
                .map(|m| m.to_ascii_uppercase().chars().next().unwrap())
                .max();
            let want = match highest {
                None => Some('A'),
                Some('Z') => None,
                Some(c) => Some((c as u8 + 1) as char),
            };
            assert_eq!(next_section_letter(&score(&case)), want, "{case:?}");
        }
    }

    #[test]
    fn law_not_in_the_metronome_over_generated_bars() {
        for case in generated() {
            let mut app = app();
            app.select_tab(Tab::Metronome);
            app.ui.mode = crate::Mode::Edit;
            let history = steps(&app);
            let bars = app.editor.doc().score().len();
            for bar in 0..bars.max(case.len()) {
                *app.editor.doc_mut().cursor_mut() =
                    app.editor.doc().score().clamp_cursor(Cursor::at(bar, 0));
                app.apply_tool(ToolId::MeasureSectionMark.tool());
                app.open_section_mark(bar);
                assert!(closed(&app), "bar {bar}");
                for text in case.iter().flatten() {
                    assert!(!app.set_section_mark(bar, text), "bar {bar} {text}");
                }
                assert!(!app.remove_section_mark(bar), "bar {bar}");
            }
            assert_eq!(marks(&app), owned(&[]));
            assert_eq!(steps(&app), history);
        }
    }
}
