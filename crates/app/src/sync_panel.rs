//! The Sync from picker (More > Sync from): the MIDI port whose Start, Stop
//! and Continue play, stop and continue the score, and whose clock sets the
//! tempo. Off by default.

use eframe::egui::{self, Ui};
use log::warn;

use crate::Grooph;
use crate::pickers::{ROW_HEIGHT, choice_grid, dialog_scroll_height, wide_button};

impl Grooph {
    /// The picker's content. Returns whether it closes: after Off only.
    pub(crate) fn sync_choices(&mut self, ui: &mut Ui) -> bool {
        ui.weak(
            "Start, Stop and Continue of this device play, stop and continue the score, \
             and its clock sets the tempo. The tempo setting is kept.",
        );
        ui.add_space(8.0);
        if self.playback_ctl.midi.sync_input.is_none() {
            ui.label("MIDI sync is not available here.");
            return false;
        }
        if self.playback_ctl.midi.sync_lost {
            ui.add_space(4.0);
            ui.colored_label(
                ui.visuals().error_fg_color,
                "The port is not there. The playback goes on at its last tempo until it is back.",
            );
        }

        let ports = self.playback_ctl.midi.sync_ports.clone();
        let saved = self.playback_ctl.devices.sync_port_id.clone();
        let connected =
            self.playback_ctl.midi.sync_input.as_ref().is_some_and(|input| input.is_connected());
        let current = connected
            .then(|| ports.iter().position(|(id, _)| Some(id) == saved.as_ref()))
            .flatten();
        let mut picked: Option<Option<usize>> = None;
        egui::ScrollArea::vertical()
            .id_salt("sync_ports")
            .max_height(dialog_scroll_height(ui))
            .show(ui, |ui| {
                if let Some(p) = choice_grid(ui, &[(None, "Off".to_owned())], current, 1) {
                    picked = Some(p);
                }
                for (i, (_, name)) in ports.iter().enumerate() {
                    if let Some(p) = choice_grid(ui, &[(Some(i), name.clone())], current, 1) {
                        picked = Some(p);
                    }
                }
            });

        let mut close = false;
        match picked {
            Some(None) => {
                self.sync_off();
                close = true;
            }
            Some(Some(i)) => self.sync_pick(i, &ports),
            None => {}
        }
        if let Some(err) = self.playback_ctl.midi.sync_error.clone() {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        if ports.is_empty() {
            ui.add_space(4.0);
            ui.weak("No device found. Connect one and look again.");
        }
        ui.add_space(8.0);
        if wide_button(ui, "Look for ports", 17.0, ROW_HEIGHT).clicked() {
            self.sync_refresh(grooph_clock::now_seconds());
        }
        close
    }

    /// Off: the port is closed and the sync stops following.
    fn sync_off(&mut self) {
        self.playback_ctl.devices.sync_port_id = None;
        let midi = &mut self.playback_ctl.midi;
        if let Some(input) = midi.sync_input.as_mut() {
            let _ = input.disconnect();
        }
        midi.sync_following = false;
        midi.sync_lost = false;
        midi.sync_error = None;
    }

    /// A port picked from the list: connected and saved, or not, with a note.
    fn sync_pick(&mut self, index: usize, ports: &[(String, String)]) {
        let Some((id, name)) = ports.get(index).cloned() else {
            return;
        };
        let midi = &mut self.playback_ctl.midi;
        // The picked device's transport takes over from the old one's.
        midi.sync_following = false;
        let Some(input) = midi.sync_input.as_mut() else {
            return;
        };
        match input.connect(index) {
            Ok(()) => {
                self.playback_ctl.devices.sync_port_id = Some(id);
                midi.sync_lost = false;
                midi.sync_error = None;
            }
            Err(e) => {
                warn!("Failed to connect the MIDI sync port: {e}");
                self.playback_ctl.devices.sync_port_id = None;
                midi.sync_error =
                    Some(format!("Could not connect to {name}. Is it still plugged in?"));
            }
        }
    }
}
