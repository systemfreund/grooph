//! Songs in the JazzStandards format (iReal Pro's chord charts, one JSON
//! list of songs): the title, composer, key, meter and a
//! [`ChordProgression`] of the chords in their bars. A song whose chords or
//! meter grooph cannot show is rejected with the reason, not dropped silently.
//!
//! This lives in the app, not in `grooph-measure`: the file format and its
//! chord spellings are the import's, and the model only takes the progression
//! that [`ChordProgression::parse`] reads from the mapped symbols.

use grooph_measure::{Chord, ChordProgression, TimeSignature};
use serde_json::Value;

/// A song that imported: what the list shows and what the metronome plays.
#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    pub title: String,
    pub composer: String,
    /// The key as the file writes it (`F`, `Dmin`), not mapped.
    pub key: Option<String>,
    pub time_signature: TimeSignature,
    pub progression: ChordProgression,
    /// What the import simplified, one line each (alternates dropped, ...).
    pub notes: Vec<String>,
}

/// A song that did not import, with the reason in words.
#[derive(Clone, Debug, PartialEq)]
pub struct Rejected {
    pub title: String,
    pub reason: String,
}

/// Parses a songbook (a JSON list of songs). Each song is either imported or
/// rejected; only text that is not such a list is an error.
pub fn parse_songs(json: &str) -> Result<Vec<Result<Song, Rejected>>, String> {
    let value: Value = serde_json::from_str(json).map_err(|err| format!("not JSON: {err}"))?;
    let Value::Array(items) = value else {
        return Err("expected a list of songs".to_owned());
    };
    Ok(items.iter().map(song).collect())
}

fn song(item: &Value) -> Result<Song, Rejected> {
    let title = text(item, "Title").unwrap_or("(untitled)").to_owned();
    let fail = |reason: String| Rejected { title: title.clone(), reason };
    let meter = text(item, "TimeSignature").ok_or_else(|| fail("no TimeSignature".to_owned()))?;
    let time_signature = meter
        .parse::<TimeSignature>()
        .ok()
        .filter(TimeSignature::is_supported)
        .ok_or_else(|| fail(format!("time signature {meter} is not one grooph offers")))?;
    let sections = item
        .get("Sections")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("no Sections".to_owned()))?;

    let mut bars: Vec<String> = Vec::new();
    let mut notes = Notes::default();
    for section in sections {
        let main = section
            .pointer("/MainSegment/Chords")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("a section has no chords".to_owned()))?;
        bars.extend(bar_symbols(main, &mut notes).map_err(&fail)?);
        if section.get("Repeats").is_some() {
            notes.repeats = true;
        }
        // The first ending follows its main segment; the others are not played.
        if let Some(first) =
            section.get("Endings").and_then(Value::as_array).and_then(|e| e.first())
        {
            let chords = first
                .get("Chords")
                .and_then(Value::as_str)
                .ok_or_else(|| fail("an ending has no chords".to_owned()))?;
            bars.extend(bar_symbols(chords, &mut notes).map_err(&fail)?);
            notes.endings = true;
        }
    }
    if bars.is_empty() {
        return Err(fail("no chords".to_owned()));
    }
    let progression =
        ChordProgression::parse(&bars.join("|")).map_err(|err| fail(err.to_string()))?;

    Ok(Song {
        title,
        composer: text(item, "Composer").unwrap_or_default().to_owned(),
        key: text(item, "Key").map(str::to_owned),
        time_signature,
        progression,
        notes: notes.lines(),
    })
}

/// What the import simplified, collected once per song.
#[derive(Default)]
struct Notes {
    alternates: bool,
    empty_slots: bool,
    endings: bool,
    repeats: bool,
}

