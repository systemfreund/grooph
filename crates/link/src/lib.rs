//! Shareable links: open a rhythm, a generated exercise or a plain metronome
//! from URL query parameters, and build such links.
//!
//! | Parameter | Meaning |
//! |-----------|---------|
//! | `v`       | Link version, see below; [`SharedLink::to_url`] always writes the current one |
//! | `bpm`     | Tempo in quarter notes per minute, 20-300; the tempo of the page the link opens. Not written for the score tab, whose tempo is in `r`; read, it wins over `r`'s first `♩=` |
//! | `r`       | Rhythm in the text notation of [`grooph_measure::notation`], on the one line or a drum kit's ([`is_kit`]); with tempo changes (`♩=96` at the start of a bar), and for the score tab its start tempo in the first bar |
//! | `ts`      | Time signature, e.g. `7/8`; default for `r`, the generator's meter, or on its own the metronome in that meter (the rhythm stays) |
//! | `groups`  | Grouping of `ts`, e.g. `3+2+2` for 7/8, one the meter offers ([`TimeSignature::groupings`]); default the usual one |
//! | `sub`     | Generator subdivision: `8`, `16`, `3` (triplets) or `mix` |
//! | `lvl`     | Generator complexity 1-5 |
//! | `bars`    | Generator bars 1-8 |
//! | `space`   | Generator rests 0.0-1.0 |
//! | `seed`    | Generator seed; the same parameters and seed give the same rhythm in the same app version (a generator update may change it) |
//! | `swing`   | Swing in percent, 50 (straight) to 75 (dotted); 66 is a triplet feel |
//! | `su`      | Swung note value: `8` (default) or `16`; needs `swing` |
//! | `subdivision` | Click bar of the subdivision picker for the meter of `r` or `ts`: `none` (one click per beat group) or the code of its notes, e.g. `s`, `t16` ([`grooph_measure::click::subdivisions`]); not together with `click` |
//! | `click`   | Click bar of the meter of `r` (its first measure) or `ts`: one measure in the text notation, without the time signature (`>` strong, plain medium, `(e)` soft, rest off), on the one line |
//! | `poly`    | Polyrhythm `n:m` (n clicks in the time of m beat units) the metronome plays against the click bar of `ts`, its counter bar built as the app's picker does (see [`grooph_measure::counter`]); needs `ts` without `r` or the generator |
//! | `counter` | The counter rhythm written out like `click`, for one whose clicks were edited; otherwise as `poly`. Not together with `poly` |
//! | `hiderests` | The rests the drum kit's staff of `r` leaves out in bars of two voices: `lower` (the feet's) or `both`; default none ([`HiddenRests`]) |
//! | `chords`  | A chord progression ([`ChordProgression`]): bars separated by `|`, chords in a bar by `+` (a space); with `ts` or `r`, or on its own; not with the generator. Its bars loop independently of the score's length |
//! | `strum`   | The strum pattern of `chords` ([`StrumPattern`]): one bar in the rhythm notation, each note a stroke, `r:` a rest, `>` an accent, `@D` or `@U` the direction; only with `chords`. Absent: the chords sound all at once |
//! | `strumms` | The spread of a stroke in milliseconds, 0-100, default 15; only with `strum` |
//! | `marks`   | The section marks of `r`'s score ([`Score::annotations`]): `bar:text` items separated by `,`, e.g. `1:A,9:Chorus`; bars count from 1 in digits without a leading zero, the text percent-encoded (`,` and `:` in it too). Needs `r`; only one `marks`. A bar past the score, a bar marked twice or an empty text is an error ([`Score::set_section`]). Older builds ignore it and open the score without marks |
//! | `p`       | The page `r` was shared from: `score` for the score tab, where it opens again ([`SharedLink::score_tab`]); without it a rhythm of the one line opens on the practice page, a kit's on the score tab |
//!
//! Any of `sub`, `lvl`, `bars`, `space` or `seed` selects the generator;
//! unknown parameters are ignored. [`SharedLink::to_url`] is the inverse of
//! [`parse_query`].
//!
//! ## Versions
//!
//! - Version 1 (links without `v`): `bpm` counted the meter's beat unit, so
//!   in x/8 eighths and in x/16 sixteenths per minute.
//! - Version 2 (`v=2`, [`LINK_VERSION`]): `bpm` always counts quarters.
//!
//! [`parse_query`] converts the tempo of a version 1 link to quarters, so an
//! old 7/8 link at `bpm=140` opens at 70 and plays as fast as it used to. A
//! score mixing beat units is converted by its first measure.

use grooph_measure::chord::ChordProgression;
use grooph_measure::click::{ClickLevel, meter_click_bar, subdivision_of, subdivisions};
use grooph_measure::counter::ratio_of;
use grooph_measure::counter::{Ratio, counter_bar, counter_ratios, is_ratio_bar, own_ratios};
use grooph_measure::generator::{
    GeneratorSettings, MAX_BARS, MAX_COMPLEXITY, Subdivision, supports_time_signature,
};
use grooph_measure::grid::DEFAULT_GRID;
use grooph_measure::notation::{
    format_score, format_score_with_tempo, parse_score, parse_score_stated,
};
use grooph_measure::swing::{MAX_SWING_PERCENT, MIN_SWING_PERCENT, Swing, SwingUnit};
use grooph_measure::tempo::{DEFAULT_BPM, MAX_BPM, MIN_BPM};
use grooph_measure::{
    ChordStyle, HiddenRests, MarkError, Measure, MeasureIdx, ParseTimeSignatureError, Payload,
    Score, StaffKind, StrumPattern, TimeSignature,
};
use std::fmt::Write as _;

/// Version [`SharedLink::to_url`] writes as `v`.
pub const LINK_VERSION: u32 = 2;

/// The spread of a strummed stroke in milliseconds when `strumms` is absent.
pub const DEFAULT_STRUM_SPREAD_MS: u16 = 15;

/// The largest spread `strumms` takes.
pub const MAX_STRUM_SPREAD_MS: u16 = 100;

/// What a link opens. Every part is optional; a link with only `bpm` just
/// sets the tempo.
#[derive(Clone, Debug, Default)]
pub struct SharedLink {
    pub bpm: Option<u32>,
    pub swing: Option<Swing>,
    pub content: Option<LinkContent>,
    /// Click bar of the content's meter (the first measure's meter).
    pub click: Option<Measure>,
    /// Counter rhythm of the metronome's meter.
    pub counter: Option<Measure>,
    /// The ratio `counter` was picked as. [`SharedLink::to_url`] writes it
    /// as `poly` while `counter` is that ratio's bar, else the bar itself.
    pub poly: Option<Ratio>,
    /// The score was shared from the score tab and opens there, also on
    /// the one line (`p=score`; needs a score).
    pub score_tab: bool,
    /// The chord progression (`chords`), looping on its own bars.
    pub chords: Option<ChordProgression>,
    /// How the chords sound: all at once (`Block`, the default) or strummed
    /// (`strum`, `strumms`); only with `chords`.
    pub chord_style: ChordStyle,
}

#[derive(Clone, Debug)]
pub enum LinkContent {
    /// A fixed score (`r`).
    Score(Score),
    /// One measure of beat-unit notes in this meter (`ts` on its own).
    Metronome(TimeSignature),
    /// Generator settings; `seed: None` draws a random rhythm.
    Generator { settings: GeneratorSettings, seed: Option<u64> },
}

/// Parse a URL query string (with or without the leading `?`). Returns
/// `Ok(None)` if it contains none of the link parameters. A query without
/// `v` is a version 1 link (see the [crate docs](crate)).
pub fn parse_query(query: &str) -> Result<Option<SharedLink>, String> {
    parse_query_with_default_version(query, 1)
}

/// [`parse_query`] for queries that count `bpm` in quarters even without
/// `v`, such as links written by hand for the current app.
pub fn parse_query_current(query: &str) -> Result<Option<SharedLink>, String> {
    parse_query_with_default_version(query, LINK_VERSION)
}

fn parse_query_with_default_version(
    query: &str,
    default_version: u32,
) -> Result<Option<SharedLink>, String> {
    let mut version = default_version;
    let mut bpm = None;
    let mut rhythm = None;
    let mut ts = None;
    let mut sub = None;
    let mut lvl = None;
    let mut bars = None;
    let mut space = None;
    let mut seed = None;
    let mut swing_percent = None;
    let mut swing_unit = None;
    let mut click = None;
    let mut counter = None;
    let mut poly = None;
    let mut groups = None;
    let mut subdivision = None;
    let mut hidden_rests = None;
    let mut score_tab = false;
    let mut chords = None;
    // The tempo bar 1 of `r` states (`♩=96`), in quarters in every version.
    let mut stated = None;
    let mut strum = None;
    let mut strum_spread = None;
    // `marks` as written, split into items before its texts are decoded.
    let mut marks: Option<&str> = None;

    for pair in query.trim_start_matches('?').split('&').filter(|p| !p.is_empty()) {
        let (key, raw) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(raw);
        match key {
            "v" => version = parse_in_range("v", &value, 1, LINK_VERSION)?,
            "bpm" => bpm = Some(parse_in_range("bpm", &value, MIN_BPM, MAX_BPM)?),
            "r" => rhythm = Some(value),
            "ts" => ts = Some(parse_meter(&value)?),
            "groups" => groups = Some(value),
            "subdivision" => subdivision = Some(value),
            "sub" => sub = Some(parse_subdivision(&value)?),
            "lvl" => lvl = Some(parse_in_range("lvl", &value, 1, MAX_COMPLEXITY)?),
            "bars" => bars = Some(parse_in_range("bars", &value, 1, MAX_BARS)?),
            "space" => space = Some(parse_space(&value)?),
            "seed" => {
                seed = Some(value.parse::<u64>().map_err(|_| format!("invalid seed '{value}'"))?)
            }
            "swing" => {
                swing_percent =
                    Some(parse_in_range("swing", &value, MIN_SWING_PERCENT, MAX_SWING_PERCENT)?)
            }
            "su" => swing_unit = Some(parse_swing_unit(&value)?),
            "click" => click = Some(value),
            "counter" => counter = Some(value),
            "poly" => poly = Some(value.parse::<Ratio>().map_err(|e| format!("poly: {e}"))?),
            "hiderests" => hidden_rests = Some(parse_hidden_rests(&value)?),
            "p" => score_tab = parse_page(&value)?,
            "chords" => chords = Some(value),
            "strum" => strum = Some(value),
            // Raw: an encoded `,` or `:` in a text is no separator.
            "marks" => {
                if marks.replace(raw).is_some() {
                    return Err("marks: given twice; write all marks in one marks parameter".into());
                }
            }
            "strumms" => {
                strum_spread = Some(parse_in_range("strumms", &value, 0, MAX_STRUM_SPREAD_MS)?)
            }
            _ => {}
        }
    }

    let swing = match (swing_percent, swing_unit) {
        (Some(percent), unit) => Some(Swing { unit: unit.unwrap_or_default(), percent }),
        (None, Some(_)) => return Err("su needs a swing amount (swing=50-75)".into()),
        (None, None) => None,
    };

    let ts = match (ts, groups) {
        (ts, None) => ts,
        (None, Some(_)) => return Err("groups needs a time signature (ts)".into()),
        (Some(ts), Some(text)) => Some(grouped(ts, &text)?),
    };

    if hidden_rests.is_some() && rhythm.is_none() {
        return Err("hiderests needs a rhythm (r)".into());
    }
    if marks.is_some() && rhythm.is_none() {
        return Err("marks needs a rhythm (r)".into());
    }
    if score_tab && rhythm.is_none() {
        return Err("p needs a rhythm (r)".into());
    }
    let generator =
        sub.is_some() || lvl.is_some() || bars.is_some() || space.is_some() || seed.is_some();
    if generator && chords.is_some() {
        return Err("chords (chords) do not go with generator parameters; use a rhythm (r) or a time signature (ts)".into());
    }
    let chords = chords
        .map(|text| ChordProgression::parse(&text).map_err(|e| format!("chords: {e}")))
        .transpose()?;
    let chord_style = match (strum, strum_spread) {
        (None, None) => ChordStyle::Block,
        (None, Some(_)) => return Err("strumms needs a strum pattern (strum)".into()),
        (Some(_), _) if chords.is_none() => return Err("strum needs chords (chords)".into()),
        (Some(text), spread) => ChordStyle::Strum {
            pattern: StrumPattern::parse(&text).map_err(|e| format!("strum: {e}"))?,
            spread_ms: spread.unwrap_or(DEFAULT_STRUM_SPREAD_MS),
        },
    };
    let content = if let Some(text) = rhythm {
        if generator {
            return Err("use either a rhythm (r) or generator parameters, not both".into());
        }
        // A leading time signature in `r` overrides `ts`.
        let text = match ts {
            Some(ts) => format!("{ts} {text}"),
            None => text,
        };
        let (mut score, tempo) = parse_score_stated(&text).map_err(|e| format!("rhythm: {e}"))?;
        stated = tempo;
        score.hidden_rests = hidden_rests.unwrap_or_default();
        if let Some(raw) = marks {
            apply_marks(&mut score, parse_marks(raw)?)?;
        }
        Some(LinkContent::Score(score))
    } else if generator {
        let defaults = GeneratorSettings::default();
        let time_signature = ts.unwrap_or(defaults.time_signature);
        if !supports_time_signature(time_signature) {
            return Err("the generator does not support this time signature".into());
        }
        let settings = GeneratorSettings {
            subdivision: sub.unwrap_or(defaults.subdivision),
            complexity: lvl.unwrap_or(defaults.complexity),
            bars: bars.unwrap_or(defaults.bars),
            time_signature,
            space: space.unwrap_or(defaults.space),
            custom_figures_enabled: false,
            ..defaults
        };
        Some(LinkContent::Generator { settings, seed })
    } else {
        ts.map(LinkContent::Metronome)
    };

    let first_ts = content.as_ref().and_then(LinkContent::first_time_signature);
    let click = match (click, subdivision) {
        (None, None) => None,
        (Some(_), Some(_)) => return Err("use either subdivision or click, not both".into()),
        (Some(text), None) => {
            let Some(ts) = first_ts else {
                return Err("click needs a rhythm (r) or a time signature (ts)".into());
            };
            Some(single_measure("click", ts, &text)?)
        }
        (None, Some(code)) => {
            let Some(ts) = first_ts else {
                return Err("subdivision needs a rhythm (r) or a time signature (ts)".into());
            };
            Some(subdivision_bar(ts, code.trim())?)
        }
    };
    let metronome_meter = |name: &str| match content.as_ref() {
        Some(&LinkContent::Metronome(ts)) => Ok(ts),
        _ => Err(format!("{name} needs a time signature (ts) without a rhythm")),
    };
    let counter = match (counter, poly) {
        (None, None) => None,
        (Some(_), Some(_)) => return Err("use either poly or counter, not both".into()),
        (Some(text), None) => Some(single_measure("counter", metronome_meter("counter")?, &text)?),
        (None, Some(ratio)) => Some(poly_bar(metronome_meter("poly")?, ratio)?),
    };

    if version == 1
        && let Some(tempo) = bpm
        && let Some(ts) = content.as_ref().and_then(LinkContent::first_time_signature)
    {
        bpm = Some(quarter_bpm(tempo, ts));
    }
    // `bpm=` wins over bar 1's `♩=`, and is then the score's start tempo.
    let mut content = content;
    if let Some(LinkContent::Score(score)) = &mut content {
        bpm = bpm.or(stated);
        if let Some(tempo) = bpm {
            score.set_start_bpm(tempo);
        }
    }

    if bpm.is_none() && swing.is_none() && content.is_none() && chords.is_none() {
        Ok(None)
    } else {
        Ok(Some(SharedLink {
            bpm,
            swing,
            content,
            click,
            counter,
            poly,
            score_tab,
            chords,
            chord_style,
        }))
    }
}

