//! The MIDI out picker (More > MIDI out): the port the chords are sent to,
//! their channel, velocity and latency, the chord pad switch, and the drum
//! score's switch and channel.

use eframe::egui::{self, Ui};
use log::warn;

use crate::Grooph;
use crate::midi_out::lock;
use crate::pickers::{ROW_HEIGHT, choice_grid, dialog_scroll_height, wide_button};
use crate::shell::switch_row;

impl Grooph {
    /// The connected port's name for the More menu's row, or "Off".
    pub(crate) fn midi_out_label(&self) -> String {
        if self.midi_out().is_none() {
            return "Unavailable".to_owned();
        }
        if !self.midi_out_connected() {
            return "Off".to_owned();
        }
        let id = self.playback_ctl.devices.midi_out.port_id.as_deref();
        self.playback_ctl
            .midi
            .output_ports
            .iter()
            .find(|port| Some(port.id.as_str()) == id)
            .map_or("Connected".to_owned(), |port| port.name.clone())
    }

    /// The picker's content. Returns whether it closes: after Off only.
    pub(crate) fn midi_out_choices(&mut self, ui: &mut Ui) -> bool {
        ui.weak("Chords as notes to a synth, a DAW or a drum machine, timed with the click.");
        ui.add_space(8.0);
        let Some(output) = self.midi_out().cloned() else {
            ui.label("MIDI out is not available here.");
            return false;
        };
        // The browser asks for MIDI access on a user action only.
        if !lock(&output).is_ready() {
            ui.label("Allow the browser to use MIDI, then pick a port.");
            ui.add_space(4.0);
            if wide_button(ui, "Allow MIDI", 17.0, ROW_HEIGHT).clicked() {
                lock(&output).request_access();
                self.playback_ctl.midi.output_pending = true;
            }
            if let Some(err) = lock(&output).access_error() {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
        }

        let ports = self.playback_ctl.midi.output_ports.clone();
        let saved = self.playback_ctl.devices.midi_out.port_id.clone();
        let connected = self.midi_out_connected();
        let current = connected
            .then(|| ports.iter().position(|port| Some(&port.id) == saved.as_ref()))
            .flatten();
        let mut picked: Option<Option<usize>> = None;
        egui::ScrollArea::vertical()
            .id_salt("midi_out_ports")
            .max_height(dialog_scroll_height(ui))
            .show(ui, |ui| {
                if let Some(p) = choice_grid(ui, &[(None, "Off".to_owned())], current, 1) {
                    picked = Some(p);
                }
                for (i, port) in ports.iter().enumerate() {
                    if let Some(p) = choice_grid(ui, &[(Some(i), port.name.clone())], current, 1) {
                        picked = Some(p);
                    }
                }
            });

        let mut close = false;
        match picked {
            Some(None) => {
                lock(&output).disconnect();
                self.playback_ctl.devices.midi_out.port_id = None;
                self.playback_ctl.midi.output_error = None;
                close = true;
            }
            Some(Some(idx)) => {
                let id = ports[idx].id.clone();
                match lock(&output).connect(&id) {
                    Ok(()) => {
                        self.playback_ctl.devices.midi_out.port_id = Some(id);
                        self.playback_ctl.midi.output_error = None;
                    }
                    Err(err) => {
                        warn!("Failed to connect MIDI out: {err}");
                        self.playback_ctl.devices.midi_out.port_id = None;
                        self.playback_ctl.midi.output_error = Some(format!(
                            "Could not connect to {}. Is it still plugged in?",
                            ports[idx].name
                        ));
                    }
                }
            }
            None => {}
        }
        if let Some(err) = self.playback_ctl.midi.output_error.clone() {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        if ports.is_empty() {
            ui.add_space(4.0);
            ui.weak("No port found. Connect one and look again.");
        }
        ui.add_space(8.0);
        if wide_button(ui, "🔄  Look for ports", 17.0, ROW_HEIGHT).clicked() {
            self.refresh_midi_out();
        }

        ui.add_space(12.0);
        let settings = &mut self.playback_ctl.devices.midi_out;
        ui.add(egui::Slider::new(&mut settings.channel, 1..=16).text("Channel"));
        ui.add(egui::Slider::new(&mut settings.velocity, 1..=127).text("Velocity"));
        ui.add(
            egui::Slider::new(&mut settings.latency_ms, 0.0..=200.0).suffix(" ms").text("Latency"),
        );
        ui.weak("A correction for the synth's delay: the notes are sent this much ahead.");
        ui.add_space(8.0);
        switch_row(ui, "Chord pad", &mut settings.chord_pad);
        switch_row(ui, "Drum score", &mut settings.drum_score);
        if settings.drum_score {
            ui.add(egui::Slider::new(&mut settings.drum_channel, 1..=16).text("Drum channel"));
            ui.weak("The drum score's hits as notes, at the drum map's notes of the MIDI input.");
        }
        close
    }
}