impl Notes {
    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.alternates {
            lines.push("Chords in brackets are alternates: dropped".to_owned());
        }
        if self.empty_slots {
            lines.push("Empty chord slots dropped".to_owned());
        }
        if self.endings {
            lines.push("Each section plays its first ending after its main segment".to_owned());
        }
        if self.repeats {
            lines.push("Repeats are not unrolled: each section plays once".to_owned());
        }
        lines
    }
}

fn text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())
}

/// The grooph chord symbols of one chord string (`Am7|D7,G7|C`), one entry
/// per bar: a bar's chords are joined with spaces, as [`ChordProgression`]
/// reads them.
fn bar_symbols(chords: &str, notes: &mut Notes) -> Result<Vec<String>, String> {
    let chords = chords.trim().trim_matches('|');
    chords
        .split('|')
        .enumerate()
        .map(|(index, bar)| {
            let mut symbols = Vec::new();
            for slot in chord_slots(bar) {
                let slot = slot.trim();
                if slot.is_empty() {
                    notes.empty_slots = true;
                    continue;
                }
                // A parenthesised quality (`Cm(maj7)`) is part of the chord;
                // any other brackets hold alternates. The whole slot counts
                // only if grooph reads it: an alternate in a slash bass
                // (`C/E(G7)`) is not part of the bass note.
                if let Ok(symbol) = chord_symbol(slot)
                    && Chord::parse(&symbol).is_ok()
                {
                    symbols.push(symbol);
                    continue;
                }
                if slot.contains('(') {
                    notes.alternates = true;
                }
                let kept = strip_brackets(slot);
                let kept = kept.trim();
                if kept.is_empty() {
                    notes.empty_slots = true;
                    continue;
                }
                symbols.push(chord_symbol(kept)?);
            }
            if symbols.is_empty() {
                return Err(format!("bar {} has no chord", index + 1));
            }
            Ok(symbols.join(" "))
        })
        .collect()
}

