use std::num::{NonZero, NonZeroU8};

use serde::{Deserialize, Serialize, Serializer};

use crate::state::instruments::InstrumentIndex;
use crate::utils::{Adjustable, TwoDigits, sub_one, to_spaced_raw_value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Octave(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Semitone(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Velocity(pub u8);

impl Octave {
  const LARGE_STEP: u8 = 2;
}

impl Velocity {
  const LARGE_STEP: u8 = 10;
  pub const MAX: u8 = 99;

  pub fn midi_velocity(self) -> u8 {
    (self.0 as u16 * 127 / Self::MAX as u16).min(127) as u8
  }
}

impl Adjustable for Octave {
  type Context = ();

  fn increase(&mut self, _context: (), small_step: bool) {
    let step = if small_step { 1 } else { Self::LARGE_STEP };
    self.0 = (self.0 + step).min(Note::MAX_OCTAVE);
  }

  fn decrease(&mut self, _context: (), small_step: bool) {
    let step = if small_step { 1 } else { Self::LARGE_STEP };
    self.0 = self.0.saturating_sub(step);
  }
}

impl Adjustable for Velocity {
  type Context = ();

  fn increase(&mut self, _context: (), small_step: bool) {
    let step = if small_step { 1 } else { Self::LARGE_STEP };
    self.0 = (self.0 + step).min(Self::MAX);
  }

  fn decrease(&mut self, _context: (), small_step: bool) {
    let step = if small_step { 1 } else { Self::LARGE_STEP };
    self.0 = self.0.saturating_sub(step);
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
  pub octave: Octave,
  pub semitone: Semitone,
  pub instrument: InstrumentIndex,
  pub velocity: Velocity,
  #[serde(default)]
  pub effect: Option<Effect>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Slot {
  Note(Note),
  OnlyEffect(Effect),
}

impl Slot {
  pub fn note(&self) -> Option<&Note> {
    match self {
      Self::Note(note) => Some(note),
      Self::OnlyEffect(_) => None,
    }
  }

  pub fn effect(&self) -> Option<Effect> {
    match self {
      Self::Note(note) => note.effect,
      Self::OnlyEffect(effect) => Some(*effect),
    }
  }

  pub fn effect_mut(&mut self) -> Option<&mut Effect> {
    match self {
      Self::Note(note) => note.effect.as_mut(),
      Self::OnlyEffect(effect) => Some(effect),
    }
  }
}

/// An effect classified by whether it applies to a note or the song.
///
/// The untagged representation preserves the existing effect JSON format, so
/// note and song effects must have distinct serialized variant names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Effect {
  Note(NoteEffect),
  Song(SongEffect),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SongEffect {
  /// Set the tempo to 100 BPM plus the stored value.
  SetTempo(TwoDigits),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoteEffect {
  /// Play a note late by 0% through 99% of its row duration.
  ///
  /// Zero specifies the row boundary. The row duration is calculated after tempo effects
  /// on that row, in track order. For example, on a 125 ms row, a delay of 30 schedules
  /// the note 37.5 ms after the boundary.
  Delay(TwoDigits),

  /// Play a note early by 0% through 99% of its row duration.
  ///
  /// Early notes can play before their pattern or loop begins. On playback start, notes
  /// from the selected row or later in the initial traversal whose scheduled times have
  /// passed play immediately; earlier rows are not replayed. Later loops use their normal
  /// timing. Scheduling is best-effort, not hard real-time.
  Advance(TwoDigits),
}

impl Effect {
  pub const TEMPO_BASE: u8 = 100;

  pub fn value_mut(&mut self) -> &mut TwoDigits {
    match self {
      Self::Note(effect) => effect.value_mut(),
      Self::Song(effect) => effect.value_mut(),
    }
  }
}

impl NoteEffect {
  fn value_mut(&mut self) -> &mut TwoDigits {
    match self {
      Self::Delay(value) | Self::Advance(value) => value,
    }
  }
}

impl SongEffect {
  fn value_mut(&mut self) -> &mut TwoDigits {
    match self {
      Self::SetTempo(value) => value,
    }
  }
}

impl Note {
  pub const MAX_OCTAVE: u8 = 8;
  pub const MAX_SEMITONE: u8 = 11;

  pub fn midi_velocity(&self) -> u8 {
    self.velocity.midi_velocity()
  }
}

impl Adjustable for Note {
  type Context = ();

  fn increase(&mut self, _context: (), small_step: bool) {
    if small_step {
      if self.semitone.0 < Self::MAX_SEMITONE {
        self.semitone.0 += 1;
      } else if self.octave.0 < Self::MAX_OCTAVE {
        self.semitone.0 = 0;
        self.octave.0 += 1;
      }
    } else {
      self.octave.0 = (self.octave.0 + 1).min(Self::MAX_OCTAVE);
    }
  }

  fn decrease(&mut self, _context: (), small_step: bool) {
    if small_step {
      if self.semitone.0 > 0 {
        self.semitone.0 -= 1;
      } else if self.octave.0 > 0 {
        self.semitone.0 = Self::MAX_SEMITONE;
        self.octave.0 -= 1;
      }
    } else {
      self.octave.0 = self.octave.0.saturating_sub(1);
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
  #[serde(serialize_with = "serialize_notes")]
  pub notes: Vec<Option<Slot>>,
}

fn serialize_notes<S>(notes: &[Option<Slot>], serializer: S) -> Result<S::Ok, S::Error>
where
  S: Serializer,
{
  let notes = notes
    .iter()
    .map(to_spaced_raw_value)
    .collect::<Result<Vec<_>, _>>()
    .map_err(serde::ser::Error::custom)?;
  notes.serialize(serializer)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pattern {
  pub title: String,
  pub tracks: Vec<Track>,
  pub num_rows: NonZero<usize>,
  pub rows_per_beat: NonZeroU8,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PatternDefaults {
  pub num_rows: NonZero<usize>,
  pub rows_per_beat: NonZeroU8,
}

#[derive(Clone, Copy, Debug)]
pub struct PatternBounds {
  pub num_rows: NonZero<usize>,
  pub num_tracks: NonZero<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum TrackColumn {
  Note,
  Instrument,
  Velocity,
  Effect,
}

impl TrackColumn {
  pub fn next(&self) -> Self {
    match self {
      Self::Note => Self::Instrument,
      Self::Instrument => Self::Velocity,
      Self::Velocity => Self::Effect,
      Self::Effect => Self::Note,
    }
  }

  pub fn previous(&self) -> Self {
    match self {
      Self::Note => Self::Effect,
      Self::Instrument => Self::Note,
      Self::Velocity => Self::Instrument,
      Self::Effect => Self::Velocity,
    }
  }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Focus {
  pub row_index: usize,
  pub track_index: usize,
  pub track_column: TrackColumn,
}

/// A slot coordinate; selection always includes every field in a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternPosition {
  pub row_index: usize,
  pub track_index: usize,
}

impl From<&Focus> for PatternPosition {
  fn from(focus: &Focus) -> Self {
    Self {
      row_index: focus.row_index,
      track_index: focus.track_index,
    }
  }
}

/// Inclusive selection endpoints within one sequence entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternSelection {
  pub anchor: PatternPosition,
  pub cursor: PatternPosition,
  pub sequence_index: usize,
}

impl PatternSelection {
  pub fn rows(&self) -> std::ops::RangeInclusive<usize> {
    self.anchor.row_index.min(self.cursor.row_index)
      ..=self.anchor.row_index.max(self.cursor.row_index)
  }

  pub fn tracks(&self) -> std::ops::RangeInclusive<usize> {
    self.anchor.track_index.min(self.cursor.track_index)
      ..=self.anchor.track_index.max(self.cursor.track_index)
  }
}

/// Session-only target for editing one column across a rectangle of slots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PatternElementTarget {
  pub column: TrackColumn,
  pub slots: PatternSelection,
}

impl Default for Focus {
  fn default() -> Self {
    Self {
      row_index: 0,
      track_index: 0,
      track_column: TrackColumn::Note,
    }
  }
}

impl Pattern {
  pub fn get_note(&self, row_index: usize, track_index: usize) -> Option<Note> {
    self.get_slot(row_index, track_index)?.note().cloned()
  }

  pub fn get_slot(&self, row_index: usize, track_index: usize) -> Option<Slot> {
    if row_index >= self.num_rows.get() || track_index >= self.tracks.len() {
      return None;
    }
    let track = &self.tracks[track_index];
    track.notes.get(row_index).cloned().flatten()
  }

  pub(super) fn set_slot(&mut self, row_index: usize, track_index: usize, slot: Slot) {
    if row_index >= self.num_rows.get() || track_index >= self.tracks.len() {
      return;
    }
    let track = &mut self.tracks[track_index];
    while track.notes.len() <= row_index {
      track.notes.push(None);
    }
    track.notes[row_index] = Some(slot);
  }

  pub(super) fn clear_slot(&mut self, row_index: usize, track_index: usize) {
    if row_index >= self.num_rows.get() || track_index >= self.tracks.len() {
      return;
    }
    let track = &mut self.tracks[track_index];
    if let Some(note) = track.notes.get_mut(row_index) {
      *note = None;
    }
  }
}

impl Default for PatternDefaults {
  fn default() -> Self {
    Self {
      num_rows: NonZero::new(16).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    }
  }
}

impl PatternDefaults {
  pub fn make_pattern(&self, title: String) -> Pattern {
    Pattern {
      title,
      tracks: vec![],
      num_rows: self.num_rows,
      rows_per_beat: self.rows_per_beat,
    }
  }
}

impl Focus {
  /// Check if the focus is within the bounds of the given pattern.
  pub fn within_bounds(&self, bounds: &PatternBounds) -> bool {
    self.row_index < bounds.num_rows.get() && self.track_index < bounds.num_tracks.get()
  }

  /// Ensure that the focus is within the bounds of the given pattern.
  pub fn refocus(&mut self, bounds: &PatternBounds) {
    if self.row_index >= bounds.num_rows.get() {
      self.row_index = sub_one(bounds.num_rows);
    }
    if self.track_index >= bounds.num_tracks.get() {
      self.track_index = sub_one(bounds.num_tracks);
    }
  }

  /// Navigate to the previous row.
  pub fn to_previous_row(&mut self) {
    if self.row_index > 0 {
      self.row_index -= 1;
    }
  }

  /// Jump a number of rows.
  pub fn jump_rows(&mut self, step: u8, bounds: PatternBounds) {
    let next_row = self.row_index + step as usize;
    if next_row < bounds.num_rows.get() {
      self.row_index = next_row;
    }
  }

  /// Navigate to the next row.
  pub fn to_next_row(&mut self, bounds: PatternBounds) {
    self.jump_rows(1, bounds);
  }

  /// Navigate to the previous track while retaining the focused column, or the first column.
  pub fn to_previous_track(&mut self) {
    if self.track_index > 0 {
      self.track_index -= 1;
    } else {
      self.track_column = TrackColumn::Note;
    }
  }

  /// Navigate to the next track while retaining the focused column, or the last column.
  pub fn to_next_track(&mut self, bounds: PatternBounds) {
    if self.track_index + 1 < bounds.num_tracks.get() {
      self.track_index += 1;
    } else {
      self.track_column = TrackColumn::Effect;
    }
  }

  /// Navigate to the previous editable field in the current pattern row.
  pub fn to_previous_track_field(&mut self) {
    match self.track_column {
      TrackColumn::Note => {
        if self.track_index > 0 {
          self.track_index -= 1;
          self.track_column = self.track_column.previous();
        }
      }
      _ => {
        self.track_column = self.track_column.previous();
      }
    }
  }

  /// Navigate to the next editable field in the current pattern row.
  pub fn to_next_track_field(&mut self, bounds: PatternBounds) {
    match self.track_column {
      TrackColumn::Effect => {
        if self.track_index + 1 < bounds.num_tracks.get() {
          self.track_index += 1;
          self.track_column = self.track_column.next();
        }
      }
      _ => {
        self.track_column = self.track_column.next();
      }
    }
  }
}

pub fn midi_pitch_from_octave(octave: Octave, semitone: Semitone) -> u8 {
  octave.0.saturating_mul(12) + semitone.0
}

#[cfg(test)]
mod effect_tests {
  use super::{Effect, Note, NoteEffect, Slot, SongEffect, TwoDigits};

  #[test]
  fn two_digit_effects_json_round_trip() {
    for value in 0..=99 {
      for (effect, json) in [
        (
          Effect::Song(SongEffect::SetTempo(TwoDigits::new(value).unwrap())),
          serde_json::json!({ "SetTempo": value }),
        ),
        (
          Effect::Note(NoteEffect::Delay(TwoDigits::new(value).unwrap())),
          serde_json::json!({ "Delay": value }),
        ),
        (
          Effect::Note(NoteEffect::Advance(TwoDigits::new(value).unwrap())),
          serde_json::json!({ "Advance": value }),
        ),
      ] {
        assert_eq!(serde_json::to_value(effect).unwrap(), json);
        assert_eq!(serde_json::from_value::<Effect>(json).unwrap(), effect);
      }
    }
  }

  #[test]
  fn two_digit_effects_reject_invalid_values() {
    for name in ["SetTempo", "Delay", "Advance"] {
      for value in ["-100", "-1", "100", "255", "256", "1.5", r#""3""#] {
        let json = format!(r#"{{"{name}":{value}}}"#);
        assert!(serde_json::from_str::<Effect>(&json).is_err(), "{json}");
      }
    }
  }

  #[test]
  fn effect_only_slots_round_trip_and_reject_invalid_values() {
    for (name, effect) in [
      (
        "SetTempo",
        Effect::Song(SongEffect::SetTempo(TwoDigits::new(99).unwrap())),
      ),
      (
        "Delay",
        Effect::Note(NoteEffect::Delay(TwoDigits::new(99).unwrap())),
      ),
      (
        "Advance",
        Effect::Note(NoteEffect::Advance(TwoDigits::new(99).unwrap())),
      ),
    ] {
      let json = serde_json::json!({ (name): 99 });
      let slot = Slot::OnlyEffect(effect);
      assert_eq!(serde_json::to_value(slot).unwrap(), json);
      assert!(matches!(
        serde_json::from_value::<Slot>(json).unwrap(),
        Slot::OnlyEffect(value) if value == effect
      ));
      assert!(serde_json::from_value::<Slot>(serde_json::json!({ (name): 100 })).is_err());
    }
  }

  #[test]
  fn note_effect_json_remains_compatible() {
    let note = r#"{"octave":3,"semitone":0,"instrument":0,"velocity":50"#;
    let without_effect: Note = serde_json::from_str(&format!("{note}}}")).unwrap();
    assert_eq!(without_effect.effect, None);

    let with_tempo: Note =
      serde_json::from_str(&format!(r#"{note},"effect":{{"SetTempo":20}}}}"#)).unwrap();
    assert_eq!(
      serde_json::to_value(with_tempo).unwrap()["effect"],
      serde_json::json!({ "SetTempo": 20 })
    );

    for (name, effect) in [
      (
        "Delay",
        Effect::Note(NoteEffect::Delay(TwoDigits::new(35).unwrap())),
      ),
      (
        "Advance",
        Effect::Note(NoteEffect::Advance(TwoDigits::new(35).unwrap())),
      ),
    ] {
      let with_delay: Note =
        serde_json::from_str(&format!(r#"{note},"effect":{{"{name}":35}}}}"#)).unwrap();
      assert_eq!(with_delay.effect, Some(effect));
      assert_eq!(
        serde_json::to_value(with_delay).unwrap()["effect"],
        serde_json::json!({ (name): 35 })
      );
    }
  }
}

#[cfg(test)]
mod focus_tests {
  use std::num::NonZero;

  use proptest::prelude::*;

  use super::*;

  fn bounds(rows: usize, tracks: usize) -> PatternBounds {
    PatternBounds {
      num_rows: NonZero::new(rows).unwrap(),
      num_tracks: NonZero::new(tracks).unwrap(),
    }
  }

  fn bounds_strategy(max_rows: usize, max_tracks: usize) -> impl Strategy<Value = PatternBounds> {
    (1..=max_rows, 1..=max_tracks).prop_map(|(rows, tracks)| bounds(rows, tracks))
  }

  fn track_column_strategy() -> impl Strategy<Value = TrackColumn> {
    prop_oneof![
      Just(TrackColumn::Note),
      Just(TrackColumn::Instrument),
      Just(TrackColumn::Velocity),
      Just(TrackColumn::Effect),
    ]
  }

  fn focus_strategy(num_rows: usize, num_tracks: usize) -> impl Strategy<Value = Focus> {
    (0..num_rows, 0..num_tracks, track_column_strategy()).prop_map(
      move |(row_index, track_index, track_column)| Focus {
        row_index,
        track_index,
        track_column,
      },
    )
  }

  fn note_strategy() -> impl Strategy<Value = Note> {
    (
      any::<u8>(),
      0u8..12u8,
      any::<u8>().prop_map(InstrumentIndex),
      any::<u8>(),
    )
      .prop_map(|(octave, semitone, instrument, velocity)| Note {
        octave: Octave(octave),
        semitone: Semitone(semitone),
        instrument,
        velocity: Velocity(velocity),
        effect: None,
      })
  }

  fn empty_pattern(num_rows: usize, num_tracks: usize) -> Pattern {
    let tracks = (0..num_tracks)
      .map(|_| Track {
        notes: vec![None; num_rows],
      })
      .collect();

    Pattern {
      title: "Pattern".to_owned(),
      tracks,
      num_rows: NonZero::new(num_rows).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    }
  }

  proptest! {
    #[test]
    fn refocus_keeps_focus_within_bounds(
      (mut focus, bounds) in (focus_strategy(10, 10), bounds_strategy(15, 15))
    ) {
      prop_assume!(!focus.within_bounds(&bounds));

      focus.refocus(&bounds);

      prop_assert!(focus.within_bounds(&bounds));
    }

    #[test]
    fn refocus_does_not_change_focus_when_already_in_bounds(
      (mut focus, bounds) in bounds_strategy(20, 20).prop_flat_map(|bounds| {
        let focus = focus_strategy(bounds.num_rows.get(), bounds.num_tracks.get());
        (focus, Just(bounds))
      })
    ) {
      prop_assert!(focus.within_bounds(&bounds));

      let before = focus.clone();

      focus.refocus(&bounds);

      prop_assert_eq!(focus, before);
    }

    #[test]
    fn set_note_then_get_note_returns_written_note(
      (num_rows, num_tracks) in (1usize..=64, 1usize..=16),
      note in note_strategy(),
      row_seed in any::<usize>(),
      track_seed in any::<usize>(),
    ) {
      let row_index = row_seed % num_rows;
      let track_index = track_seed % num_tracks;

      let mut pattern = empty_pattern(num_rows, num_tracks);
      let expected_octave = note.octave;
      let expected_semitone = note.semitone;
      let expected_instrument = note.instrument;
      let expected_velocity = note.velocity;

      pattern.set_slot(row_index, track_index, Slot::Note(note));

      match pattern.get_note(row_index, track_index) {
        Some(saved_note) => {
          prop_assert_eq!(saved_note.octave, expected_octave);
          prop_assert_eq!(saved_note.semitone, expected_semitone);
          prop_assert_eq!(saved_note.instrument, expected_instrument);
          prop_assert_eq!(saved_note.velocity, expected_velocity);
        }
        None => prop_assert!(false, "expected Some(note) after set_note"),
      }
    }
  }

  #[test]
  fn to_previous_row_moves_up_when_not_on_first_row() {
    let mut focus = Focus {
      row_index: 3,
      track_index: 0,
      track_column: TrackColumn::Note,
    };

    focus.to_previous_row();

    assert_eq!(focus.row_index, 2);
  }

  #[test]
  fn to_previous_row_stays_on_first_row() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 0,
      track_column: TrackColumn::Instrument,
    };

    focus.to_previous_row();

    assert_eq!(focus.row_index, 0);
  }

  #[test]
  fn to_next_row_moves_down_when_not_on_last_row() {
    let mut focus = Focus {
      row_index: 1,
      track_index: 0,
      track_column: TrackColumn::Velocity,
    };

    focus.to_next_row(bounds(4, 2));

    assert_eq!(focus.row_index, 2);
  }

  #[test]
  fn to_next_row_stays_on_last_row() {
    let mut focus = Focus {
      row_index: 3,
      track_index: 0,
      track_column: TrackColumn::Effect,
    };

    focus.to_next_row(bounds(4, 2));

    assert_eq!(focus.row_index, 3);
  }

  #[test]
  fn track_navigation_moves_between_tracks_without_changing_column() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 1,
      track_column: TrackColumn::Velocity,
    };

    focus.to_previous_track();
    assert_eq!(focus.track_index, 0);
    assert_eq!(focus.track_column, TrackColumn::Velocity);

    focus.to_next_track(bounds(8, 3));
    assert_eq!(focus.track_index, 1);
    assert_eq!(focus.track_column, TrackColumn::Velocity);
  }

  #[test]
  fn track_navigation_jumps_to_pattern_columns_at_boundaries() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 0,
      track_column: TrackColumn::Instrument,
    };

    focus.to_previous_track();
    assert_eq!(focus.track_index, 0);
    assert_eq!(focus.track_column, TrackColumn::Note);

    focus.track_index = 2;
    focus.to_next_track(bounds(8, 3));
    assert_eq!(focus.track_index, 2);
    assert_eq!(focus.track_column, TrackColumn::Effect);
  }

  #[test]
  fn to_previous_track_field_moves_to_previous_column_same_track() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 1,
      track_column: TrackColumn::Velocity,
    };

    focus.to_previous_track_field();

    assert_eq!(focus.track_index, 1);
    assert_eq!(focus.track_column, TrackColumn::Instrument);
  }

  #[test]
  fn to_previous_track_field_wraps_to_previous_track_effect() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 2,
      track_column: TrackColumn::Note,
    };

    focus.to_previous_track_field();

    assert_eq!(focus.track_index, 1);
    assert_eq!(focus.track_column, TrackColumn::Effect);
  }

  #[test]
  fn to_previous_track_field_stays_at_first_note_field() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 0,
      track_column: TrackColumn::Note,
    };

    focus.to_previous_track_field();

    assert_eq!(focus.track_index, 0);
    assert_eq!(focus.track_column, TrackColumn::Note);
  }

  #[test]
  fn to_next_track_field_moves_to_next_column_same_track() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 1,
      track_column: TrackColumn::Instrument,
    };

    focus.to_next_track_field(bounds(8, 4));

    assert_eq!(focus.track_index, 1);
    assert_eq!(focus.track_column, TrackColumn::Velocity);
  }

  #[test]
  fn to_next_track_field_wraps_to_next_track_note() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 1,
      track_column: TrackColumn::Effect,
    };

    focus.to_next_track_field(bounds(8, 4));

    assert_eq!(focus.track_index, 2);
    assert_eq!(focus.track_column, TrackColumn::Note);
  }

  #[test]
  fn to_next_track_field_stays_at_last_effect_field() {
    let mut focus = Focus {
      row_index: 0,
      track_index: 2,
      track_column: TrackColumn::Effect,
    };

    focus.to_next_track_field(bounds(8, 3));

    assert_eq!(focus.track_index, 2);
    assert_eq!(focus.track_column, TrackColumn::Effect);
  }

  #[test]
  fn midi_pitch_from_octave_matches_tracker_conversion() {
    assert_eq!(midi_pitch_from_octave(Octave(3), Semitone(0)), 36);
    assert_eq!(midi_pitch_from_octave(Octave(3), Semitone(11)), 47);
    assert_eq!(midi_pitch_from_octave(Octave(8), Semitone(11)), 107);
  }

  #[test]
  fn note_adjustments_change_semitones_and_octaves() {
    let mut note = Note {
      octave: Octave(3),
      semitone: Semitone(11),
      instrument: InstrumentIndex(0),
      velocity: Velocity(50),
      effect: None,
    };

    note.increase((), true);
    assert_eq!((note.octave, note.semitone), (Octave(4), Semitone(0)));
    note.decrease((), true);
    assert_eq!((note.octave, note.semitone), (Octave(3), Semitone(11)));
    note.decrease((), true);
    assert_eq!((note.octave, note.semitone), (Octave(3), Semitone(10)));
    note.increase((), true);
    assert_eq!((note.octave, note.semitone), (Octave(3), Semitone(11)));
    note.increase((), false);
    assert_eq!((note.octave, note.semitone), (Octave(4), Semitone(11)));
    note.decrease((), false);
    assert_eq!((note.octave, note.semitone), (Octave(3), Semitone(11)));
  }
}