/// One item of `marks`: the bar (an index) and its decoded text, and the
/// item as written, decoded, for the errors.
struct MarkItem {
    bar: MeasureIdx,
    text: String,
    item: String,
}

/// The items of `marks`' raw value: split on its raw `,` and each at its
/// first raw `:`, then decoded, so an encoded `,` or `:` stays in a text.
/// A bar is digits from 1 without a leading zero.
fn parse_marks(raw: &str) -> Result<Vec<MarkItem>, String> {
    raw.split(',')
        .map(|raw_item| {
            if raw_item.is_empty() {
                return Err("marks: an empty item; expected bar:text such as 9:Chorus".to_owned());
            }
            let item = percent_decode(raw_item);
            let Some((raw_bar, raw_text)) = raw_item.split_once(':') else {
                return Err(format!("marks: '{item}' is not bar:text, such as 9:Chorus"));
            };
            let bar = Some(raw_bar)
                .filter(|b| b.bytes().all(|c| c.is_ascii_digit()) && !b.starts_with('0'))
                .and_then(|b| b.parse::<MeasureIdx>().ok())
                .filter(|&n| n >= 1)
                .ok_or_else(|| {
                    format!(
                        "marks: bar '{}' in '{item}' must be a bar number from 1, digits only",
                        percent_decode(raw_bar)
                    )
                })?;
            Ok(MarkItem { bar: bar - 1, text: percent_decode(raw_text), item })
        })
        .collect()
}

/// Mark `score` with `items`, in their order, through the checks of
/// [`Score::set_section`]; a bar marked twice is an error naming both
/// items, not a replacement.
fn apply_marks(score: &mut Score, items: Vec<MarkItem>) -> Result<(), String> {
    let mut applied: Vec<(MeasureIdx, String)> = Vec::new();
    for MarkItem { bar, text, item } in items {
        if let Some((_, first)) = applied.iter().find(|(b, _)| *b == bar) {
            return Err(format!("marks: bar {} has two marks ('{first}' and '{item}')", bar + 1));
        }
        score.set_section(bar, &text).map_err(|e| match e {
            MarkError::NoSuchBar => format!(
                "marks: bar {} in '{item}' is past the score's {} bars",
                bar + 1,
                score.len()
            ),
            MarkError::Empty => format!("marks: '{item}' has no text"),
        })?;
        applied.push((bar, item));
    }
    Ok(())
}

/// The value of `marks` for `score`, encoded: `1:A,9:Chorus`; `None`
/// without marks. Only the marks this build knows: a newer build's
/// annotations are left out.
fn marks_value(score: &Score) -> Option<String> {
    let items: Vec<String> = score
        .annotations()
        .iter()
        .map(|annotation| {
            let Payload::Section(text) = &annotation.payload;
            format!("{}:{}", annotation.at.bar() + 1, encode_mark_text(text))
        })
        .collect();
    (!items.is_empty()).then(|| items.join(","))
}

/// A mark's text for `marks`: the unreserved bytes as they are, a space as
/// `+`, every other byte (`,` and `:` too) as `%XX`.
fn encode_mark_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The meter of `ts`, without a grouping: that is `groups`.
fn parse_meter(value: &str) -> Result<TimeSignature, String> {
    // The old form, groups in front (`2+2+3/8`; a `+` typed into a link
    // decodes to a space), points to the new one.
    if let Some((top, unit)) = value.trim().split_once('/')
        && top.contains(|c: char| c == '+' || c.is_whitespace())
    {
        let groups: Vec<&str> =
            top.split(|c: char| c == '+' || c.is_whitespace()).filter(|g| !g.is_empty()).collect();
        let beats = groups
            .iter()
            .try_fold(0u32, |sum, g| sum.checked_add(g.parse::<u32>().ok()?))
            .filter(|_| groups.len() > 1);
        return Err(match beats {
            Some(beats) => format!(
                "time signature '{value}': the grouping goes into its own parameter, ts={beats}/{unit}&groups={}",
                groups.join("+")
            ),
            None => format!("time signature '{value}': {}", ParseTimeSignatureError::Malformed),
        });
    }
    value.parse::<TimeSignature>().map_err(|e| format!("time signature '{value}': {e}"))
}

/// `ts` grouped as `text` says (`3+2+2`; a `+` decoded to a space counts
/// too), if the meter offers that grouping.
fn grouped(ts: TimeSignature, text: &str) -> Result<TimeSignature, String> {
    let groups = text
        .split(|c: char| c == '+' || c.is_whitespace())
        .filter(|g| !g.is_empty())
        .map(str::parse::<u8>)
        .collect::<Result<Vec<_>, _>>()
        .ok()
        .filter(|groups| groups.len() > 1)
        .ok_or_else(|| format!("groups '{text}': expected beat groups such as 3+2+2"))?;
    let label = groups.iter().map(u8::to_string).collect::<Vec<_>>().join("+");
    let sum: u32 = groups.iter().map(|&g| u32::from(g)).sum();
    if sum != u32::from(ts.beats) {
        return Err(format!("groups {label} add up to {sum} beats, but {ts} has {}", ts.beats));
    }
    let offered = ts.groupings();
    match offered.iter().position(|g| *g == groups) {
        Some(grouping) => Ok(ts.with_grouping(grouping as u8)),
        None => {
            let labels: Vec<String> = offered
                .iter()
                .map(|g| g.iter().map(u8::to_string).collect::<Vec<_>>().join("+"))
                .collect();
            Err(format!("groups {label} do not fit {ts}, which takes {}", labels.join(" or ")))
        }
    }
}

/// The click bar of the subdivision picker's option `code` in `ts`; the
/// error names the options the meter has.
fn subdivision_bar(ts: TimeSignature, code: &str) -> Result<Measure, String> {
    let options = subdivisions(ts);
    if let Some(option) = options.iter().find(|o| o.code == code) {
        return Ok(option.bar.clone());
    }
    let codes: Vec<&str> = options.iter().map(|o| o.code.as_str()).collect();
    Err(format!("subdivision {code} does not fit {ts}: it takes {}", codes.join(", ")))
}

/// The page of `p`: `score` is the score tab.
fn parse_page(value: &str) -> Result<bool, String> {
    match value {
        "score" => Ok(true),
        _ => Err(format!("p must be score, got '{value}'")),
    }
}

/// `hiderests`' value: `lower` or `both`.
fn parse_hidden_rests(value: &str) -> Result<HiddenRests, String> {
    HiddenRests::ALL
        .into_iter()
        .find(|&hidden| hidden_rests_code(hidden) == Some(value))
        .ok_or_else(|| format!("hiderests '{value}': expected lower or both"))
}

/// The `hiderests` value of `hidden`, none for the default.
fn hidden_rests_code(hidden: HiddenRests) -> Option<&'static str> {
    match hidden {
        HiddenRests::None => None,
        HiddenRests::Lower => Some("lower"),
        HiddenRests::Both => Some("both"),
    }
}

/// `ts` and, unless it is the usual one, `groups` for the meter `ts`.
fn push_meter(params: &mut Vec<(&str, String)>, ts: TimeSignature) {
    params.push(("ts", format!("{}/{}", ts.beats, ts.beat_unit)));
    if ts.grouping != 0 {
        params.push(("groups", ts.groups_label()));
    }
}

/// The counter bar of `ratio` in `ts`, as the app's polyrhythm picker builds
/// it (any ratio of one's own); the error names the rule and the ratios the
/// picker shows first.
fn poly_bar(ts: TimeSignature, ratio: Ratio) -> Result<Measure, String> {
    if own_ratios(ts).contains(&ratio)
        && let Some(bar) = counter_bar(ts, ratio)
    {
        return Ok(bar);
    }
    let spans: Vec<String> = (1..=ts.beats)
        .filter(|&s| ts.beats.is_multiple_of(s) && own_ratios(ts).iter().any(|r| r.span == s))
        .map(|s| s.to_string())
        .collect();
    let offered: Vec<String> = counter_ratios(ts).iter().map(Ratio::to_string).collect();
    Err(format!(
        "poly {ratio} does not fit {ts}: it takes n:m with m one of {} and at least two clicks once reduced (not 2:4, which is 1:2), such as {}",
        spans.join(", "),
        offered.join(", ")
    ))
}

/// The one measure of `ts` that `text` (without the time signature) writes,
/// for the parameter `name`.
fn single_measure(name: &str, ts: TimeSignature, text: &str) -> Result<Measure, String> {
    let score = parse_score(&format!("{ts} {text}")).map_err(|e| format!("{name}: {e}"))?;
    if is_kit(&score) {
        return Err(format!(
            "{name}: a click bar is on the one line; drum kit notation (instruments such as K:q, voices split by ;) does not fit it"
        ));
    }
    let mut bars = score.into_measures();
    if bars.len() != 1 {
        return Err(format!("{name} must be a single measure"));
    }
    if !bars[0].stickings().is_empty() {
        // The metronome writes no stickings and has no tool to remove one.
        return Err(format!("{name}: a click bar has no stickings (@R, @L, @RL)"));
    }
    Ok(bars.remove(0))
}

/// Whether `score` is a drum kit score: one on the kit's staff, with
/// instruments of the kit or several voices in a measure. Links open them in
/// the app; the click bars and the MCP server's metronome stay on the one
/// line.
pub fn is_kit(score: &Score) -> bool {
    score.staff == StaffKind::Kit
        || score.has_kit_heads()
        || score.measures().iter().any(|m| m.voices().len() > 1)
}