/// The chord slots of a bar, split at its commas outside brackets, so an
/// alternate such as `(Em7,A7)` stays in its slot.
fn chord_slots(bar: &str) -> Vec<&str> {
    let mut slots = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (at, c) in bar.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                slots.push(&bar[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    slots.push(&bar[start..]);
    slots
}

/// The text without its `( ... )` groups: iReal writes alternate chords there.
fn strip_brackets(bar: &str) -> String {
    let mut out = String::with_capacity(bar.len());
    let mut depth = 0usize;
    for c in bar.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// One iReal chord (`Db7#9/Ab`) as the grooph symbol (`Db7#9/Ab`), its
/// quality mapped by [`quality_symbol`]. The bass is checked by
/// [`ChordProgression::parse`].
fn chord_symbol(token: &str) -> Result<String, String> {
    // `Am/maj7` is the minor-major seventh of its minor root (every such
    // slot in the file has one): `Ammaj7`, with any bass after it kept.
    if let Some((main, rest)) = token.split_once("/maj7")
        && (rest.is_empty() || rest.starts_with('/'))
    {
        return chord_symbol(&format!("{main}maj7{rest}"));
    }
    let unsupported = || format!("chord '{token}' is not a chord grooph shows");
    let (main, bass) = match token.split_once('/') {
        Some((main, bass)) if !bass.contains('/') => (main, Some(bass)),
        None => (token, None),
        Some(_) => return Err(unsupported()),
    };
    let root_len = match main.as_bytes() {
        [b'A'..=b'G', b'#' | b'b', ..] => 2,
        [b'A'..=b'G', ..] => 1,
        _ => return Err(unsupported()),
    };
    let (root, suffix) = main.split_at(root_len);
    let quality = quality_symbol(suffix)
        .ok_or_else(|| format!("chord '{token}': quality '{suffix}' is not one grooph shows"))?;
    Ok(match bass {
        Some(bass) => format!("{root}{quality}/{bass}"),
        None => format!("{root}{quality}"),
    })
}

/// grooph's symbol for an iReal quality. iReal's `o` and `0` are the
/// diminished and half-diminished signs; `-` is minor. Qualities grooph does
/// not have (`maj9`, `add9`, `m9`, ...) give `None`.
fn quality_symbol(suffix: &str) -> Option<&'static str> {
    Some(match suffix {
        "" => "",
        "m" | "-" => "m",
        "7" => "7",
        "maj7" | "M7" | "Δ7" | "Δ" => "maj7",
        "m7" | "-7" => "m7",
        "6" => "6",
        "m6" | "-6" => "m6",
        "9" => "9",
        "dim" | "o" => "dim",
        "o7" | "dim7" | "07" => "dim7",
        "m7b5" | "h" | "h7" | "ø" | "ø7" | "0" => "m7b5",
        "+" | "aug" => "+",
        "sus" | "sus4" => "sus4",
        "sus2" => "sus2",
        "7sus" | "7sus4" => "7sus4",
        "mmaj7" | "-maj7" | "m(maj7)" => "mmaj7",
        "7b9" => "7b9",
        "7#9" => "7#9",
        "7#5" | "7+" => "7#5",
        "7b5" => "7b5",
        "13" => "13",
        "11" => "11",
        "7#11" => "7#11",
        "7b13" => "7b13",
        "7alt" => "7alt",
        "7#5#9" | "7#9#5" => "7#9#5",
        "7b9#5" => "7b9#5",
        "7b5b9" => "7b5b9",
        "7b9b13" => "7b9b13",
        "7b9#11" => "7b9#11",
        "7b9sus" | "7b9sus4" => "7b9sus4",
        "7b5#9" => "7b5#9",
        "7#9#11" => "7#9#11",
        "maj9#11" => "maj9#11",
        "9b5" => "9b5",
        "maj13" => "maj13",
        "7b9#9" => "7b9#9",
        "7b13sus" | "7b13sus4" => "7b13sus4",
        "13#9" => "13#9",
        // A minor chord with its fifth raised: the minor line Dm Dmaug Dm6.
        "maug" => "m+",
        "9#11" => "9#11",
        "9#5" => "9#5",
        "9sus" | "9sus4" => "9sus4",
        "13b9" => "13b9",
        "13#11" => "13#11",
        "13sus" | "13sus4" => "13sus4",
        "69" => "69",
        "m69" | "-69" => "m69",
        "m9" | "-9" => "m9",
        "m11" | "-11" => "m11",
        "mb6" | "-b6" => "mb6",
        "m7b9" => "m7b9",
        "maj9" => "maj9",
        "mmaj9" | "-maj9" => "mmaj9",
        "maj7#11" => "maj7#11",
        "maj7#5" => "maj7#5",
        "add9" => "add9",
        "madd9" | "-add9" => "madd9",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(song: &str) -> Result<Song, Rejected> {
        let json = format!("[{song}]");
        let mut songs = parse_songs(&json).expect("a list of songs parses");
        assert_eq!(songs.len(), 1);
        songs.remove(0)
    }

    const BASIC: &str = r#"{
        "Title": "Demo Blues",
        "Composer": "A. Composer",
        "Key": "F",
        "Rhythm": "Medium Swing",
        "TimeSignature": "4/4",
        "Sections": [
            { "Label": "A", "MainSegment": { "Chords": "F7|Bb7|F7|C7" } }
        ]
    }"#;

    #[test]
    fn reads_title_composer_key_and_meter() {
        let song = one(BASIC).unwrap();
        assert_eq!(song.title, "Demo Blues");
        assert_eq!(song.composer, "A. Composer");
        assert_eq!(song.key.as_deref(), Some("F"));
        assert_eq!(song.time_signature, TimeSignature::FOUR_FOUR);
    }

    #[test]
    fn one_bar_per_pipe_with_one_chord_each() {
        let song = one(BASIC).unwrap();
        assert_eq!(song.progression.to_string(), "F7|A#7|F7|C7");
        assert_eq!(song.progression.len(), 4);
    }

    #[test]
    fn comma_inside_a_bar_makes_several_chords_in_that_bar() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Dm7,G7|C6")).unwrap();
        assert_eq!(song.progression.bars()[0].len(), 2);
        assert_eq!(song.progression.bars()[1].len(), 1);
        assert_eq!(song.progression.to_string(), "Dm7 G7|C6");
    }

    #[test]
    fn sections_are_flattened_in_order_and_each_first_ending_follows_its_main_segment() {
        let json = r#"{
            "Title": "Two Sections", "Composer": "", "Rhythm": "Ballad", "TimeSignature": "3/4",
            "Sections": [
                { "Label": "A", "MainSegment": { "Chords": "C|F" },
                  "Endings": [ { "Chords": "G" }, { "Chords": "C" } ] },
                { "Label": "B", "MainSegment": { "Chords": "Am|Dm" } }
            ]
        }"#;
        let song = one(json).unwrap();
        assert_eq!(song.progression.to_string(), "C|F|G|Am|Dm");
        assert_eq!(song.time_signature, TimeSignature::new(3, 4));
        assert!(song.notes.iter().any(|n| n.contains("first ending")));
    }

    #[test]
    fn a_missing_key_is_none_not_an_error() {
        let json = BASIC.replace("\"Key\": \"F\",", "");
        assert_eq!(one(&json).unwrap().key, None);
    }

    #[test]
    fn parenthesised_alternates_are_dropped() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Dmaj7(Em7b5),(A7b9)|Bb7")).unwrap();
        assert_eq!(song.progression.to_string(), "Dmaj7|A#7");
        assert!(song.notes.iter().any(|n| n.contains("alternate")));
    }

    #[test]
    fn a_quality_in_parentheses_is_kept() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Cm(maj7)|Dm7")).unwrap();
        assert_eq!(song.progression.to_string(), "Cmmaj7|Dm7");
        assert!(!song.notes.iter().any(|n| n.contains("alternate")));
    }

    #[test]
    fn a_comma_inside_an_alternate_does_not_split_the_bar() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Dmaj7(Em7b5,A7)|Bb7")).unwrap();
        assert_eq!(song.progression.to_string(), "Dmaj7|A#7");
    }

    #[test]
    fn a_slash_chord_with_an_alternate_in_its_bass_drops_the_alternate() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "C/E(G7)|Bb7")).unwrap();
        assert_eq!(song.progression.to_string(), "C/E|A#7");
        assert!(song.notes.iter().any(|n| n.contains("alternate")));
    }

    #[test]
    fn the_bracket_cases_of_one_song_import_together() {
        // A quality in brackets, a comma inside an alternate, and a slash
        // chord with an alternate in its bass, in one song.
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Cm(maj7)|Dmaj7(Em7b5,A7)|C/E(G7)")).unwrap();
        assert_eq!(song.progression.to_string(), "Cmmaj7|Dmaj7|C/E");
    }

    #[test]
    fn empty_chord_slots_after_a_comma_are_dropped() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "G7,Ab7,G7,|C7")).unwrap();
        assert_eq!(song.progression.bars()[0].len(), 3);
        assert_eq!(song.progression.len(), 2);
    }

    #[test]
    fn a_slash_bass_is_kept() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Eb7/F|Db7#9/Ab")).unwrap();
        // grooph writes its chords with sharps.
        assert_eq!(song.progression.to_string(), "D#7/F|C#7#9/G#");
    }

    #[test]
    fn ireal_spellings_map_to_grooph_symbols() {
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "A0|D07|Gb-7|Ebaug|Bbmaj7|E7b9")).unwrap();
        assert_eq!(song.progression.to_string(), "Am7b5|Ddim7|F#m7|D#+|A#maj7|E7b9");
    }

    #[test]
    fn the_extended_ireal_spellings_map_to_grooph_symbols() {
        let song = one(&BASIC.replace(
            "F7|Bb7|F7|C7",
            "E7#11|D-9|G7alt|C-11|Ab69|Bb-69|D-b6|Fmaj9|Gmaj7#11|G9sus|C13sus|Bb7b9sus|D7#5#9",
        ))
        .unwrap();
        assert_eq!(
            song.progression.to_string(),
            "E7#11|Dm9|G7alt|Cm11|G#69|A#m69|Dmb6|Fmaj9|Gmaj7#11|G9sus4|C13sus4|A#7b9sus4|D7#9#5"
        );
    }

    #[test]
    fn a_minor_chord_over_maj7_is_a_minor_major_seventh() {
        // Every `X/maj7` in the file has a minor root (217 slots, 98 songs):
        // the minor line Am Am/maj7 Am7 Am6. Its bass after `/` is kept.
        let song =
            one(&BASIC.replace("F7|Bb7|F7|C7", "Am/maj7|Am/maj7/G#|Dbm/maj7|Cm/maj7,Cm6")).unwrap();
        assert_eq!(song.progression.to_string(), "Ammaj7|Ammaj7/G#|C#mmaj7|Cmmaj7 Cm6");
    }

    #[test]
    fn maug_is_a_minor_chord_with_a_raised_fifth() {
        // `Dm,Dmaug|Dm6`: the fifth of a minor chord raised in a minor line.
        let song = one(&BASIC.replace("F7|Bb7|F7|C7", "Dm,Dmaug|Dm6")).unwrap();
        assert_eq!(song.progression.to_string(), "Dm Dm+|Dm6");
    }

    #[test]
    fn the_last_ireal_spellings_map_to_grooph_symbols() {
        let song =
            one(&BASIC.replace("F7|Bb7|F7|C7", "Cmaj9#11|C9b5|Cmaj13|C7b9#9|C7b13sus|C13#9"))
                .unwrap();
        assert_eq!(song.progression.to_string(), "Cmaj9#11|C9b5|Cmaj13|C7b9#9|C7b13sus4|C13#9");
    }

    #[test]
    fn a_quality_grooph_cannot_show_rejects_the_song_naming_it() {
        let rejected = one(&BASIC.replace("F7|Bb7|F7|C7", "F7|Dbsus7")).unwrap_err();
        assert_eq!(rejected.title, "Demo Blues");
        assert!(rejected.reason.contains("Dbsus7"), "{}", rejected.reason);
    }

    #[test]
    fn a_missing_time_signature_rejects_the_song() {
        let json = BASIC.replace("\"TimeSignature\": \"4/4\",", "");
        let rejected = one(&json).unwrap_err();
        assert!(rejected.reason.contains("TimeSignature"), "{}", rejected.reason);
    }

    #[test]
    fn a_meter_grooph_does_not_offer_rejects_the_song() {
        let rejected = one(&BASIC.replace("4/4", "20/4")).unwrap_err();
        assert!(rejected.reason.contains("20/4"), "{}", rejected.reason);
    }

    #[test]
    fn a_bar_with_no_chord_left_rejects_the_song() {
        let rejected = one(&BASIC.replace("F7|Bb7|F7|C7", "F7||C7")).unwrap_err();
        assert!(rejected.reason.contains("bar"), "{}", rejected.reason);
    }

    #[test]
    fn malformed_json_and_a_non_list_are_errors_not_panics() {
        assert!(parse_songs("{ not json").is_err());
        assert!(parse_songs("{\"Title\": \"x\"}").is_err());
    }

    #[test]
    fn one_bad_song_does_not_stop_the_others() {
        let json = format!("[{BASIC},{}]", BASIC.replace("F7|Bb7|F7|C7", "Xq|C"));
        let songs = parse_songs(&json).unwrap();
        assert_eq!(songs.len(), 2);
        assert!(songs[0].is_ok());
        assert!(songs[1].is_err());
    }
}
