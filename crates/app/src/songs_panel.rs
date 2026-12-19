//! The Songs picker (More > Songs): a songbook in the JazzStandards format
//! (see [`crate::songbook`]) loaded by the user, then a searchable list of
//! its songs. Choosing one puts its progression on the metronome, with its
//! meter, and opens the metronome.
//!
//! Sources, each only on the user's action: a file dropped on the app, a
//! file picked on the web (`<input type=file>`), a path typed natively, and
//! on the web a URL the user confirms (`fetch`, which the songbook's host
//! allows by CORS). Nothing is fetched at startup.

use crate::Grooph;
use crate::Mode;
use crate::documents::Document;
use crate::pickers::dialog_scroll_height;
use crate::songbook::{Rejected, Song, parse_songs};
use eframe::egui::{self, Button, Color32, Context, Ui, vec2};
use std::sync::Arc;

/// The songbook loaded and what the picker shows of it.
#[derive(Default)]
pub(crate) struct SongsDialog {
    /// Where the songbook came from (a file name or the URL).
    source: String,
    /// Every song of the songbook, in its order: imported or rejected.
    songs: Vec<Result<Song, Rejected>>,
    /// Why the last load failed, not a song's reason.
    error: Option<String>,
    /// The search field of the list.
    filter: String,
    /// The URL field (web).
    #[cfg(target_arch = "wasm32")]
    url: String,
    /// The path field (native).
    #[cfg(not(target_arch = "wasm32"))]
    path: String,
    /// Whether the rejected songs and their reasons are listed.
    show_rejected: bool,
}

impl SongsDialog {
    /// Replaces the songbook with the one in `text`; a text that is not a
    /// songbook keeps the old one and sets the error.
    pub(crate) fn load(&mut self, source: &str, text: &str) {
        match parse_songs(text) {
            Ok(songs) => {
                self.source = source.to_owned();
                self.songs = songs;
                self.error = None;
                self.show_rejected = false;
            }
            Err(err) => self.error = Some(format!("{source}: {err}")),
        }
    }

    /// The imported songs whose title or composer contains `filter`, in
    /// songbook order, with their index among all songs.
    pub(crate) fn matching(&self) -> Vec<(usize, &Song)> {
        let needle = self.filter.trim().to_lowercase();
        self.songs
            .iter()
            .enumerate()
            .filter_map(|(index, song)| song.as_ref().ok().map(|song| (index, song)))
            .filter(|(_, song)| {
                needle.is_empty()
                    || song.title.to_lowercase().contains(&needle)
                    || song.composer.to_lowercase().contains(&needle)
            })
            .collect()
    }

    fn imported_count(&self) -> usize {
        self.songs.iter().filter(|s| s.is_ok()).count()
    }
}

impl Grooph {
    /// The Songs picker's content. True when a song was chosen (the picker
    /// closes).
    pub(super) fn songs_panel(&mut self, ui: &mut Ui) -> bool {
        // A file dropped on the app, and the text read in the background (web).
        for file in ui.ctx().input(|i| i.raw.dropped_files.clone()) {
            read_dropped(file, ui.ctx());
        }
        if let Some((source, text)) = pending::take() {
            match text {
                Ok(text) => self.ui.dialogs.songs.load(&source, &text),
                Err(err) => self.ui.dialogs.songs.error = Some(format!("{source}: {err}")),
            }
        }

        let mut chosen = None;
        egui::ScrollArea::vertical().max_height(dialog_scroll_height(ui)).show(ui, |ui| {
            source_row(self, ui);
            ui.add_space(4.0);
            ui.label("Or drop a songbook (JSON) on the app.");
            if let Some(error) = &self.ui.dialogs.songs.error {
                ui.colored_label(Color32::from_rgb(200, 60, 60), error);
            }
            if self.ui.dialogs.songs.songs.is_empty() {
                return;
            }
            let dialog = &mut self.ui.dialogs.songs;
            ui.add_space(6.0);
            ui.label(format!(
                "{}: {} songs can be played, {} cannot.",
                dialog.source,
                dialog.imported_count(),
                dialog.songs.len() - dialog.imported_count(),
            ));
            ui.add(
                egui::TextEdit::singleline(&mut dialog.filter)
                    .hint_text("Search songs")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            for (index, song) in dialog.matching() {
                let meter = song.time_signature.to_string();
                let label = format!(
                    "{}\n{}   {meter}   {} bars",
                    song.title,
                    song.composer,
                    song.progression.len()
                );
                if ui.add(Button::new(label).min_size(vec2(ui.available_width(), 44.0))).clicked() {
                    chosen = Some(index);
                }
            }
            let rejected = dialog.songs.len() - dialog.imported_count();
            if rejected > 0 {
                ui.add_space(8.0);
                if ui.button(format!("{} songs cannot be played", rejected)).clicked() {
                    dialog.show_rejected = !dialog.show_rejected;
                }
                if dialog.show_rejected {
                    for song in dialog.songs.iter().filter_map(|s| s.as_ref().err()) {
                        ui.label(format!("{}: {}", song.title, song.reason));
                    }
                }
            }
        });

        let Some(index) = chosen else { return false };
        let song = match &self.ui.dialogs.songs.songs[index] {
            Ok(song) => song.clone(),
            Err(_) => return false,
        };
        self.use_song(song);
        true
    }

    /// Puts `song`'s progression on the metronome, with its meter, and opens it.
    fn use_song(&mut self, song: Song) {
        self.stop_transport(crate::StopReason::Other);
        self.chords = Some(song.progression);
        self.set_metronome_clicks(song.time_signature, None, None);
        self.show_document(Document::Metronome);
        self.ui.mode = Mode::Playback;
        self.notify(format!("{} · {}", song.title, song.time_signature));
    }
}

/// The source controls: a path on native; a file button and a URL on the web.
fn source_row(app: &mut Grooph, ui: &mut Ui) {
    #[cfg(target_arch = "wasm32")]
    {
        if ui.button("Choose a file…").clicked() {
            web::choose_file(ui.ctx().clone());
        }
        ui.add_space(6.0);
        ui.label("Or load a songbook from a URL:");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut app.ui.dialogs.songs.url)
                    .hint_text("https://…")
                    .desired_width(ui.available_width() - 70.0),
            );
            let url = app.ui.dialogs.songs.url.trim().to_owned();
            if ui.add_enabled(!url.is_empty(), Button::new("Load")).clicked() {
                web::fetch(url, ui.ctx().clone());
            }
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        ui.label("Path of a songbook file:");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut app.ui.dialogs.songs.path)
                    .desired_width(ui.available_width() - 70.0),
            );
            if ui.button("Open").clicked() {
                let path = app.ui.dialogs.songs.path.trim().to_owned();
                match std::fs::read_to_string(&path) {
                    Ok(text) => app.ui.dialogs.songs.load(&path, &text),
                    Err(err) => app.ui.dialogs.songs.error = Some(format!("{path}: {err}")),
                }
            }
        });
    }
}