/// Quarter notes per minute for a version 1 tempo of `bpm` beat units of
/// `ts` per minute, kept within the tempo range.
fn quarter_bpm(bpm: u32, ts: TimeSignature) -> u32 {
    let units_per_quarter = (ts.beat_unit as u32 / 4).max(1);
    ((bpm as f64 / units_per_quarter as f64).round() as u32).clamp(MIN_BPM, MAX_BPM)
}

impl LinkContent {
    /// Meter the content starts in.
    fn first_time_signature(&self) -> Option<TimeSignature> {
        match self {
            LinkContent::Score(score) => score.measures().first().map(|m| m.time_signature()),
            LinkContent::Metronome(ts) => Some(*ts),
            LinkContent::Generator { settings, .. } => Some(settings.time_signature),
        }
    }
}

impl SharedLink {
    /// URL that [`parse_query`] reads back as this link, or `None` if the
    /// score cannot be written in the text notation or a click bar is a
    /// drum kit's.
    pub fn to_url(&self, base: &str) -> Option<String> {
        let mut params: Vec<(&str, String)> = vec![("v", LINK_VERSION.to_string())];
        if let Some(bpm) = self.bpm {
            params.push(("bpm", bpm.to_string()));
        }
        match &self.content {
            None => {}
            // A score tab's tempo is its own: its start tempo in bar 1 and
            // its changes, without `bpm`.
            Some(LinkContent::Score(score)) if self.score_tab => {
                let mut score = score.clone();
                if let Some(bpm) = self.bpm {
                    score.set_start_bpm(bpm);
                }
                params.retain(|(k, _)| *k != "bpm");
                params.push(("r", format_score_with_tempo(&score)?));
                if let Some(code) = hidden_rests_code(score.hidden_rests) {
                    params.push(("hiderests", code.into()));
                }
                if let Some(marks) = marks_value(&score) {
                    params.push(("marks", marks));
                }
                params.push(("p", "score".into()));
            }
            Some(LinkContent::Score(score)) => {
                params.push(("r", format_score(score)?));
                if let Some(code) = hidden_rests_code(score.hidden_rests) {
                    params.push(("hiderests", code.into()));
                }
                if let Some(marks) = marks_value(score) {
                    params.push(("marks", marks));
                }
            }
            Some(LinkContent::Metronome(ts)) => push_meter(&mut params, *ts),
            Some(LinkContent::Generator { settings, seed }) => {
                if settings.time_signature != TimeSignature::FOUR_FOUR {
                    push_meter(&mut params, settings.time_signature);
                }
                params.push(("sub", subdivision_code(settings.subdivision).to_string()));
                params.push(("lvl", settings.complexity.to_string()));
                params.push(("bars", settings.bars.to_string()));
                if settings.space > 0.0 {
                    params.push(("space", settings.space.to_string()));
                }
                if let Some(seed) = seed {
                    params.push(("seed", seed.to_string()));
                }
            }
        }
        if let Some(swing) = self.swing {
            params.push(("swing", swing.percent.to_string()));
            if swing.unit == SwingUnit::Sixteenths {
                params.push(("su", "16".into()));
            }
        }
        // A bar of the subdivision picker by its name, any other written out.
        if let Some(bar) = &self.click {
            match subdivision_of(bar) {
                Some(option) => params.push(("subdivision", option.code)),
                None => params.push(("click", format_bar(bar)?)),
            }
        }
        if let Some(bar) = &self.counter {
            match self.poly.filter(|&r| is_ratio_bar(bar, r)) {
                Some(ratio) => params.push(("poly", ratio.to_string())),
                None => params.push(("counter", format_bar(bar)?)),
            }
        }
        if let Some(progression) = &self.chords {
            params.push(("chords", progression.to_string()));
        }
        // A strum is read only with its chords, so it is written only with them.
        if let (Some(_), ChordStyle::Strum { pattern, spread_ms }) =
            (&self.chords, &self.chord_style)
        {
            params.push(("strum", pattern.to_string()));
            if *spread_ms != DEFAULT_STRUM_SPREAD_MS {
                params.push(("strumms", spread_ms.to_string()));
            }
        }
        // The version alone opens nothing.
        if params.len() == 1 {
            return Some(base.to_string());
        }
        let query: Vec<String> = params
            .iter()
            .map(|(k, v)| match *k {
                // Encoded item by item: its `,` and `:` are separators.
                "marks" => format!("{k}={v}"),
                // A bar line stays readable in the chord progression.
                "chords" => format!("{k}={}", percent_encode(v, b"|")),
                _ => format!("{k}={}", percent_encode(v, b"")),
            })
            .collect();
        Some(format!("{base}?{}", query.join("&")))
    }
}

/// What `link` opens, in the terms the user sees: the meter with its
/// grouping and where its groups start, the tempo, the click bar (by its
/// name if the subdivision picker offers it, else where its clicks fall),
/// the polyrhythm and swing. E.g. "7/8 grouped 2+3+2 (groups start on
/// eighths 1, 3, 6) at 120 BPM (quarter notes), subdivision sixteenths
/// (subdivision=s): click bar …, strong on 1, medium on each beat group's
/// start, soft between".
pub fn describe(link: &SharedLink) -> String {
    let bpm = match &link.content {
        Some(LinkContent::Score(score)) => link.bpm.unwrap_or(score.start_bpm()),
        _ => link.bpm.unwrap_or(DEFAULT_BPM),
    };
    // Without a meter the app keeps the one it has: only tempo and swing.
    let Some(ts) = link.content.as_ref().and_then(LinkContent::first_time_signature) else {
        let mut text = format!("the meter left as it is, at {bpm} BPM (quarter notes)");
        if let Some(swing) = link.swing.filter(|s| !s.is_straight()) {
            let _ = write!(text, ", swing {}% {}", swing.percent, swing.unit.label());
        }
        return text;
    };
    let mut text = match &link.content {
        Some(LinkContent::Score(score)) => {
            format!("a rhythm of {} bar(s) starting in ", score.len())
        }
        Some(LinkContent::Generator { .. }) => "a generated rhythm in ".to_owned(),
        _ => String::new(),
    };
    let unit = unit_name(ts.beat_unit);
    let _ = write!(text, "{}/{}", ts.beats, ts.beat_unit);
    if ts.shows_grouping() {
        let starts: Vec<String> = ts
            .groups()
            .iter()
            .scan(1, |at, g| {
                let start = *at;
                *at += u32::from(*g);
                Some(start.to_string())
            })
            .collect();
        let _ = write!(
            text,
            " grouped {} (groups start on {unit} {})",
            ts.groups_label(),
            starts.join(", ")
        );
    }
    let _ = write!(text, " at {bpm} BPM (quarter notes)");
    if let Some(LinkContent::Score(score)) = &link.content
        && score.has_tempo_changes()
    {
        let changes: Vec<String> = (0..score.len())
            .filter_map(|idx| score.tempo_change(idx).map(|t| format!("bar {}: ♩={t}", idx + 1)))
            .collect();
        let _ = write!(text, ", tempo changes at {}", changes.join(", "));
    }
    let click = link.click.clone().unwrap_or_else(|| meter_click_bar(ts));
    let notation = format_bar(&click).unwrap_or_default();
    // The picker's bars by name and rule, any other with where its clicks
    // fall, and what the picker would have offered instead.
    match subdivision_of(&click) {
        Some(option) if option.code == "none" => {
            let _ = write!(
                text,
                ", no subdivision (subdivision=none): click bar {notation}, one click per beat group, the first strong"
            );
        }
        Some(option) => {
            let _ = write!(
                text,
                ", subdivision {} (subdivision={}): click bar {notation}, strong on 1, medium on each beat group's start, soft between",
                option.name.to_lowercase(),
                option.code
            );
        }
        None => {
            let _ = write!(text, ", a click bar of its own {notation}");
            let levels = click_levels(&click, unit);
            if !levels.is_empty() {
                let _ = write!(text, " ({levels})");
            }
            let codes: Vec<String> = subdivisions(ts).iter().map(|o| o.code.clone()).collect();
            let _ = write!(text, "; the subdivision picker offers {}", codes.join(", "));
        }
    }
    if let Some(bar) = &link.counter {
        let clicks = format_bar(bar).unwrap_or_default();
        match link.poly.or_else(|| ratio_of(bar)) {
            Some(ratio) if is_ratio_bar(bar, ratio) => {
                let _ = write!(text, ", polyrhythm {ratio}");
            }
            Some(ratio) => {
                let _ = write!(text, ", polyrhythm {ratio} with edited clicks {clicks}");
            }
            None => {
                let _ = write!(text, ", a counter rhythm of its own: {clicks}");
            }
        }
    }
    if let Some(swing) = link.swing.filter(|s| !s.is_straight()) {
        let _ = write!(text, ", swing {}% {}", swing.percent, swing.unit.label());
    }
    text
}

/// Where the strong (accented), medium (plain) and soft (ghost) clicks of
/// `click` fall, counted in `unit`; rests are silent. E.g. "strong on
/// eighths 1; soft on 6".
fn click_levels(click: &Measure, unit: &str) -> String {
    let ts = click.time_signature();
    let per_unit = DEFAULT_GRID.ticks_per_beat(&ts).max(1);
    let onsets = DEFAULT_GRID.compute_onset_ticks(click.first_voice().beats());
    let mut levels = Vec::new();
    let named = [
        (ClickLevel::Strong, "strong"),
        (ClickLevel::Medium, "medium"),
        (ClickLevel::Soft, "soft"),
    ];
    for (level, name) in named {
        let at: Vec<String> = click
            .first_voice()
            .beats()
            .iter()
            .zip(&onsets)
            .filter(|(b, _)| ClickLevel::of(b) == level)
            .map(|(_, &tick)| {
                let at = f64::from(tick) / f64::from(per_unit) + 1.0;
                if at.fract() == 0.0 { format!("{at}") } else { format!("{at:.2}") }
            })
            .collect();
        if !at.is_empty() {
            // The unit once, with the first level named.
            let unit = if levels.is_empty() { format!("{unit} ") } else { String::new() };
            levels.push(format!("{name} on {unit}{}", at.join(", ")));
        }
    }
    levels.join("; ")
}

/// "quarters", "eighths", "sixteenths": what a meter's beats count.
fn unit_name(beat_unit: u8) -> &'static str {
    match beat_unit {
        4 => "quarters",
        8 => "eighths",
        16 => "sixteenths",
        _ => "beats",
    }
}

/// `bar` in the text notation without its time signature, as `click` and
/// `counter` write it (`>q r:q. (q)`); `None` if a beat has no code or the
/// bar is a drum kit's, which they refuse.
pub fn format_bar(bar: &Measure) -> Option<String> {
    let score = Score::single(bar.clone());
    if is_kit(&score) {
        return None;
    }
    let text = format_score(&score)?;
    let ts = bar.time_signature().to_string();
    Some(text.strip_prefix(&ts)?.trim_start().to_string())
}

fn parse_in_range<T>(name: &str, value: &str, min: T, max: T) -> Result<T, String>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display,
{
    match value.parse::<T>() {
        Ok(v) if v >= min && v <= max => Ok(v),
        _ => Err(format!("{name} must be a number from {min} to {max}, got '{value}'")),
    }
}

fn subdivision_code(subdivision: Subdivision) -> &'static str {
    match subdivision {
        Subdivision::Eighths => "8",
        Subdivision::Sixteenths => "16",
        Subdivision::Triplets => "3",
        Subdivision::Mixed => "mix",
    }
}

fn parse_subdivision(value: &str) -> Result<Subdivision, String> {
    match value {
        "8" => Ok(Subdivision::Eighths),
        "16" => Ok(Subdivision::Sixteenths),
        "3" => Ok(Subdivision::Triplets),
        "mix" => Ok(Subdivision::Mixed),
        _ => Err(format!("sub must be 8, 16, 3 or mix, got '{value}'")),
    }
}

fn parse_swing_unit(value: &str) -> Result<SwingUnit, String> {
    match value {
        "8" => Ok(SwingUnit::Eighths),
        "16" => Ok(SwingUnit::Sixteenths),
        _ => Err(format!("su must be 8 or 16, got '{value}'")),
    }
}

fn parse_space(value: &str) -> Result<f32, String> {
    match value.parse::<f32>() {
        Ok(v) if (0.0..=1.0).contains(&v) => Ok(v),
        _ => Err(format!("space must be a number from 0 to 1, got '{value}'")),
    }
}

