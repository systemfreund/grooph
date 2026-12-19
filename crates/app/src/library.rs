use grooph_measure::Score;
use serde::{Deserialize, Serialize};

/// `"{prefix} N"` with N one more than the highest such name in `names`, so
/// a default name does not repeat after a deletion.
pub(crate) fn next_default_name<'a>(prefix: &str, names: impl Iterator<Item = &'a str>) -> String {
    let highest = names
        .filter_map(|name| name.strip_prefix(prefix)?.strip_prefix(' ')?.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("{prefix} {}", highest + 1)
}

/// A user-saved pattern: a complete score, its tempo with it (#385),
/// addressable by a stable id and a human-readable name.
#[derive(Clone, Serialize, Deserialize)]
#[serde(from = "RawSavedPattern")]
pub(crate) struct SavedPattern {
    pub id: u64,
    pub name: String,
    pub score: Score,
}

/// A [`SavedPattern`] as saved: one saved before #385 has its tempo beside
/// its score, which becomes the score's start tempo.
#[derive(Deserialize)]
struct RawSavedPattern {
    id: u64,
    name: String,
    score: Score,
    #[serde(default, deserialize_with = "present")]
    bpm: Option<u32>,
}

/// A field that is there: RON writes it without `Some(..)`.
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(deserializer).map(Some)
}

impl From<RawSavedPattern> for SavedPattern {
    fn from(raw: RawSavedPattern) -> Self {
        let RawSavedPattern { id, name, mut score, bpm } = raw;
        if let Some(bpm) = bpm {
            score.set_start_bpm(bpm);
        }
        Self { id, name, score }
    }
}

/// Persistent collection of [`SavedPattern`]s. `next_id` is a monotonically
/// increasing counter so ids stay stable across renames, deletes and loads.
#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct PatternLibrary {
    pub patterns: Vec<SavedPattern>,
    pub next_id: u64,
}

impl PatternLibrary {
    /// Append a new pattern, returning its freshly allocated id.
    pub fn add(&mut self, name: String, score: Score) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.patterns.push(SavedPattern { id, name, score });
        id
    }

    /// Overwrite the score (with its tempo) of an existing pattern, keeping
    /// its id and name. Returns `true` if a matching pattern was found and
    /// updated.
    pub fn update(&mut self, id: u64, score: Score) -> bool {
        if let Some(p) = self.patterns.iter_mut().find(|p| p.id == id) {
            p.score = score;
            true
        } else {
            false
        }
    }

    /// Remove the pattern with the given id, if present.
    pub fn remove(&mut self, id: u64) {
        self.patterns.retain(|p| p.id != id);
    }

    pub fn get(&self, id: u64) -> Option<&SavedPattern> {
        self.patterns.iter().find(|p| p.id == id)
    }

    pub fn contains(&self, id: u64) -> bool {
        self.patterns.iter().any(|p| p.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grooph_measure::duration::q;
    use grooph_measure::{Beat, Measure, TimeSignature};

    fn sample_score() -> Score {
        let mut m = Measure::new(TimeSignature::FOUR_FOUR);
        m.first_voice_mut().set_beat(0, Beat::note(q())).unwrap();
        Score::single(m)
    }

    #[test]
    fn add_allocates_increasing_ids() {
        let mut lib = PatternLibrary::default();
        let a = lib.add("a".into(), sample_score());
        let b = lib.add("b".into(), sample_score());
        assert_eq!(a, 0);
        assert_eq!(b, 1);
        assert_eq!(lib.patterns.len(), 2);
    }

    #[test]
    fn remove_drops_only_target() {
        let mut lib = PatternLibrary::default();
        let a = lib.add("a".into(), sample_score());
        let b = lib.add("b".into(), sample_score());
        lib.remove(a);
        assert!(lib.get(a).is_none());
        assert!(lib.get(b).is_some());
    }

    #[test]
    fn default_names_do_not_repeat_after_a_deletion() {
        use super::next_default_name;
        let names = ["Pattern 1", "Pattern 3", "Groove", "Pattern x"];
        assert_eq!(next_default_name("Pattern", names.into_iter()), "Pattern 4");
        assert_eq!(next_default_name("Rhythm", names.into_iter()), "Rhythm 1");
    }

    /// A 2/4 score as the app saved it before scores had a start tempo.
    const SCORE_BEFORE_TEMPOS: &str = r#"(measures:[{"time_signature":(beats:2,beat_unit:4),"voices":[{"beats":[(duration:Simple(Quarter),heads:[(instrument:Rhythm)]),(duration:Simple(Quarter),heads:[(instrument:Rhythm)])]}]}])"#;

    #[test]
    fn an_old_patterns_bpm_becomes_its_scores_start_tempo() {
        let saved = format!(
            "(patterns:[(id:4,name:\"Old\",score:{SCORE_BEFORE_TEMPOS},bpm:87)],next_id:5)"
        );
        let lib: PatternLibrary = ron::from_str(&saved).unwrap();
        let pattern = lib.get(4).unwrap();
        assert_eq!(pattern.score.start_bpm(), 87);
        assert!(!pattern.score.has_tempo_changes());
        // Saved again, the tempo is in the score alone.
        let resaved = ron::to_string(&lib).unwrap();
        // Not beside the score (`start_bpm:87` holds `bpm:87` too).
        assert!(!resaved.contains(",bpm:") && !resaved.contains("(bpm:"), "{resaved}");
        assert!(resaved.contains("start_bpm:87"), "{resaved}");
    }
}