/// Reads a dropped file into the pending slot: at once natively, in the
/// background on the web (browsers read files asynchronously).
fn read_dropped(file: Arc<dyn egui::DroppedFile + Send + Sync>, ctx: &Context) {
    let name =
        file.path().file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let ticket = pending::begin();
    #[cfg(target_arch = "wasm32")]
    {
        let ctx = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let text = file.bytes_async().await.and_then(utf8);
            pending::put(ticket, name, text);
            ctx.request_repaint();
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = ctx;
        pending::put(ticket, name, file.bytes().and_then(utf8));
    }
}

fn utf8(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| "not a text file".to_owned())
}

/// Text read in the background (web): `(source, text or error)`. Only the
/// newest load counts: a load that starts drops an older result not yet
/// taken, and an older load's result that arrives later is ignored, so the
/// last choice stays on the list.
mod pending {
    use std::cell::{Cell, RefCell};

    type Loaded = (String, Result<String, String>);

    thread_local! {
        static LOADED: RefCell<Option<Loaded>> = const { RefCell::new(None) };
        static NEWEST: Cell<u64> = const { Cell::new(0) };
    }

    /// Starts a load; its result is [`put`] with the returned ticket.
    pub(super) fn begin() -> u64 {
        LOADED.with(|slot| slot.borrow_mut().take());
        NEWEST.with(|newest| {
            let ticket = newest.get() + 1;
            newest.set(ticket);
            ticket
        })
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(super) fn put(ticket: u64, source: String, text: Result<String, String>) {
        if NEWEST.with(Cell::get) == ticket {
            LOADED.with(|slot| *slot.borrow_mut() = Some((source, text)));
        }
    }

    pub(super) fn take() -> Option<Loaded> {
        LOADED.with(|slot| slot.borrow_mut().take())
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::pending;
    use eframe::egui::Context;
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::wasm_bindgen::JsCast as _;
    use web_sys::wasm_bindgen::closure::Closure;
    use web_sys::{HtmlInputElement, Response};

    /// Opens the browser's file chooser for one songbook file; its text
    /// arrives in the next frames.
    pub(super) fn choose_file(ctx: Context) {
        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
        let Ok(element) = document.create_element("input") else { return };
        let Ok(input) = element.dyn_into::<HtmlInputElement>() else { return };
        input.set_type("file");
        input.set_accept(".json,application/json");
        let picked = input.clone();
        let on_change = Closure::once(move |_: web_sys::Event| {
            let Some(file) = picked.files().and_then(|files| files.get(0)) else { return };
            let name = file.name();
            let ticket = pending::begin();
            let ctx = ctx.clone();
            spawn_local(async move {
                let text = match JsFuture::from(file.text()).await {
                    Ok(value) => value.as_string().ok_or_else(|| "not text".to_owned()),
                    Err(_) => Err("cannot be read".to_owned()),
                };
                pending::put(ticket, name, text);
                ctx.request_repaint();
            });
        });
        input.set_onchange(Some(on_change.as_ref().unchecked_ref()));
        on_change.forget();
        input.click();
    }

    /// Fetches the songbook at `url` now (the user asked for it).
    pub(super) fn fetch(url: String, ctx: Context) {
        let Some(window) = web_sys::window() else { return };
        let ticket = pending::begin();
        spawn_local(async move {
            let text = async {
                let response = JsFuture::from(window.fetch_with_str(&url))
                    .await
                    .map_err(|_| "could not be reached".to_owned())?;
                let response: Response =
                    response.dyn_into().map_err(|_| "no response".to_owned())?;
                if !response.ok() {
                    return Err(format!("HTTP {}", response.status()));
                }
                let body = response.text().map_err(|_| "no text".to_owned())?;
                let body = JsFuture::from(body).await.map_err(|_| "no text".to_owned())?;
                body.as_string().ok_or_else(|| "not text".to_owned())
            }
            .await;
            pending::put(ticket, url, text);
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grooph_measure::TimeSignature;

    const SONGBOOK: &str = r#"[
        { "Title": "Blue Monk", "Composer": "Thelonious Monk", "Key": "Bb",
          "TimeSignature": "4/4", "Rhythm": "Medium Swing",
          "Sections": [ { "Label": "A", "MainSegment": { "Chords": "Bb7|Eb7|Bb7|Bb7" } } ] },
        { "Title": "Waltz", "Composer": "Anon", "TimeSignature": "3/4", "Rhythm": "Waltz",
          "Sections": [ { "Label": "A", "MainSegment": { "Chords": "Cm|Fm" } } ] },
        { "Title": "Broken", "Composer": "Anon", "TimeSignature": "4/4", "Rhythm": "Ballad",
          "Sections": [ { "Label": "A", "MainSegment": { "Chords": "Xq|C" } } ] }
    ]"#;

    #[test]
    fn a_load_that_started_later_wins_over_an_earlier_one_that_ends_later() {
        // A URL load starts, then a file is picked; the URL's text arrives last.
        let url = pending::begin();
        let file = pending::begin();
        pending::put(file, "local.json".to_owned(), Ok("[]".to_owned()));
        pending::put(url, "https://example.org/songs.json".to_owned(), Ok("[]".to_owned()));
        let (source, _) = pending::take().unwrap();
        assert_eq!(source, "local.json");
    }

    #[test]
    fn a_load_that_started_after_a_result_arrived_drops_that_result() {
        let first = pending::begin();
        pending::put(first, "a.json".to_owned(), Ok("[]".to_owned()));
        let _second = pending::begin();
        assert!(pending::take().is_none());
    }

    #[test]
    fn a_loaded_songbook_lists_its_imported_songs_and_counts_the_rest() {
        let mut dialog = SongsDialog::default();
        dialog.load("songs.json", SONGBOOK);
        assert_eq!(dialog.error, None);
        assert_eq!(dialog.imported_count(), 2);
        assert_eq!(dialog.songs.len(), 3);
        let titles: Vec<&str> = dialog.matching().iter().map(|(_, s)| s.title.as_str()).collect();
        assert_eq!(titles, ["Blue Monk", "Waltz"]);
    }

    #[test]
    fn the_search_matches_title_or_composer_case_insensitively() {
        let mut dialog = SongsDialog::default();
        dialog.load("songs.json", SONGBOOK);
        dialog.filter = "  MONK ".to_owned();
        let found: Vec<usize> = dialog.matching().iter().map(|(i, _)| *i).collect();
        assert_eq!(found, [0]);
        dialog.filter = "anon".to_owned();
        let found: Vec<usize> = dialog.matching().iter().map(|(i, _)| *i).collect();
        assert_eq!(found, [1]);
        dialog.filter = "nothing like this".to_owned();
        assert!(dialog.matching().is_empty());
    }

    #[test]
    fn a_text_that_is_not_a_songbook_keeps_the_last_one_and_says_why() {
        let mut dialog = SongsDialog::default();
        dialog.load("songs.json", SONGBOOK);
        dialog.load("notes.txt", "hello, not JSON");
        assert_eq!(dialog.imported_count(), 2);
        assert!(dialog.error.as_deref().unwrap().starts_with("notes.txt: not JSON"));
    }

    #[test]
    fn choosing_a_song_puts_its_progression_and_meter_on_the_metronome() {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        let song = parse_songs(SONGBOOK).unwrap().remove(1).unwrap();
        assert_eq!(song.time_signature, TimeSignature::new(3, 4));

        app.use_song(song);

        assert_eq!(app.chords.as_ref().map(|c| c.to_string()), Some("Cm|Fm".to_owned()));
        assert!(app.metronome_mode());
        assert_eq!(app.ui.mode, Mode::Playback);
        assert_eq!(app.metronome_meter(), TimeSignature::new(3, 4));
    }
}