/// Decode `application/x-www-form-urlencoded` text (`+` is a space).
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                // Exactly two hex digits; anything else (`%+4`, `%4`) stays as it is.
                match (bytes.get(i + 1), bytes.get(i + 2)) {
                    (Some(&hi), Some(&lo)) if hi.is_ascii_hexdigit() && lo.is_ascii_hexdigit() => {
                        out.push(hex_value(hi) << 4 | hex_value(lo));
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The value of an ASCII hex digit.
fn hex_value(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        b'a'..=b'f' => digit - b'a' + 10,
        _ => digit - b'A' + 10,
    }
}

/// Encode a query value; keeps the notation's `/`, `:`, `.` and `@` (a
/// sticking) readable and writes spaces as `+`.
/// `keep` lists further bytes written as they are (`|` in `chords`).
fn percent_encode(value: &str, keep: &[u8]) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'/'
            | b':'
            | b'@' => out.push(b as char),
            b' ' => out.push('+'),
            _ if keep.contains(&b) => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use grooph_measure::Beat;
    use grooph_measure::BeatKind::{Note, Rest};
    use grooph_measure::duration::{COMMON_DURATIONS, Duration, NoteValue, TupletSpec};
    use grooph_measure::duration::{e, q};
    use grooph_measure::generator::Rng;

    fn parse(query: &str) -> SharedLink {
        parse_query(query).unwrap().unwrap()
    }

    #[test]
    fn a_rhythm_link_carries_the_rests_its_score_hides() {
        let text = "4/4 H:e H:e S-H:e H:e H:e H:e S-H:e H:e ; K:q r:q K:q r:q";
        for hidden in HiddenRests::ALL {
            let query = hidden_rests_code(hidden).map(|code| format!("hiderests={code}"));
            let mut score = parse_score(text).unwrap();
            score.hidden_rests = hidden;
            let link =
                SharedLink { content: Some(LinkContent::Score(score)), ..Default::default() };
            let url = link.to_url("/").unwrap();
            assert_eq!(url.contains("hiderests"), query.is_some(), "{url}");
            if let Some(query) = &query {
                assert!(url.ends_with(query.as_str()), "{url}");
            }
            let Some(LinkContent::Score(back)) = parse(url.strip_prefix("/?").unwrap()).content
            else {
                panic!("{url}")
            };
            assert_eq!(back.hidden_rests, hidden, "{url}");
        }
        assert!(parse_query("r=q+q+q+q&hiderests=upper").unwrap_err().contains("lower or both"));
        assert!(parse_query("ts=4/4&hiderests=lower").unwrap_err().contains("needs a rhythm"));
    }

    #[test]
    fn a_rhythm_link_says_it_was_shared_from_the_score_tab() {
        for text in ["4/4 q q e e q", "kit 4/4 H:q S-H:q H:q S-H:q ; K:h K:h"] {
            let score = parse_score(text).unwrap();
            for score_tab in [false, true] {
                let link = SharedLink {
                    content: Some(LinkContent::Score(score.clone())),
                    score_tab,
                    ..Default::default()
                };
                let url = link.to_url("/").unwrap();
                assert_eq!(url.ends_with("&p=score"), score_tab, "{url}");
                let back = parse(url.strip_prefix("/?").unwrap());
                assert_eq!(back.score_tab, score_tab, "{url}");
                assert!(matches!(back.content, Some(LinkContent::Score(s)) if s == score));
            }
        }
        // Links without it, such as every link from before, are no score tab's.
        assert!(!parse("v=2&r=q+q+q+q").score_tab);
        assert!(parse_query("r=q+q+q+q&p=practice").unwrap_err().contains("p must be score"));
        assert!(parse_query("ts=4/4&p=score").unwrap_err().contains("needs a rhythm"));
        assert!(parse_query("sub=8&p=score").unwrap_err().contains("needs a rhythm"));
    }

    #[test]
    fn a_rhythm_link_carries_its_stickings() {
        for text in
            ["4/4 S-H:e@R H:e@L S-H:e@RL H:e r:h ; K:q r:q K:q r:q", "4/4 q@R q@L (q)@RL >q"]
        {
            let score = parse_score(text).unwrap();
            let link =
                SharedLink { content: Some(LinkContent::Score(score)), ..Default::default() };
            let url = link.to_url("/").unwrap();
            assert!(url.contains("@R+") && !url.contains("%40"), "{url}");
            let Some(LinkContent::Score(back)) = parse(url.strip_prefix("/?").unwrap()).content
            else {
                panic!("{url}")
            };
            assert_eq!(format_score(&back).unwrap(), text);
        }
        // Written out, too.
        let Some(LinkContent::Score(back)) = parse("r=4/4+q%40R+q%40L+h").content else { panic!() };
        assert_eq!(format_score(&back).unwrap(), "4/4 q@R q@L h");
        // The metronome's bars have none.
        for query in ["ts=4/4&click=q@R+q+q+q", "ts=4/4&counter=t2@L+t2+t2"] {
            assert!(parse_query(query).unwrap_err().contains("no stickings"), "{query}");
        }
    }

    #[test]
    fn a_rhythm_link_carries_a_drum_kit_score() {
        // The rock groove of #253: hands above, the kick below.
        let text = "4/4 H:e S-H:e H:e H:e H:e S-H:e Ho:e Hc:e ; K:q r:q K:q r:q";
        let score = parse_score(text).unwrap();
        let link = SharedLink {
            bpm: Some(96),
            content: Some(LinkContent::Score(score)),
            ..Default::default()
        };
        let url = link.to_url("/").unwrap();
        let back = parse(url.strip_prefix("/?").unwrap());
        let Some(LinkContent::Score(back)) = back.content else { panic!("{url}") };
        assert_eq!(back.staff, StaffKind::Kit);
        assert_eq!(format_score(&back).unwrap(), text);
        assert!(is_kit(&back));
        // An empty bar of the kit stays on the kit's staff.
        let empty = parse("r=kit+4/4+r:h+r:h");
        let Some(LinkContent::Score(empty)) = empty.content else { panic!() };
        assert_eq!(empty.staff, StaffKind::Kit);
        let link = SharedLink { content: Some(LinkContent::Score(empty)), ..Default::default() };
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&r=kit+4/4+r:h+r:h");
        // The notation of the one line reads as before.
        let Some(LinkContent::Score(line)) = parse("r=%3Eq+(e)+e+r:q+q").content else { panic!() };
        assert!(!is_kit(&line));
    }

    #[test]
    fn click_bars_stay_on_the_one_line() {
        for query in [
            "ts=4/4&click=K:q+q+q+q",
            "ts=4/4&click=q+q+q+q+%3B+h+h",
            "ts=4/4&counter=q+q+q+q+%3B+h+h",
            "r=K:h+S:h&click=K:q+q+q+q",
        ] {
            let err = parse_query(query).unwrap_err();
            assert!(err.contains("drum kit notation"), "{query}: {err}");
        }
        // Nor does a link write one: `to_url` stays the inverse of `parse_query`.
        let kit = parse_score("4/4 K-H:e H:e S-H:e H:e h ; K:h K:h").unwrap();
        assert_eq!(format_bar(&kit.measures()[0]), None);
        let one_voice = parse_score("4/4 S:q q q q").unwrap();
        assert_eq!(format_bar(&one_voice.measures()[0]), None);
        let metronome = SharedLink {
            content: Some(LinkContent::Metronome(TimeSignature::FOUR_FOUR)),
            click: Some(kit.measures()[0].clone()),
            ..Default::default()
        };
        assert_eq!(metronome.to_url("/"), None);
    }

    #[test]
    fn query_without_link_parameters_is_ignored() {
        assert!(parse_query("").unwrap().is_none());
        assert!(parse_query("?utm_source=x").unwrap().is_none());
    }

    #[test]
    fn embed_parameters_leave_the_link_alone() {
        // The MCP App view adds `embed` and `theme` to the tool's link.
        assert!(parse_query("?embed=mcp&theme=dark").unwrap().is_none());
        let link = parse("?v=2&bpm=140&ts=7/8&embed=mcp&theme=light");
        assert_eq!(link.bpm, Some(140));
        assert!(
            matches!(link.content, Some(LinkContent::Metronome(ts)) if ts == TimeSignature::new(7, 8))
        );
    }

    #[test]
    fn rhythm_link_with_tempo() {
        let link = parse("?bpm=90&r=q+e+e+r:q+%3Eq&utm_source=chat");
        assert_eq!(link.bpm, Some(90));
        let Some(LinkContent::Score(score)) = link.content else { panic!("expected a score") };
        let beats = score.measures()[0].first_voice().beats();
        assert_eq!(beats[0], Beat::note(q()));
        assert_eq!(beats[1], Beat::note(e()));
        assert!(beats[4].accented());
    }

    #[test]
    fn literal_bar_lines_and_ts_parameter() {
        let link = parse("ts=3/4&r=q q q | q r:q q");
        let Some(LinkContent::Score(score)) = link.content else { panic!("expected a score") };
        assert_eq!(score.len(), 2);
        assert_eq!(score.measures()[1].time_signature(), TimeSignature::THREE_FOUR);
    }

    #[test]
    fn time_signature_in_rhythm_overrides_ts() {
        let link = parse("ts=3/4&r=4/4+q+q+q+q");
        let Some(LinkContent::Score(score)) = link.content else { panic!("expected a score") };
        assert_eq!(score.measures()[0].time_signature(), TimeSignature::FOUR_FOUR);
    }

    #[test]
    fn generator_link() {
        let link = parse("bpm=80&ts=3/4&sub=16&lvl=3&bars=4&space=0.25&seed=1234");
        let Some(LinkContent::Generator { settings, seed }) = link.content else {
            panic!("expected generator settings")
        };
        assert_eq!(settings.subdivision, Subdivision::Sixteenths);
        assert_eq!(settings.complexity, 3);
        assert_eq!(settings.bars, 4);
        assert_eq!(settings.space, 0.25);
        assert_eq!(settings.time_signature, TimeSignature::THREE_FOUR);
        assert!(!settings.custom_figures_enabled);
        assert_eq!(seed, Some(1234));
    }

    #[test]
    fn generator_defaults_and_random_seed() {
        let link = parse("sub=mix");
        let Some(LinkContent::Generator { settings, seed }) = link.content else {
            panic!("expected generator settings")
        };
        assert_eq!(settings.subdivision, Subdivision::Mixed);
        assert_eq!(settings.complexity, GeneratorSettings::default().complexity);
        assert_eq!(seed, None);
    }

    #[test]
    fn metronome_link() {
        let link = parse("bpm=140&ts=7/8");
        assert!(matches!(link.content, Some(LinkContent::Metronome(TimeSignature::SEVEN_EIGHT))));
    }

    #[test]
    fn swing_link() {
        let link = parse("bpm=120&ts=4/4&swing=66");
        assert_eq!(link.swing, Some(Swing { unit: SwingUnit::Eighths, percent: 66 }));
        let link = parse("swing=60&su=16");
        assert_eq!(link.swing, Some(Swing { unit: SwingUnit::Sixteenths, percent: 60 }));
        assert!(link.content.is_none());
        assert!(parse_query("swing=80").unwrap_err().contains("swing"));
        assert!(parse_query("su=16").unwrap_err().contains("su needs"));
        assert!(parse_query("swing=60&su=4").unwrap_err().contains("su must"));
    }

    #[test]
    fn to_url_round_trips() {
        let generator = SharedLink {
            bpm: Some(80),
            swing: Some(Swing { unit: SwingUnit::Sixteenths, percent: 58 }),
            content: Some(LinkContent::Generator {
                settings: GeneratorSettings {
                    subdivision: Subdivision::Triplets,
                    complexity: 4,
                    bars: 2,
                    time_signature: TimeSignature::THREE_FOUR,
                    space: 0.25,
                    ..GeneratorSettings::default()
                },
                seed: Some(7),
            }),
            click: None,
            counter: None,
            poly: None,
            score_tab: false,
            chords: None,
            chord_style: ChordStyle::Block,
        };
        let url = generator.to_url("https://grooph.app/").unwrap();
        assert_eq!(
            url,
            "https://grooph.app/?v=2&bpm=80&ts=3/4&sub=3&lvl=4&bars=2&space=0.25&seed=7&swing=58&su=16"
        );
        let back = parse(url.split_once('?').unwrap().1);
        assert_eq!(back.bpm, generator.bpm);
        assert_eq!(back.swing, generator.swing);
        let (
            Some(LinkContent::Generator { settings: a, seed: sa }),
            Some(LinkContent::Generator { settings: b, seed: sb }),
        ) = (&back.content, &generator.content)
        else {
            panic!("expected generator settings")
        };
        assert_eq!((a, sa), (b, sb));

        let metronome = SharedLink {
            bpm: Some(140),
            content: Some(LinkContent::Metronome(TimeSignature::SEVEN_EIGHT)),
            ..SharedLink::default()
        };
        assert_eq!(metronome.to_url("/").unwrap(), "/?v=2&bpm=140&ts=7/8");
        let grouped = TimeSignature::SEVEN_EIGHT.with_grouping(2);
        let metronome =
            SharedLink { content: Some(LinkContent::Metronome(grouped)), ..SharedLink::default() };
        let url = metronome.to_url("/").unwrap();
        assert_eq!(url, "/?v=2&ts=7/8&groups=3%2B2%2B2");
        assert!(
            matches!(parse(&url[2..]).content, Some(LinkContent::Metronome(ts)) if ts == grouped)
        );
        assert_eq!(SharedLink::default().to_url("/").unwrap(), "/");
    }

    #[test]
    fn click_link() {
        let link = parse("v=2&bpm=70&ts=7/8&click=>q+r:q.+(q)");
        let bar = link.click.as_ref().unwrap();
        assert_eq!(bar.time_signature(), TimeSignature::SEVEN_EIGHT);
        assert!(bar.first_voice().beats()[0].accented() && bar.first_voice().beats()[2].soft());
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&bpm=70&ts=7/8&click=%3Eq+r:q.+%28q%29");
        // The pattern belongs to the first measure of a rhythm.
        let link = parse("r=6/8+q.+q.+|+3/4+q+q+q&click=q.+>q.");
        assert_eq!(link.click.unwrap().time_signature(), TimeSignature::SIX_EIGHT);
        assert!(parse_query("ts=7/8&click=q+q").unwrap_err().contains("click"));
        assert!(parse_query("ts=7/8&click=q+q.+q+|+q+q.+q").unwrap_err().contains("single"));
        assert!(parse_query("bpm=90&click=q+q+q+q").unwrap_err().contains("needs a rhythm"));
    }

    #[test]
    fn subdivisions_are_the_pickers_bars_by_name() {
        // 7/8 3+2+2 in sixteenths, as the subdivision picker builds it.
        let link = parse("v=2&ts=7/8&groups=3%2B2%2B2&subdivision=s");
        assert_eq!(
            format_bar(link.click.as_ref().unwrap()).unwrap(),
            ">s (s) (s) (s) (s) (s) s (s) (s) (s) s (s) (s) (s)"
        );
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&ts=7/8&groups=3%2B2%2B2&subdivision=s");
        // The same bar written out is written by its name.
        let written = parse(
            "v=2&ts=7/8&groups=3%2B2%2B2&click=%3Es+(s)+(s)+(s)+(s)+(s)+s+(s)+(s)+(s)+s+(s)+(s)+(s)",
        );
        assert_eq!(written.to_url("/").unwrap(), "/?v=2&ts=7/8&groups=3%2B2%2B2&subdivision=s");
        let none = parse("v=2&ts=7/8&subdivision=none");
        assert_eq!(format_bar(none.click.as_ref().unwrap()).unwrap(), ">q q. q");
        assert_eq!(
            parse_query("ts=4/4&subdivision=qt8").unwrap_err(),
            "subdivision qt8 does not fit 4/4: it takes none, e, t8, s, qt16, st16, spt16, th, 9:8th"
        );
        assert!(
            parse_query("ts=4/4&subdivision=s&click=q+q+q+q").unwrap_err().contains("not both")
        );
        assert!(parse_query("subdivision=s").unwrap_err().contains("needs a rhythm"));
        // With a rhythm, the subdivision is that of its first meter.
        let rhythm = parse("v=2&r=7/16+q+e.+|+4/4+q+q+q+q&subdivision=th");
        let bar = rhythm.click.as_ref().unwrap();
        assert_eq!(bar.time_signature().to_string(), "7/16");
        assert_eq!(subdivision_of(bar).unwrap().code, "th");
        assert_eq!(
            parse_query("v=2&r=7/16+q+e.&subdivision=e").unwrap_err(),
            "subdivision e does not fit 7/16: it takes none, s, th, t32"
        );
    }

    #[test]
    fn counter_link() {
        let link = parse("v=2&bpm=90&ts=4/4&click=>q+r:q+q+q&counter=t4+r:t4+(t4)+r:t4+(t4)+r:t4");
        let bar = link.counter.as_ref().unwrap();
        assert_eq!(bar.time_signature(), TimeSignature::FOUR_FOUR);
        assert_eq!(bar.first_voice().beats().len(), 6);
        assert!(bar.first_voice().beats()[2].soft());
        assert_eq!(
            link.to_url("/").unwrap(),
            "/?v=2&bpm=90&ts=4/4&click=%3Eq+r:q+q+q&counter=t4+r:t4+%28t4%29+r:t4+%28t4%29+r:t4"
        );
        assert!(parse_query("ts=4/4&counter=t4+t4").unwrap_err().contains("counter"));
        assert!(parse_query("ts=2/4&counter=q+q+|+q+q").unwrap_err().contains("single"));
        // Only the metronome plays a counter rhythm.
        assert!(parse_query("r=q+q+q+q&counter=q+q+q+q").unwrap_err().contains("without a rhythm"));
        assert!(parse_query("bpm=90&counter=q+q+q+q").unwrap_err().contains("needs a time"));
    }

    #[test]
    fn poly_link_builds_the_counter_bar_of_its_ratio() {
        let link = parse("v=2&bpm=90&ts=4/4&poly=3:2");
        assert_eq!(link.poly, Some(Ratio { n: 3, span: 2 }));
        assert_eq!(format_bar(link.counter.as_ref().unwrap()).unwrap(), "t4 t4 t4 t4 t4 t4");
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&bpm=90&ts=4/4&poly=3:2");
        // A ratio with a common factor keeps its name.
        assert_eq!(parse("ts=4/4&poly=4:2").to_url("/").unwrap(), "/?v=2&ts=4/4&poly=4:2");
        let link = parse("ts=5/8&poly=7:5");
        assert_eq!(link.counter.unwrap().first_voice().beats().len(), 7);
        let err = parse_query("ts=4/4&poly=7:5").unwrap_err();
        assert!(err.contains("does not fit 4/4") && err.contains("3:2"), "{err}");
        assert!(err.contains("m one of 1, 2, 4"), "{err}");
        // Only ratios whose span the error names open, and its examples do.
        for span in 1..=4 {
            for n in 2..=16 {
                let query = format!("ts=4/4&poly={n}:{span}");
                assert!(parse_query(&query).is_err() || span != 3, "{query}");
            }
        }
        for example in ["3:4", "5:4", "7:4", "3:2"] {
            assert!(parse_query(&format!("ts=4/4&poly={example}")).is_ok(), "{example}");
        }
        assert!(parse_query("ts=4/4&poly=three").unwrap_err().contains("poly"));
        assert!(parse_query("ts=4/4&poly=3:2&counter=t2+t2+t2").unwrap_err().contains("either"));
        assert!(parse_query("r=q+q+q+q&poly=3:2").unwrap_err().contains("without a rhythm"));
    }

    /// The MCP tool builds its links in JavaScript (`mcp/link.js`); its test
    /// cases must read back and be written again as they are.
    #[test]
    fn links_of_the_mcp_tool_are_the_apps_own() {
        let cases = include_str!("../../../mcp/link-cases.json");
        let queries: Vec<&str> = cases
            .split("\"query\": \"")
            .skip(1)
            .map(|rest| &rest[..rest.find('"').unwrap()])
            .collect();
        assert!(queries.len() >= 5);
        for query in queries {
            let link = parse_query_current(query).unwrap().unwrap();
            assert_eq!(link.to_url("").unwrap(), format!("?{query}"));
        }
    }

    #[test]
    fn edited_poly_clicks_are_written_out() {
        let mut link = parse("ts=4/4&poly=3:2");
        link.counter
            .as_mut()
            .unwrap()
            .first_voice_mut()
            .toggle_soft(1, grooph_measure::Instrument::Rhythm);
        assert!(link.to_url("/").unwrap().contains("&counter=t4+%28t4%29+t4"));
    }

    #[test]
    fn written_out_polyrhythms_are_the_ratios_bars() {
        // The counter values llms.txt used to list open the same as `poly`.
        for (ts, counter, ratio) in [
            ("4/4", "t4+t4+t4+t4+t4+t4", "3:2"),
            ("4/4", "t2+t2+t2", "3:4"),
            ("4/4", "qt4+qt4+qt4+qt4+qt4", "5:4"),
            ("4/4", "spt4+spt4+spt4+spt4+spt4+spt4+spt4", "7:4"),
            ("4/4", "e+e+e+e+e+e+e+e", "2:1"),
            ("2/4", "t4+t4+t4", "3:2"),
            ("3/4", "q.+q.", "2:3"),
            ("3/4", "e.+e.+e.+e.", "4:3"),
            ("6/8", "e.+e.+e.+e.", "2:3"),
            ("6/8", "s.+s.+s.+s.+s.+s.+s.+s.", "4:3"),
            ("5/8", "7:5e+7:5e+7:5e+7:5e+7:5e+7:5e+7:5e", "7:5"),
        ] {
            let written = parse(&format!("ts={ts}&counter={counter}")).counter.unwrap();
            let poly = parse(&format!("ts={ts}&poly={ratio}")).counter.unwrap();
            // `==` compares the beats with their tuplet groups.
            assert!(written == poly, "{ratio} in {ts}: {written:?} vs {poly:?}");
        }
    }

    #[test]
    fn counter_link_with_a_tuplet_of_any_ratio() {
        let link = parse("v=2&bpm=90&ts=5/8&counter=7:5e+7:5e+7:5e+7:5e+7:5e+7:5e+7:5e");
        let bar = link.counter.as_ref().unwrap();
        assert_eq!(bar.first_voice().beats().len(), 7);
        assert_eq!(
            link.to_url("/").unwrap(),
            "/?v=2&bpm=90&ts=5/8&counter=7:5e+7:5e+7:5e+7:5e+7:5e+7:5e+7:5e"
        );
    }

    #[test]
    fn version_1_tempo_counts_the_beat_unit() {
        // Without `v`, bpm counted eighths in x/8 and sixteenths in x/16.
        for (query, bpm) in [
            ("bpm=140&ts=7/8", 70),
            ("bpm=120&ts=11/16&sub=16", 30),
            ("bpm=90&r=6/8+e+e+e+e+e+e", 45),
            ("bpm=90&ts=3/4", 90),
            // The tempo stays within range.
            ("bpm=60&ts=5/16", MIN_BPM),
        ] {
            assert_eq!(parse(query).bpm, Some(bpm), "{query}");
        }
        // Without content there is no meter to convert by.
        assert_eq!(parse("bpm=140").bpm, Some(140));
    }

    #[test]
    fn version_2_tempo_counts_quarters() {
        assert_eq!(parse("v=2&bpm=70&ts=7/8").bpm, Some(70));
        assert_eq!(parse_query_current("bpm=70&ts=7/8").unwrap().unwrap().bpm, Some(70));
        // An explicit v=1 is converted even where v=2 is the default.
        assert_eq!(parse_query_current("v=1&bpm=140&ts=7/8").unwrap().unwrap().bpm, Some(70));
        assert!(parse_query("v=3&bpm=70").unwrap_err().contains("v must"));
    }

    #[test]
    fn written_links_reopen_at_the_same_tempo() {
        let link = SharedLink {
            bpm: Some(70),
            content: Some(LinkContent::Metronome(TimeSignature::SEVEN_EIGHT)),
            ..SharedLink::default()
        };
        let url = link.to_url("/").unwrap();
        assert_eq!(parse(&url[2..]).bpm, Some(70));
    }

    #[test]
    fn tempo_only_link() {
        let link = parse("bpm=60");
        assert_eq!(link.bpm, Some(60));
        assert!(link.content.is_none());
    }

    #[test]
    fn generator_link_accepts_x8_and_x16_meters() {
        for (query, meter) in [
            ("ts=7/8&sub=16&seed=3", "7/8"),
            ("ts=11/16&sub=16", "11/16"),
            ("ts=7/8&groups=2%2B2%2B3&sub=8", "2+2+3/8"),
            ("ts=7/8&groups=2+2+3&sub=8", "2+2+3/8"),
        ] {
            let link = parse_query(query).unwrap().unwrap();
            let Some(LinkContent::Generator { settings, .. }) = link.content else {
                panic!("expected generator content");
            };
            assert_eq!(settings.time_signature.to_string(), meter);
        }
    }

    #[test]
    fn invalid_parameters_are_reported() {
        assert!(parse_query("bpm=500").unwrap_err().contains("bpm"));
        assert!(parse_query("lvl=9").unwrap_err().contains("lvl"));
        assert!(parse_query("sub=4").unwrap_err().contains("sub"));
        assert!(parse_query("r=q+q+q").unwrap_err().contains("too short"));
        assert!(parse_query("r=q+q+q+q&seed=1").unwrap_err().contains("not both"));
    }

    #[test]
    fn the_grouping_is_its_own_parameter() {
        // The grouping in front of the meter was the old way; it points to groups.
        let err = parse_query("ts=2%2B2%2B3/8").unwrap_err();
        assert!(err.ends_with("ts=7/8&groups=2+2+3"), "{err}");
        // Typed by hand, the `+` arrives as a space.
        assert!(parse_query("ts=2+2+3/8").unwrap_err().ends_with("ts=7/8&groups=2+2+3"));
        // Numbers too large or not numbers are malformed, not a sum.
        let err = parse_query("ts=4000000000%2B4000000000/8").unwrap_err();
        assert!(err.contains("expected beats/unit"), "{err}");
        assert!(parse_query("ts=2%2Babc/8").unwrap_err().contains("expected beats/unit"));
        assert!(parse_query("groups=3%2B2%2B2").unwrap_err().contains("needs a time signature"));
        let err = parse_query("ts=7/8&groups=3%2B3%2B2").unwrap_err();
        assert_eq!(err, "groups 3+3+2 add up to 8 beats, but 7/8 has 7");
        let err = parse_query("ts=6/8&groups=2%2B2%2B2").unwrap_err();
        assert_eq!(err, "groups 2+2+2 do not fit 6/8, which takes 3+3");
        assert!(parse_query("ts=7/8&groups=three").unwrap_err().contains("expected beat groups"));
        // The usual grouping, written out, is the plain meter.
        let usual = parse("ts=7/8&groups=2%2B3%2B2");
        assert_eq!(usual.to_url("/").unwrap(), "/?v=2&ts=7/8");
        // With a rhythm, groups group the meter that ts gives it.
        let score = parse("ts=7/8&groups=3%2B2%2B2&r=q.+q+q");
        let Some(LinkContent::Score(score)) = score.content else { panic!("expected a score") };
        assert_eq!(score.measures()[0].time_signature().to_string(), "3+2+2/8");
    }

    #[test]
    fn score_link_round_trips() {
        let score = parse_score("3/4 >q t8 t8 r:t8 e e | e. s q r:q").unwrap();
        let link = SharedLink {
            bpm: Some(96),
            swing: None,
            content: Some(LinkContent::Score(score.clone())),
            click: None,
            counter: None,
            poly: None,
            score_tab: false,
            chords: None,
            chord_style: ChordStyle::Block,
        };
        let url = link.to_url("https://grooph.app/").unwrap();
        assert_eq!(url, "https://grooph.app/?v=2&bpm=96&r=3/4+%3Eq+t8+t8+r:t8+e+e+%7C+e.+s+q+r:q");
        let link = parse(url.split_once('?').unwrap().1);
        assert_eq!(link.bpm, Some(96));
        let Some(LinkContent::Score(parsed)) = link.content else { panic!("expected a score") };
        assert_eq!(format_score(&parsed), format_score(&score));
    }

    #[test]
    fn a_link_keeps_a_tuplet_group_whose_first_note_was_changed() {
        use grooph_measure::Instrument::Rhythm;
        use grooph_measure::duration::NoteValue::Quarter;
        // Triplet, then its first note a quarter: a triplet of eighths that
        // starts with a triplet quarter.
        let mut m = Measure::new(TimeSignature::FOUR_FOUR);
        m.first_voice_mut()
            .set_tuplet(0, grooph_measure::editing::TUPLET_TOOLS[0], false, Rhythm)
            .unwrap();
        m.first_voice_mut().modify_beat(0, Quarter, None, Rhythm).unwrap();
        let score = Score::new(vec![m]);
        let link = SharedLink {
            bpm: Some(90),
            content: Some(LinkContent::Score(score.clone())),
            ..SharedLink::default()
        };
        let url = link.to_url("https://grooph.app/").unwrap();
        assert_eq!(url, "https://grooph.app/?v=2&bpm=90&r=4/4+%5Bt4+t8%5D+r:q+r:q+r:q");
        let Some(LinkContent::Score(back)) = parse(url.split_once('?').unwrap().1).content else {
            panic!("{url} opens no score");
        };
        assert!(back.measures() == score.measures());
    }

    #[test]
    fn percent_decoding_handles_utf8_and_bad_escapes() {
        assert_eq!(percent_decode("a%20b+c"), "a b c");
        assert_eq!(percent_decode("%E2%86%92"), "→");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%e2%86%92"), "→");
    }

    #[test]
    fn percent_decoding_takes_only_two_hex_digits() {
        // A sign is not a hex digit: no NUL byte comes out of `%+0`.
        assert_eq!(percent_decode("9%+0"), "9% 0");
        assert_eq!(percent_decode("%-1"), "%-1");
        assert_eq!(percent_decode("%4"), "%4");
        assert_eq!(percent_decode("%4g"), "%4g");
        assert!(parse_query("bpm=9%+0").is_err());
    }

    /// Encode every byte outside the unreserved set as `%XX`, spaces included,
    /// as other tools write query values.
    fn strict_percent_encode(value: &str) -> String {
        value
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    /// A random score of up to four measures in random meters, filled
    /// beat by beat with random notes and rests.
    fn random_score(rng: &mut Rng) -> Score {
        let meters: Vec<TimeSignature> = TimeSignature::BEAT_UNITS
            .into_iter()
            .flat_map(|unit| {
                TimeSignature::beat_range(unit).unwrap().flat_map(move |beats| {
                    let ts = TimeSignature::new(beats, unit);
                    (0..ts.groupings().len()).map(move |g| ts.with_grouping(g as u8))
                })
            })
            .collect();
        let general =
            [(7, 5, NoteValue::Eighth), (5, 7, NoteValue::Eighth), (9, 8, NoteValue::Sixteenth)]
                .map(|(n, m, base)| Duration::Tuplet(TupletSpec { n, m, base }));
        let durations: Vec<Duration> = COMMON_DURATIONS.into_iter().chain(general).collect();
        let measures = (0..1 + rng.below(4))
            .map(|_| {
                let mut m = Measure::new(meters[rng.below(meters.len())]);
                let (mut idx, mut tries) = (0, 0);
                while idx < m.first_voice().beats().len() {
                    let d = durations[rng.below(durations.len())];
                    let kind = if rng.chance(0.3) { Rest } else { Note };
                    // Keep the beat there if a few tries do not fit.
                    if m.first_voice_mut().set_beat(idx, Beat::new(d, kind)).is_err() && tries < 20
                    {
                        tries += 1;
                        continue;
                    }
                    tries = 0;
                    if kind == Note && rng.chance(0.2) {
                        m.first_voice_mut().toggle_accent(idx, grooph_measure::Instrument::Rhythm);
                    } else if kind == Note && rng.chance(0.2) {
                        m.first_voice_mut().toggle_soft(idx, grooph_measure::Instrument::Rhythm);
                    }
                    idx += 1;
                }
                m
            })
            .collect();
        Score::new(measures)
    }

    fn assert_same_score(a: &Score, b: &Score, context: &str) {
        assert!(a.same_beats(b), "{context}: {:?} became {:?}", format_score(a), format_score(b));
        assert_eq!(format_score(a), format_score(b), "{context}");
    }

    fn run_link_round_trips(seed: u64, scores: usize) {
        let mut rng = Rng::new(seed);
        for i in 0..scores {
            let score = &random_score(&mut rng);
            let context = format!("seed {seed}, score {i}");
            let link = SharedLink {
                bpm: Some(90),
                content: Some(LinkContent::Score(score.clone())),
                ..SharedLink::default()
            };
            let url = link.to_url("https://grooph.app/").expect(&context);
            let query = url.split_once('?').unwrap().1;
            let Some(LinkContent::Score(back)) =
                parse_query_current(query).expect(&context).unwrap().content
            else {
                panic!("{context}: {url} opens no score");
            };
            assert_same_score(score, &back, &format!("{context}, {url}"));

            let text = format_score(score).unwrap();
            let query = format!("v=2&r={}", strict_percent_encode(&text));
            let Some(LinkContent::Score(back)) =
                parse_query_current(&query).expect(&context).unwrap().content
            else {
                panic!("{context}: {query} opens no score");
            };
            assert_same_score(score, &back, &format!("{context}, {query}"));
        }
    }

    #[test]
    fn random_score_links_round_trip() {
        run_link_round_trips(0x9E37_79B9_7F4A_7C15, 500);
    }

    #[test]
    #[ignore = "long run; cargo test -p grooph-link -- --ignored"]
    fn random_score_links_round_trip_long() {
        for seed in 1..=20 {
            run_link_round_trips(seed, 2000);
        }
    }

    fn chords(text: &str) -> ChordProgression {
        ChordProgression::parse(text).unwrap()
    }

    #[test]
    fn chords_link_with_a_metronome_round_trips() {
        let link = parse("v=2&bpm=120&ts=4/4&chords=Am|F|C|G");
        assert_eq!(link.chords, Some(chords("Am|F|C|G")));
        assert!(matches!(link.content, Some(LinkContent::Metronome(_))));
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&bpm=120&ts=4/4&chords=Am|F|C|G");
    }

    #[test]
    fn chords_link_with_a_rhythm_round_trips() {
        let link = parse("v=2&bpm=120&r=4/4+q+q+q+q&chords=Am|F");
        assert_eq!(link.chords, Some(chords("Am|F")));
        assert!(matches!(link.content, Some(LinkContent::Score(_))));
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&bpm=120&r=4/4+q+q+q+q&chords=Am|F");
    }

    #[test]
    fn chords_stand_after_the_other_parameters() {
        let link = parse("ts=4/4&swing=58&chords=C&bpm=100");
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&bpm=100&ts=4/4&swing=58&chords=C");
    }

    #[test]
    fn chords_split_bars_on_whitespace_written_as_plus_or_space() {
        let link = parse("v=2&ts=4/4&chords=Am+F|C");
        assert_eq!(link.chords, Some(chords("Am F|C")));
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&ts=4/4&chords=Am+F|C");
        assert_eq!(parse("v=2&ts=4/4&chords=Am%20F%7CC").chords, Some(chords("Am F|C")));
    }

    #[test]
    fn chord_symbols_with_sharps_and_plus_signs_round_trip() {
        let link = parse("v=2&ts=4/4&chords=C%2B|F%23m7b5/C%23");
        assert_eq!(link.chords, Some(chords("C+|F#m7b5/C#")));
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&ts=4/4&chords=C%2B|F%23m7b5/C%23");
    }

    #[test]
    fn the_new_chord_symbols_round_trip_through_the_url() {
        // `#` and `+` are encoded, `/` of a slash chord stays as written.
        let link = parse("v=2&ts=4/4&chords=G7%239%235|Cmaj7%2311/E|C%2B|Dm9%2FA");
        assert_eq!(link.chords, Some(chords("G7#9#5|Cmaj7#11/E|C+|Dm9/A")));
        assert_eq!(
            link.to_url("/").unwrap(),
            "/?v=2&ts=4/4&chords=G7%239%235|Cmaj7%2311/E|C%2B|Dm9/A"
        );
    }

    #[test]
    fn the_aliased_and_altered_symbols_read_as_their_canonical_chords() {
        // `7#9b13` is `7alt`; `7sus` and `Δ7` are the other spellings.
        let link = parse("v=2&ts=4/4&chords=C7%239b13|G7sus|CΔ7");
        assert_eq!(link.chords, Some(chords("C7alt|G7sus4|Cmaj7")));
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&ts=4/4&chords=C7alt|G7sus4|Cmaj7");
    }

    #[test]
    fn a_percent_encoded_bar_line_is_read_too() {
        assert_eq!(parse("ts=4/4&chords=Am%7CF").chords, Some(chords("Am|F")));
    }

    #[test]
    fn chords_alone_open_the_progression_and_keep_the_meter() {
        let link = parse("chords=Am|F");
        assert_eq!(link.chords, Some(chords("Am|F")));
        assert!(link.content.is_none());
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&chords=Am|F");
    }

    #[test]
    fn chords_with_generator_parameters_are_rejected() {
        for query in ["bpm=120&sub=8&chords=Am", "lvl=2&chords=Am", "bars=2&seed=3&chords=Am"] {
            let err = parse_query(query).unwrap_err();
            assert!(err.contains("chords"), "{query}: {err}");
        }
    }

    #[test]
    fn strum_link_round_trips_its_pattern_and_spread() {
        let link = parse("v=2&ts=4/4&chords=Am|F&strum=q@D+e@D+e@U+r:e+e@U+e@D+e@U&strumms=30");
        let ChordStyle::Strum { pattern, spread_ms } = &link.chord_style else {
            panic!("a strum style: {:?}", link.chord_style);
        };
        assert_eq!(pattern, &StrumPattern::parse("q@D e@D e@U r:e e@U e@D e@U").unwrap());
        assert_eq!(*spread_ms, 30);
        let url = link.to_url("/").unwrap();
        assert!(url.contains("&strumms=30"), "{url}");
        assert_eq!(
            parse_query(url.split_once('?').unwrap().1).unwrap().unwrap().chord_style,
            link.chord_style
        );
    }

    #[test]
    fn a_default_spread_is_not_written() {
        let link = parse("v=2&ts=4/4&chords=Am|F&strum=q@D+e@U");
        assert!(matches!(link.chord_style, ChordStyle::Strum { spread_ms: 15, .. }));
        let url = link.to_url("/").unwrap();
        assert!(url.contains("&strum="), "{url}");
        assert!(!url.contains("strumms"), "{url}");
        assert_eq!(
            parse("v=2&ts=4/4&chords=Am|F&strum=q@D+e@U&strumms=15").chord_style,
            link.chord_style
        );
    }

    #[test]
    fn a_link_without_strum_keeps_its_block_chords_byte_for_byte() {
        let link = parse("v=2&ts=4/4&chords=Am|F");
        assert_eq!(link.chord_style, ChordStyle::Block);
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&ts=4/4&chords=Am|F");
    }

    #[test]
    fn strum_needs_chords_and_strumms_needs_strum() {
        assert!(parse_query("ts=4/4&strum=q@D").unwrap_err().contains("chords"));
        assert!(parse_query("v=2&ts=4/4&chords=Am&strumms=30").unwrap_err().contains("strum"));
        assert!(
            parse_query("v=2&ts=4/4&chords=Am&strum=q@D&strumms=101")
                .unwrap_err()
                .contains("strumms")
        );
        assert!(
            parse_query("v=2&ts=4/4&chords=Am&strum=q@D&strumms=-1")
                .unwrap_err()
                .contains("strumms")
        );
    }

    #[test]
    fn an_invalid_strum_pattern_is_reported() {
        let err = parse_query("v=2&ts=4/4&chords=Am&strum=q@R").unwrap_err();
        assert!(err.contains("strum") && err.contains("q@R"), "{err}");
        assert!(parse_query("v=2&ts=4/4&chords=Am&strum=r:q").unwrap_err().contains("strum"));
    }

    #[test]
    fn invalid_chords_are_reported() {
        let err = parse_query("ts=4/4&chords=Am|Fxx").unwrap_err();
        assert!(err.contains("Fxx"), "{err}");
        assert!(parse_query("ts=4/4&chords=Am||F").unwrap_err().contains("bar 2"));
        assert!(parse_query("ts=4/4&chords=%20").unwrap_err().contains("chord"));
    }

    #[test]
    fn links_without_chords_are_unchanged() {
        assert_eq!(parse("v=2&bpm=120&ts=4/4").chords, None);
        assert_eq!(parse("v=2&bpm=120&ts=4/4").to_url("/").unwrap(), "/?v=2&bpm=120&ts=4/4");
        assert_eq!(parse("r=q+q+q+q").chords, None);
        assert!(parse_query("chords=").unwrap_err().contains("chord"));
    }

    // #385: the start tempo and the tempo changes of a score.

    fn opened_score(query: &str) -> (SharedLink, Score) {
        let link = parse_query(query).unwrap().unwrap();
        let Some(LinkContent::Score(score)) = link.content.clone() else {
            panic!("{query} opens no score")
        };
        (link, score)
    }

    #[test]
    fn a_score_tab_link_writes_its_start_tempo_in_bar_one_and_no_bpm() {
        let mut score = parse_score("4/4 q q q q | q q q q").unwrap();
        score.set_start_bpm(96);
        score.set_tempo_change(1, Some(120));
        let link = SharedLink {
            content: Some(LinkContent::Score(score)),
            score_tab: true,
            ..SharedLink::default()
        };
        assert_eq!(
            link.to_url("/").unwrap(),
            "/?v=2&r=4/4+%E2%99%A9%3D96+q+q+q+q+%7C+%E2%99%A9%3D120+q+q+q+q&p=score"
        );
    }

    #[test]
    fn a_score_tab_links_bpm_is_folded_into_its_start_tempo() {
        let score = parse_score("4/4 q q q q").unwrap();
        let link = SharedLink {
            bpm: Some(90),
            content: Some(LinkContent::Score(score)),
            score_tab: true,
            ..SharedLink::default()
        };
        let url = link.to_url("/").unwrap();
        assert_eq!(url, "/?v=2&r=4/4+%E2%99%A9%3D90+q+q+q+q&p=score");
    }

    #[test]
    fn a_practice_link_keeps_its_bpm_and_todays_rhythm() {
        let score = parse_score("4/4 q q q q").unwrap();
        let link = SharedLink {
            bpm: Some(90),
            content: Some(LinkContent::Score(score)),
            ..SharedLink::default()
        };
        assert_eq!(link.to_url("/").unwrap(), "/?v=2&bpm=90&r=4/4+q+q+q+q");
        let (link, score) = opened_score("v=2&bpm=90&r=4/4+q+q+q+q");
        assert_eq!(link.bpm, Some(90));
        assert_eq!(score.start_bpm(), 90);
    }

    #[test]
    fn a_bar_one_tempo_opens_as_the_start_tempo_and_the_links_bpm() {
        let (link, score) = opened_score("v=2&r=4/4+%E2%99%A9%3D96+q+q+q+q+%7C+q=120+h+h&p=score");
        assert_eq!(link.bpm, Some(96));
        assert_eq!(score.start_bpm(), 96);
        assert_eq!(score.tempo_change(0), None);
        assert_eq!(score.tempo_change(1), Some(120));
    }

    #[test]
    fn bpm_wins_over_a_bar_one_tempo() {
        let (link, score) = opened_score("v=2&bpm=80&r=4/4+%E2%99%A9%3D96+q+q+q+q");
        assert_eq!(link.bpm, Some(80));
        assert_eq!(score.start_bpm(), 80);
    }

    #[test]
    fn a_link_with_neither_tempo_opens_at_120_and_says_no_bpm() {
        let (link, score) = opened_score("v=2&r=4/4+q+q+q+q");
        assert_eq!(link.bpm, None);
        assert_eq!(score.start_bpm(), DEFAULT_BPM);
        assert!(!score.has_tempo_changes());
    }

    #[test]
    fn a_version_1_bpm_is_converted_before_it_becomes_the_start_tempo() {
        let (link, score) = opened_score("bpm=140&r=7/8+e+e+e+e+e+e+e");
        assert_eq!(link.bpm, Some(70));
        assert_eq!(score.start_bpm(), 70);
    }

    #[test]
    fn a_bar_one_tempo_counts_quarters_also_in_a_version_1_link() {
        let (link, score) = opened_score("r=7/8+%E2%99%A9%3D96+e+e+e+e+e+e+e");
        assert_eq!(link.bpm, Some(96));
        assert_eq!(score.start_bpm(), 96);
    }

    #[test]
    fn a_tempo_out_of_range_in_a_link_is_an_error_naming_the_bar() {
        let error = parse_query("v=2&r=4/4+q+q+q+q+%7C+%E2%99%A9%3D301+q+q+q+q").unwrap_err();
        assert!(error.contains("measure 2: tempo '♩=301'"), "{error}");
    }

    #[test]
    fn describe_names_the_tempo_changes_and_the_start_tempo() {
        let (link, _) =
            opened_score("v=2&r=4/4+%E2%99%A9%3D96+q+q+q+q+%7C+%E2%99%A9%3D120+h+h&p=score");
        let text = describe(&link);
        assert!(text.contains("at 96 BPM"), "{text}");
        assert!(text.contains("tempo changes at bar 2: ♩=120"), "{text}");
    }

    /// `random_score` with a random start tempo and random changes.
    fn random_tempo_score(rng: &mut Rng) -> Score {
        let mut score = random_score(rng);
        score.set_start_bpm(MIN_BPM + rng.below((MAX_BPM - MIN_BPM + 1) as usize) as u32);
        for idx in 1..score.len() {
            if rng.chance(0.5) {
                score.set_tempo_change(idx, Some(MIN_BPM + rng.below(281) as u32));
            }
        }
        score
    }

    #[test]
    fn law_link_roundtrip_over_random_scores_and_pages() {
        let mut rng = Rng::new(385);
        for i in 0..200 {
            let score_tab = rng.chance(0.5);
            let mut score = random_tempo_score(&mut rng);
            if !score_tab {
                // Practice never holds changes.
                score = Score::new(
                    score.into_measures().into_iter().map(Measure::without_tempo_change).collect(),
                );
            }
            let bpm = MIN_BPM + rng.below(281) as u32;
            let link = SharedLink {
                bpm: (!score_tab).then_some(bpm),
                content: Some(LinkContent::Score(score.clone())),
                score_tab,
                ..SharedLink::default()
            };
            let url = link.to_url("/").unwrap();
            let (back, opened) = opened_score(url.strip_prefix("/?").unwrap());
            let context = format!("score {i}: {url}");
            assert!(opened.measures() == score.measures(), "{context}");
            if score_tab {
                assert_eq!(opened.start_bpm(), score.start_bpm(), "{context}");
                assert_eq!(back.bpm, Some(score.start_bpm()), "{context}");
                assert!(!url.contains("bpm="), "{context}");
            } else {
                assert_eq!(back.bpm, Some(bpm), "{context}");
                assert_eq!(opened.start_bpm(), bpm, "{context}");
            }
        }
    }

    #[test]
    fn law_bpm_param_wins_over_random_tempos_and_versions() {
        let mut rng = Rng::new(0x385);
        for _ in 0..100 {
            let ts = [TimeSignature::FOUR_FOUR, TimeSignature::SEVEN_EIGHT][rng.below(2)];
            let beats = if ts == TimeSignature::FOUR_FOUR { "q+q+q+q" } else { "e+e+e+e+e+e+e" };
            let stated = MIN_BPM + rng.below(281) as u32;
            let bpm = MIN_BPM + rng.below(281) as u32;
            let version = 1 + rng.below(2) as u32;
            let query = format!("v={version}&bpm={bpm}&r={ts}+%E2%99%A9%3D{stated}+{beats}");
            let want = if version == 1 { quarter_bpm(bpm, ts) } else { bpm };
            let (link, score) = opened_score(&query);
            assert_eq!(link.bpm, Some(want), "{query}");
            assert_eq!(score.start_bpm(), want, "{query}");
            assert!(!score.has_tempo_changes(), "{query}");
        }
    }

    // #402: section marks in shared links (`marks=`).

    /// A one-line 4/4 score of `bars` bars of quarters.
    fn quarter_bars(bars: usize) -> Score {
        parse_score(&format!("4/4 {}", vec!["q q q q"; bars].join(" | "))).unwrap()
    }

    /// `quarter_bars(bars)` as the value of `r`.
    fn quarter_bars_query(bars: usize) -> String {
        format!("4/4+{}", vec!["q+q+q+q"; bars].join("+|+"))
    }

    /// `score` with the section marks `marks` (bar index, text).
    fn marked(mut score: Score, marks: &[(usize, &str)]) -> Score {
        for &(bar, text) in marks {
            score.set_section(bar, text).unwrap();
        }
        score
    }

    /// The URL of `score` as shared from the score tab or practice.
    fn score_url(score: &Score, score_tab: bool) -> String {
        let link = SharedLink {
            bpm: (!score_tab).then_some(90),
            content: Some(LinkContent::Score(score.clone())),
            score_tab,
            ..SharedLink::default()
        };
        link.to_url("/").unwrap()
    }

    /// The raw value of `key` in `url`, if it has one.
    fn raw_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
        let query = url.split_once('?')?.1;
        query.split('&').find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
    }

    /// A random mark text: trimmed, not empty, from an alphabet full of the
    /// bytes a query gives meaning to, and non-ASCII.
    fn random_mark_text(rng: &mut Rng) -> String {
        const ALPHABET: [&str; 22] = [
            " ", ",", ":", "&", "%", "+", "=", "|", "?", "#", "/", "@", ";", "a", "Z", "1", "-",
            ".", "ä", "é", "🎵", "♩",
        ];
        let text: String = (0..1 + rng.below(8)).map(|_| ALPHABET[rng.below(22)]).collect();
        let text = text.trim();
        if text.is_empty() { "x".to_owned() } else { text.to_owned() }
    }

    /// A random score of the generator with random section marks.
    fn random_marked_score(rng: &mut Rng) -> Score {
        let mut score = random_score(rng);
        for bar in 0..score.len() {
            if rng.chance(0.7) {
                let text = random_mark_text(rng);
                score.set_section(bar, &text).unwrap();
            }
        }
        score
    }

    #[test]
    fn section_marks_round_trip_with_text_holding_the_query_separators_and_unicode() {
        let texts = [
            "Verse 1",
            "a,b",
            "x:y",
            "R&B",
            "100%",
            "1+1",
            "k=v",
            "A|B",
            "Strophe ä",
            "🎵 Coda",
            "all , : & % + = | ä and spaces",
        ];
        let line = quarter_bars(texts.len());
        let kit = parse_score(&format!(
            "kit 4/4 {}",
            vec!["H:q S-H:q H:q S-H:q ; K:h K:h"; texts.len()].join(" | ")
        ))
        .unwrap();
        for base in [line, kit] {
            let marks: Vec<(usize, &str)> = texts.iter().copied().enumerate().collect();
            let score = marked(base, &marks);
            for score_tab in [false, true] {
                let url = score_url(&score, score_tab);
                assert_eq!(url.matches("marks=").count(), 1, "{url}");
                let value = raw_param(&url, "marks").expect(&url);
                let items: Vec<&str> = value.split(',').collect();
                assert_eq!(items.len(), texts.len(), "one item per mark: {url}");
                for (i, item) in items.iter().enumerate() {
                    let (bar, text) = item.split_once(':').expect(&url);
                    assert_eq!(bar, (i + 1).to_string(), "{url}");
                    assert!(
                        !text.contains([',', ':', '&', '=', '|', ' ']),
                        "the text of item {item} must be encoded: {url}"
                    );
                }
                let (_, opened) = opened_score(url.strip_prefix("/?").unwrap());
                assert_eq!(opened.annotations(), score.annotations(), "{url}");
            }
        }
    }

    #[test]
    fn a_hand_written_marks_link_opens_with_its_marks_in_bar_order_and_trimmed() {
        let query = format!("v=2&r={}&marks=2:B,1:+A+", quarter_bars_query(2));
        let (_, opened) = opened_score(&query);
        assert_eq!(opened.section_mark(0), Some("A"), "{query}");
        assert_eq!(opened.section_mark(1), Some("B"), "{query}");
        assert_eq!(opened.annotations().len(), 2, "{query}");
        let url = score_url(&opened, false);
        assert_eq!(raw_param(&url, "marks"), Some("1:A,2:B"), "{url}");
    }

    #[test]
    fn a_mark_bar_must_be_digits_from_one_without_sign_or_leading_zero() {
        let r = quarter_bars_query(2);
        for bar in ["+1", "%2B1", "01", "0", "-1", "x", "", "%31", "99999999999999999999999"] {
            let query = format!("v=2&r={r}&marks={bar}:A");
            let error = parse_query(&query).expect_err(&query);
            assert!(error.starts_with("marks:"), "{query}: {error}");
            assert!(error.contains("bar number"), "{query}: {error}");
        }
        assert!(parse_query(&format!("v=2&r={r}&marks=2:A")).unwrap().is_some());
    }

    #[test]
    fn a_second_marks_parameter_refuses_the_whole_link() {
        let r = quarter_bars_query(2);
        for query in
            [format!("v=2&r={r}&marks=1:A&marks=2:B"), format!("v=2&marks=1:A&r={r}&marks=1:A")]
        {
            let error = parse_query(&query).expect_err(&query);
            assert!(error.contains("given twice"), "{query}: {error}");
        }
    }

    #[test]
    fn a_marks_link_from_the_app_opens_its_marks_in_the_score() {
        let query = format!("v=2&r={}&marks=1:Intro,2:Verse+1&p=score", quarter_bars_query(2));
        let (_, opened) = opened_score(&query);
        assert_eq!(opened.section_mark(0), Some("Intro"), "{query}");
        assert_eq!(opened.section_mark(1), Some("Verse 1"), "{query}");
    }

    #[test]
    fn law_link_round_trip_over_random_scores_and_section_marks() {
        let mut rng = Rng::new(402);
        for i in 0..300 {
            let score = random_marked_score(&mut rng);
            let score_tab = rng.chance(0.5);
            let url = score_url(&score, score_tab);
            let context = format!("score {i}: {url}");
            let (_, opened) = opened_score(url.strip_prefix("/?").unwrap());
            assert_eq!(opened.annotations(), score.annotations(), "{context}");
            assert!(opened.measures() == score.measures(), "{context}");
            if !score.annotations().is_empty() {
                assert_eq!(url.matches("marks=").count(), 1, "{context}");
            }
        }
    }

    #[test]
    fn law_no_marks_no_parameter_over_fixed_and_random_scores() {
        // The URLs of these scores as written before #402.
        let mut kit = parse_score("kit 4/4 H:q S-H:q H:q S-H:q ; K:h K:h").unwrap();
        kit.hidden_rests = HiddenRests::Lower;
        let fixed = [
            (parse_score("4/4 q q e e q").unwrap(), false, "/?v=2&bpm=90&r=4/4+q+q+e+e+q"),
            (
                kit,
                true,
                "/?v=2&r=4/4+%E2%99%A9%3D120+H:q+S-H:q+H:q+S-H:q+%3B+K:h+K:h&hiderests=lower&p=score",
            ),
            (
                parse_score("3/4 q q q | ♩=140 4/4 h h").unwrap(),
                true,
                "/?v=2&r=3/4+%E2%99%A9%3D120+q+q+q+%7C+4/4+%E2%99%A9%3D140+h+h&p=score",
            ),
        ];
        for (score, score_tab, want) in fixed {
            assert_eq!(score_url(&score, score_tab), want);
        }
        let mut rng = Rng::new(4020);
        for i in 0..200 {
            let score = random_score(&mut rng);
            let url = score_url(&score, rng.chance(0.5));
            assert!(raw_param(&url, "marks").is_none(), "score {i}: {url}");
        }
    }

    #[test]
    fn law_marks_need_a_rhythm_over_queries_without_one() {
        let without_rhythm = [
            "v=2&ts=4/4",
            "v=2&ts=7/8&groups=3+2+2",
            "v=2&sub=8",
            "v=2&sub=16&lvl=3&bars=4&seed=42",
            "v=2&bpm=90",
            "v=2&swing=66",
            "v=2&chords=Am|F",
            "v=2&ts=4/4&poly=3:2",
            "",
        ];
        let marks = ["1:A", "1:A,2:B", "1:R%26B", "9:x", "0:A", "1:"];
        for base in without_rhythm {
            for value in marks {
                for query in [format!("{base}&marks={value}"), format!("marks={value}&{base}")] {
                    let error = parse_query(&query).expect_err(&query);
                    assert!(error.contains("marks needs a rhythm (r)"), "{query}: {error}");
                }
            }
        }
    }

    #[test]
    fn law_marks_once_over_repeated_parameters() {
        let mut rng = Rng::new(4021);
        for i in 0..100 {
            let bars = 1 + rng.below(4);
            let mut pairs = vec![format!("r={}", quarter_bars_query(bars)), "v=2".to_owned()];
            for _ in 0..2 + rng.below(2) {
                let bar = 1 + rng.below(bars);
                let text = strict_percent_encode(&random_mark_text(&mut rng));
                pairs.push(format!("marks={bar}:{text}"));
            }
            // Shuffle: the copies may stand anywhere.
            for j in (1..pairs.len()).rev() {
                pairs.swap(j, rng.below(j + 1));
            }
            let query = pairs.join("&");
            let error = parse_query(&query).expect_err(&format!("query {i}: {query}"));
            assert!(error.contains("given twice"), "query {i}: {query}: {error}");
        }
    }

    #[test]
    fn law_bad_mark_is_refused_by_name_over_generated_bad_items() {
        let mut rng = Rng::new(4022);
        for i in 0..100 {
            let bars = 1 + rng.below(4);
            // Valid marks first, then a bad item among them.
            let mut good = Vec::new();
            for bar in 1..=bars {
                if rng.chance(0.5) {
                    let text = strict_percent_encode(&random_mark_text(&mut rng));
                    good.push(format!("{bar}:{text}"));
                }
            }
            let marked_bar = good.first().map(|item| item.split_once(':').unwrap().0.to_owned());
            // (raw item, the item as the error quotes it, decoded)
            let past = format!("{}:Coda", bars + 1 + rng.below(9));
            let mut bad: Vec<(String, String)> = vec![
                (past.clone(), past),
                (format!("{bars}:"), format!("{bars}:")),
                (format!("{bars}:+++"), format!("{bars}:   ")),
                ("Chorus".to_owned(), "Chorus".to_owned()),
                ("01:A".to_owned(), "01:A".to_owned()),
                ("0:A".to_owned(), "0:A".to_owned()),
                ("%2B1:A".to_owned(), "+1:A".to_owned()),
                ("x:A".to_owned(), "x:A".to_owned()),
            ];
            if let Some(bar) = marked_bar {
                bad.push((format!("{bar}:Again"), format!("{bar}:Again")));
            }
            let (raw, named) = &bad[rng.below(bad.len())];
            let mut items = good.clone();
            items.insert(rng.below(items.len() + 1), raw.clone());
            let query = format!("v=2&r={}&marks={}", quarter_bars_query(bars), items.join(","));
            let context = format!("query {i}: {query}");
            let error = parse_query(&query).expect_err(&context);
            assert!(error.starts_with("marks:"), "{context}: {error}");
            assert!(error.contains(named.as_str()), "{context}: {error} does not name {named:?}");
        }
        // An empty item is named as such.
        let r = quarter_bars_query(2);
        for value in ["", "1:A,,2:B", "1:A,"] {
            let query = format!("v=2&r={r}&marks={value}");
            let error = parse_query(&query).expect_err(&query);
            assert!(error.starts_with("marks:"), "{query}: {error}");
            assert!(error.contains("empty item"), "{query}: {error}");
        }
    }

    #[test]
    fn law_bad_mark_is_refused_by_name_with_both_items_of_a_bar_marked_twice() {
        // The duplicate error names both items of the bar, in either order,
        // also where the first of them is the bad-looking one.
        let mut rng = Rng::new(4024);
        for i in 0..100 {
            let bars = 1 + rng.below(4);
            let bar = 1 + rng.below(bars);
            let first = format!("{bar}:{}", random_mark_text(&mut rng));
            let second = format!("{bar}:{}", random_mark_text(&mut rng));
            let mut items: Vec<String> =
                (1..=bars).filter(|&b| b != bar).map(|b| format!("{b}:S{b}")).collect();
            let at = rng.below(items.len() + 1);
            items.insert(at, second.clone());
            items.insert(rng.below(at + 1), first.clone());
            let encoded: Vec<String> = items
                .iter()
                .map(|item| {
                    let (b, text) = item.split_once(':').unwrap();
                    format!("{b}:{}", strict_percent_encode(text))
                })
                .collect();
            let query = format!("v=2&r={}&marks={}", quarter_bars_query(bars), encoded.join(","));
            let context = format!("query {i}: {query}");
            let error = parse_query(&query).expect_err(&context);
            assert!(error.starts_with("marks:"), "{context}: {error}");
            assert!(error.contains(&format!("'{first}'")), "{context}: {error}");
            assert!(error.contains(&format!("'{second}'")), "{context}: {error}");
            assert!(error.contains(&format!("bar {bar} has two marks")), "{context}: {error}");
        }
    }

    /// `score` as saved, with the RON annotations `entries` written into it.
    fn saved_with_annotations(score: &Score, entries: &[String]) -> Score {
        let saved = ron::to_string(score).unwrap();
        assert!(saved.starts_with('(') && !saved.contains("annotations"), "{saved}");
        ron::from_str(&format!("(annotations:[{}],{}", entries.join(","), &saved[1..])).unwrap()
    }

    #[test]
    fn law_foreign_annotations_stay_out_over_random_saved_scores() {
        use grooph_measure::{Address, Annotation, Payload};
        let mut rng = Rng::new(4023);
        for i in 0..100 {
            let plain = random_score(&mut rng);
            let mut entries = Vec::new();
            let mut known = Vec::new();
            for bar in 0..plain.len() {
                if rng.chance(0.5) {
                    let text = random_mark_text(&mut rng);
                    let annotation =
                        Annotation { at: Address::Bar(bar), payload: Payload::Section(text) };
                    entries.push(ron::to_string(&annotation).unwrap());
                    known.push(annotation);
                }
                if rng.chance(0.5) {
                    // A payload of a newer build.
                    entries.push(format!("(at:Bar({bar}),payload:Cue(\"x{bar}\"))"));
                }
            }
            let score = saved_with_annotations(&plain, &entries);
            assert_eq!(score.annotations(), known.as_slice(), "score {i}");
            let url = score_url(&score, rng.chance(0.5));
            let context = format!("score {i}: {url}");
            assert_eq!(raw_param(&url, "marks").is_some(), !known.is_empty(), "{context}");
            assert!(!url.contains("Cue"), "{context}");
            let (_, opened) = opened_score(url.strip_prefix("/?").unwrap());
            assert_eq!(opened.annotations(), known.as_slice(), "{context}");
            assert!(!ron::to_string(&opened).unwrap().contains("Cue"), "{context}");
        }
    }
}
