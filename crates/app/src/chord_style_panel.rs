//! The chord style picker (More > Chord style): the chords all at once and
//! held (Block, as before), or strummed with a preset or a custom pattern,
//! and the spread of a stroke.

use eframe::egui::{self, Ui};
use grooph_measure::StrumPattern;

use crate::Grooph;
use crate::pickers::{ROW_HEIGHT, choice_grid, wide_button};
use crate::settings::{ChordSettings, STRUM_PRESETS};
use grooph_link::MAX_STRUM_SPREAD_MS;

/// The option of Block in the picker.
const BLOCK: usize = 0;
/// The option of the custom pattern: after Block and the presets.
const CUSTOM: usize = STRUM_PRESETS.len() + 1;

/// The picker option a pattern is: Block for none, the preset it is, else
/// the custom one.
fn option_of(pattern: Option<&str>) -> usize {
    match pattern {
        None => BLOCK,
        Some(text) => {
            STRUM_PRESETS.iter().position(|(_, preset)| *preset == text).map_or(CUSTOM, |i| i + 1)
        }
    }
}

/// The label of the chord style in the More menu.
pub(crate) fn chord_style_name(settings: &ChordSettings) -> String {
    match option_of(settings.pattern.as_deref()) {
        BLOCK => "Block".to_owned(),
        CUSTOM => "Strummed (custom)".to_owned(),
        i => format!("Strummed ({})", STRUM_PRESETS[i - 1].0),
    }
}

impl Grooph {
    /// The More menu's row: the style that plays, and whether a link sets it.
    pub(crate) fn chord_style_label(&self) -> String {
        let name = chord_style_name(&self.playback_ctl.chords);
        if self.chord_style.is_some() { format!("{name}, from the link") } else { name }
    }

    /// The picker's content. Returns whether it closes: after Block or a
    /// preset only.
    pub(crate) fn chord_style_choices(&mut self, ui: &mut Ui) -> bool {
        ui.weak("The chords of the progression: held all at once (Block), or strummed: the pattern plays each bar, strokes down and up, each sounding the chord of its moment.");
        ui.add_space(8.0);
        if self.chords.is_none() {
            ui.weak("Plays with a chord progression: open a link with chords, or a song.");
            ui.add_space(4.0);
        }

        let current = option_of(self.playback_ctl.chords.pattern.as_deref());
        let mut options = vec![(BLOCK, "Block (as now)".to_owned())];
        options.extend(
            STRUM_PRESETS.iter().enumerate().map(|(i, (name, _))| (i + 1, (*name).to_owned())),
        );
        options.push((CUSTOM, "Custom pattern".to_owned()));
        let mut picked = None;
        egui::ScrollArea::vertical().id_salt("chord_style_options").max_height(260.0).show(
            ui,
            |ui| {
                for option in options {
                    if let Some(choice) = choice_grid(ui, &[option], current, 1) {
                        picked = Some(choice);
                    }
                }
            },
        );

        let mut close = false;
        if let Some(choice) = picked {
            // The picker's choice replaces a link's strum for the session.
            self.chord_style = None;
            let settings = &mut self.playback_ctl.chords;
            match choice {
                BLOCK => {
                    settings.pattern = None;
                    close = true;
                }
                CUSTOM => {
                    if StrumPattern::parse(&settings.custom).is_ok() {
                        settings.pattern = Some(settings.custom.clone());
                    }
                }
                preset => {
                    settings.pattern = Some(STRUM_PRESETS[preset - 1].1.to_owned());
                    close = true;
                }
            }
        }

        let settings = &mut self.playback_ctl.chords;
        if settings.pattern.is_some() {
            ui.add_space(8.0);
            ui.add(
                egui::Slider::new(&mut settings.spread_ms, 0..=MAX_STRUM_SPREAD_MS)
                    .suffix(" ms")
                    .text("Spread"),
            );
            ui.weak("The time between a stroke's first and last tone.");
        }
        ui.add_space(8.0);
        ui.label("Custom pattern: one bar in the rhythm notation");
        ui.weak("Notes are strokes (q, e, s, h, w), r: a rest, > an accent, @D or @U the direction (down if none). Example: q@D e@D e@U r:e e@U e@D e@U");
        let edited =
            ui.add(egui::TextEdit::singleline(&mut settings.custom).desired_width(f32::INFINITY));
        match StrumPattern::parse(&settings.custom) {
            Ok(_) => {
                // Edits apply while the custom pattern is the one played.
                if edited.changed() && option_of(settings.pattern.as_deref()) == CUSTOM {
                    settings.pattern = Some(settings.custom.clone());
                }
            }
            Err(err) => {
                ui.colored_label(ui.visuals().error_fg_color, err.to_string());
            }
        }
        ui.add_space(12.0);
        if wide_button(ui, "Done", 17.0, ROW_HEIGHT).clicked() {
            close = true;
        }
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_style_names_block_a_preset_or_a_custom_pattern() {
        let mut settings = ChordSettings::default();
        assert_eq!(chord_style_name(&settings), "Block");
        settings.pattern = Some(STRUM_PRESETS[2].1.to_owned());
        assert_eq!(chord_style_name(&settings), "Strummed (Folk)");
        settings.pattern = Some("q@D e@U".to_owned());
        assert_eq!(chord_style_name(&settings), "Strummed (custom)");
    }
}
